import { ext, getActiveTab } from "./browser-api.js";
import {
  SUPPORTED_VIDEO_COOKIE_DOMAINS,
  TAB_STORE_PREFIX,
  buildAllVideoCookiesCode,
  buildWebInspectUrl,
  copyTextToClipboard,
  detectPlatformDomain,
  formatBytesCompact,
  formatMediaDisplayName,
  formatMediaQuality,
  getCookieQueryTarget,
  isHttpUrl,
  isOwnAppUrl,
  matchPlatformMediaUrl,
} from "./shared.js";

const els = {
  btnOpenHome: document.getElementById("btn-open-home"),
  tabPlatform: document.getElementById("tab-platform"),
  tabUrl: document.getElementById("tab-url"),
  btnOpenPage: document.getElementById("btn-open-page"),
  btnCopyPage: document.getElementById("btn-copy-page"),
  btnCopyCookies: document.getElementById("btn-copy-cookies"),
  actionFeedback: document.getElementById("action-feedback"),
  mediaSection: document.getElementById("media-section"),
  mediaHeading: document.getElementById("media-heading"),
  btnClearMedia: document.getElementById("btn-clear-media"),
  mediaList: document.getElementById("media-list"),
};

const copyTimers = new WeakMap();

function flashCopied(btn, copiedLabel = "Đã chép ✓") {
  if (!btn) {
    return;
  }
  if (!btn.dataset.smfOrigLabel) {
    btn.dataset.smfOrigLabel = btn.textContent;
  }
  btn.textContent = copiedLabel;
  const prev = copyTimers.get(btn);
  if (prev) {
    clearTimeout(prev);
  }
  const timer = setTimeout(() => {
    btn.textContent = btn.dataset.smfOrigLabel || btn.textContent;
    delete btn.dataset.smfOrigLabel;
    copyTimers.delete(btn);
  }, 1800);
  copyTimers.set(btn, timer);
}

const MAX_POPUP_MEDIA_ITEMS = 60;

let activeTab = null;
let tabItems = [];

function showFeedback(message, variant = "info") {
  if (!message) {
    els.actionFeedback.textContent = "";
    els.actionFeedback.hidden = true;
    return;
  }
  els.actionFeedback.textContent = message;
  els.actionFeedback.className = `feedback ${variant}`;
  els.actionFeedback.hidden = false;
}

function safeHost(url) {
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

function badgeForItem(item) {
  if (
    item.stream_type === "hls" ||
    (item.delivery === "manifest_ffmpeg" && /\.m3u8(\?|$)/i.test(item.url || ""))
  ) {
    return { text: "HLS", cls: "badge-hls" };
  }
  if (
    item.stream_type === "dash" ||
    (item.delivery === "manifest_ffmpeg" && /\.mpd(\?|$)/i.test(item.url || ""))
  ) {
    return { text: "DASH", cls: "badge-dash" };
  }
  if (item.media_kind === "video" && item.audio_url) {
    return { text: "HD+AUDIO", cls: "badge-dash" };
  }
  if (item.media_kind === "video") {
    return { text: "VIDEO", cls: "badge-video" };
  }
  if (item.media_kind === "audio") {
    return { text: "AUDIO", cls: "badge-audio" };
  }
  return { text: "IMAGE", cls: "badge-image" };
}

async function openOnWeb({ url, referer = null, origin = null } = {}) {
  let targetUrl;
  try {
    targetUrl = buildWebInspectUrl({ url, referer, origin });
  } catch (err) {
    showFeedback(err?.message || "Không thể tạo liên kết chuyển hướng.", "err");
    return;
  }

  try {
    const res = await ext.runtime.sendMessage({ action: "OPEN_WEB_URL", url: targetUrl });
    if (res?.ok) {
      window.close();
      return;
    }
    showFeedback(res?.error || "Không thể mở trang tải.", "err");
  } catch (err) {
    showFeedback(err?.message || "Lỗi giao tiếp extension.", "err");
  }
}

async function copyPlainLink(url, triggerBtn = null) {
  if (!isHttpUrl(url)) {
    showFeedback("URL media không hợp lệ.", "err");
    return;
  }

  const ok = await copyTextToClipboard(url.trim());
  if (ok) {
    flashCopied(triggerBtn);
    showFeedback("Đã sao chép link — dán vào app trên máy để tải.", "ok");
  } else {
    showFeedback("Không thể sao chép vào clipboard.", "err");
  }
}

async function copyVideoCookies(triggerBtn = null) {
  if (!ext.cookies?.getAll) {
    showFeedback("Trình duyệt không hỗ trợ đọc cookie từ extension.", "err");
    return;
  }

  const storeId =
    typeof activeTab?.cookieStoreId === "string" && activeTab.cookieStoreId
      ? activeTab.cookieStoreId
      : "";
  const withStore = (query) => (storeId ? { ...query, storeId } : query);

  let result;
  try {
    const platformCookies = {};
    await Promise.all(
      SUPPORTED_VIDEO_COOKIE_DOMAINS.map(async (entry) => {
        try {
          platformCookies[entry.platform] = await ext.cookies.getAll(
            withStore({ domain: entry.domain }),
          );
        } catch {
          platformCookies[entry.platform] = [];
        }
      }),
    );

    const activeUrl = typeof activeTab?.url === "string" ? activeTab.url : "";
    let activeTabCookies = [];
    if (isHttpUrl(activeUrl) && !isOwnAppUrl(activeUrl)) {
      const target = getCookieQueryTarget(activeUrl);
      if (target.platform === "unknown") {
        try {
          activeTabCookies = await ext.cookies.getAll(withStore({ url: target.url }));
        } catch {
          activeTabCookies = [];
        }
      }
    }

    result = buildAllVideoCookiesCode({
      platformCookies,
      activeTabUrl: activeUrl,
      activeTabCookies,
    });
  } catch (err) {
    showFeedback(err?.message || "Không thể đọc cookie từ trình duyệt.", "err");
    return;
  }

  const ok = await copyTextToClipboard(result.code);
  if (ok) {
    flashCopied(triggerBtn);
    const detail = result.summary.map((s) => `${s.domain}: ${s.count}`).join(", ");
    showFeedback(`Đã sao chép ${result.count} cookie (${detail}) — dán vào Cài đặt app.`, "ok");
  } else {
    showFeedback("Không thể sao chép cookie vào clipboard.", "err");
  }
}

function renderActiveTab(tab) {
  const url = typeof tab?.url === "string" ? tab.url : "";
  const isHttp = isHttpUrl(url);
  const isOwn = isOwnAppUrl(url);
  const platformDomain = detectPlatformDomain(url);
  const matched = matchPlatformMediaUrl(url);

  if (platformDomain !== "unknown") {
    els.tabPlatform.textContent = platformDomain;
    els.tabPlatform.className = `pill pill-${platformDomain}`;
  } else if (isHttp) {
    els.tabPlatform.textContent = safeHost(url) || "web";
    els.tabPlatform.className = "pill pill-unknown";
  } else {
    els.tabPlatform.textContent = "unsupported";
    els.tabPlatform.className = "pill pill-unknown";
  }

  els.tabUrl.textContent = url || "Không đọc được URL tab hiện tại";
  els.tabUrl.title = url;

  const showPageActions = !isOwn && isHttp && matched !== null;
  els.btnCopyPage.hidden = !showPageActions;
  els.btnOpenPage.hidden = !showPageActions;
  els.btnCopyPage.disabled = !showPageActions;
  els.btnOpenPage.disabled = !showPageActions;
  els.btnCopyCookies.disabled = !ext.cookies?.getAll;

  if (isOwn) {
    showFeedback("Bạn đang ở trang social-media-flexible.", "info");
  } else if (!isHttp && url) {
    showFeedback("Chỉ hỗ trợ các trang web http:// hoặc https://.", "info");
  } else if (platformDomain !== "unknown" && !matched) {
    showFeedback("Trang này không phải đường dẫn video/media hợp lệ.", "info");
  } else if (matched) {
    showFeedback("");
  } else if (tabItems.length === 0) {
    showFeedback("Chưa phát hiện luồng media trên trang này.", "info");
  } else {
    showFeedback("");
  }
}

function renderMediaList() {
  els.mediaList.replaceChildren();
  const activeUrl = typeof activeTab?.url === "string" ? activeTab.url : "";
  if (detectPlatformDomain(activeUrl) !== "unknown" || tabItems.length === 0) {
    els.mediaSection.hidden = true;
    return;
  }

  els.mediaSection.hidden = false;
  els.mediaHeading.textContent = `Media đã bắt (${tabItems.length})`;

  for (const item of tabItems.slice(0, MAX_POPUP_MEDIA_ITEMS)) {
    const li = document.createElement("li");
    li.className = "media-item";

    const meta = document.createElement("div");
    meta.className = "media-meta";

    const top = document.createElement("div");
    top.className = "media-top";
    const badgeInfo = badgeForItem(item);
    const badge = document.createElement("span");
    badge.className = `kind-badge ${badgeInfo.cls}`;
    badge.textContent = badgeInfo.text;
    const quality = formatMediaQuality(item);
    const displayName = formatMediaDisplayName(item, quality?.text || "");
    const label = document.createElement("span");
    label.className = "media-label";
    label.textContent = displayName;
    label.title = displayName;
    top.append(badge, label);

    if (quality) {
      const qualityEl = document.createElement("span");
      qualityEl.className = `media-quality quality-${quality.kind}`;
      qualityEl.textContent = quality.text;
      top.append(qualityEl);
    }

    const sub = document.createElement("div");
    sub.className = "media-sub";
    const parts = [];
    const sizeText = formatBytesCompact(item.size_bytes);
    if (sizeText) parts.push(sizeText);
    if (item.width > 0 && item.height > 0) parts.push(`${item.width}×${item.height}`);
    const host = safeHost(item.url);
    if (host) parts.push(host);
    sub.textContent = parts.join(" · ");

    meta.append(top, sub);

    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "btn btn-ghost btn-block";
    copyBtn.textContent = "Copy link tải trên máy";
    copyBtn.title = "Sao chép đường dẫn media để dán vào app trên máy";
    copyBtn.addEventListener("click", () => {
      void copyPlainLink(item.url, copyBtn);
    });

    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn btn-primary btn-block";
    btn.textContent = "Tải ngay trên web";
    btn.addEventListener("click", () => {
      void openOnWeb({ url: item.url, referer: item.referer, origin: item.origin });
    });

    li.append(meta, copyBtn, btn);
    els.mediaList.appendChild(li);
  }
}

async function init() {
  els.btnOpenHome.addEventListener("click", async () => {
    await ext.runtime.sendMessage({ action: "OPEN_HOME" });
    window.close();
  });

  els.btnOpenPage.addEventListener("click", () => {
    const matched = matchPlatformMediaUrl(activeTab?.url || "");
    if (matched) {
      void openOnWeb({ url: matched.cleanUrl });
    }
  });

  els.btnCopyPage.addEventListener("click", () => {
    const matched = matchPlatformMediaUrl(activeTab?.url || "");
    if (matched) {
      void copyPlainLink(matched.cleanUrl, els.btnCopyPage);
    }
  });

  els.btnCopyCookies.addEventListener("click", () => {
    void copyVideoCookies(els.btnCopyCookies);
  });

  els.btnClearMedia.addEventListener("click", async () => {
    if (!activeTab?.id) {
      return;
    }
    tabItems = [];
    renderMediaList();
    renderActiveTab(activeTab);
    await ext.runtime.sendMessage({ action: "CLEAR_TAB_MEDIA", tabId: activeTab.id });
  });

  try {
    activeTab = await getActiveTab();
  } catch {
    activeTab = null;
  }

  const activeUrl = typeof activeTab?.url === "string" ? activeTab.url : "";
  const isExternal =
    Boolean(activeTab?.id) &&
    isHttpUrl(activeUrl) &&
    !isOwnAppUrl(activeUrl) &&
    detectPlatformDomain(activeUrl) === "unknown";

  if (isExternal) {
    const tabStorageKey = `${TAB_STORE_PREFIX}${activeTab.id}`;
    let hasLiveUpdate = false;
    if (ext.storage?.onChanged?.addListener) {
      ext.storage.onChanged.addListener((changes, area) => {
        if (area !== "session" || !changes || !(tabStorageKey in changes)) {
          return;
        }
        hasLiveUpdate = true;
        const next = changes[tabStorageKey]?.newValue;
        tabItems = next && typeof next === "object" && Array.isArray(next.items) ? next.items : [];
        renderActiveTab(activeTab);
        renderMediaList();
      });
    }

    try {
      const res = await ext.runtime.sendMessage({
        action: "GET_TAB_MEDIA",
        tabId: activeTab.id,
        tabUrl: activeUrl,
      });
      if (!hasLiveUpdate && res?.ok) {
        tabItems = Array.isArray(res.items) ? res.items : [];
      }
    } catch {
      // Ignore background read errors.
    }
  } else if (activeTab?.id && isHttpUrl(activeUrl) && detectPlatformDomain(activeUrl) !== "unknown") {
    try {
      await ext.runtime.sendMessage({
        action: "GET_TAB_MEDIA",
        tabId: activeTab.id,
        tabUrl: activeUrl,
      });
    } catch {
      // Ignore background sync errors.
    }
  }

  renderActiveTab(activeTab);
  renderMediaList();
}

void init();
