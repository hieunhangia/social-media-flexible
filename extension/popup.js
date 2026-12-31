import { ext, getActiveTab } from "./browser-api.js";
import {
  SUPPORTED_VIDEO_COOKIE_DOMAINS,
  TAB_STORE_PREFIX,
  buildAllVideoCookiesCode,
  buildCaptureRedirectUrl,
  buildDesktopCaptureCode,
  copyTextToClipboard,
  detectPlatform,
  formatBytesCompact,
  formatMediaDisplayName,
  formatMediaQuality,
  getCookieQueryTarget,
  isHttpUrl,
  isOwnAppUrl,
  isYoutubeUrl,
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
  btnOpenAllImages: document.getElementById("btn-open-all-images"),
  btnCopyAllImages: document.getElementById("btn-copy-all-images"),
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
let youtubeDetected = false;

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

async function openCapture(items = []) {
  if (!activeTab || !isHttpUrl(activeTab.url)) {
    return;
  }
  let url;
  try {
    url = buildCaptureRedirectUrl({
      sourceUrl: activeTab.url,
      title: activeTab.title || null,
      items,
    });
  } catch (err) {
    showFeedback(err?.message || "Không thể tạo liên kết chuyển hướng.", "err");
    return;
  }

  try {
    const res = await ext.runtime.sendMessage({ action: "OPEN_CAPTURE_URL", url });
    if (res?.ok) {
      window.close();
      return;
    }
    showFeedback(res?.error || "Không thể mở trang tải.", "err");
  } catch (err) {
    showFeedback(err?.message || "Lỗi giao tiếp extension.", "err");
  }
}

async function copyCaptureCode(items = [], triggerBtn = null) {
  if (!activeTab || !isHttpUrl(activeTab.url)) {
    return;
  }
  let code;
  try {
    code = buildDesktopCaptureCode({
      sourceUrl: activeTab.url,
      title: activeTab.title || null,
      items,
    });
  } catch (err) {
    showFeedback(err?.message || "Không thể tạo mã cho app binary.", "err");
    return;
  }

  const ok = await copyTextToClipboard(code);
  if (ok) {
    flashCopied(triggerBtn);
    showFeedback("Đã sao chép mã — dán vào app trên máy để tải.", "ok");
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
  const platform = detectPlatform(url);

  if (platform !== "unknown") {
    els.tabPlatform.textContent = platform;
    els.tabPlatform.className = `pill pill-${platform}`;
  } else if (isYoutubeUrl(url)) {
    els.tabPlatform.textContent = "youtube";
    els.tabPlatform.className = "pill pill-youtube";
  } else if (isHttp) {
    els.tabPlatform.textContent = safeHost(url) || "web";
    els.tabPlatform.className = "pill pill-unknown";
  } else {
    els.tabPlatform.textContent = "unsupported";
    els.tabPlatform.className = "pill pill-unknown";
  }

  els.tabUrl.textContent = url || "Không đọc được URL tab hiện tại";
  els.tabUrl.title = url;

  const canOpen = isHttp && !isOwn;
  els.btnOpenPage.disabled = !canOpen;
  els.btnCopyPage.disabled = !canOpen;
  els.btnCopyCookies.disabled = !ext.cookies?.getAll;
  if (isOwn) {
    showFeedback("Bạn đang ở trang social-media-flexible.", "info");
  } else if (!isHttp && url) {
    showFeedback("Chỉ hỗ trợ các trang web http:// hoặc https://.", "info");
  } else if (youtubeDetected || isYoutubeUrl(url)) {
    showFeedback("Phát hiện YouTube — copy mã cho app trên máy hoặc tải trên web.", "info");
  } else {
    showFeedback("");
  }
}

function renderMediaList() {
  els.mediaList.replaceChildren();
  if (tabItems.length === 0) {
    els.mediaSection.hidden = true;
    return;
  }

  els.mediaSection.hidden = false;
  els.mediaHeading.textContent = `Media đã bắt (${tabItems.length})`;

  const images = tabItems.filter((item) => item.media_kind === "image");
  if (images.length >= 2) {
    els.btnOpenAllImages.hidden = false;
    els.btnOpenAllImages.textContent = `Tất cả ảnh (${images.length})`;
    els.btnCopyAllImages.hidden = false;
  } else {
    els.btnOpenAllImages.hidden = true;
    els.btnCopyAllImages.hidden = true;
  }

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
    copyBtn.textContent = "Copy mã để tải tại app trên máy";
    copyBtn.title = "Sao chép mã đã encode để dán vào app trên máy";
    copyBtn.addEventListener("click", () => {
      void copyCaptureCode([item], copyBtn);
    });

    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn btn-primary btn-block";
    btn.textContent = "Tải ngay trên web";
    btn.addEventListener("click", () => {
      void openCapture([item]);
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
    void openCapture([]);
  });

  els.btnCopyPage.addEventListener("click", () => {
    void copyCaptureCode([], els.btnCopyPage);
  });

  els.btnCopyCookies.addEventListener("click", () => {
    void copyVideoCookies(els.btnCopyCookies);
  });

  els.btnOpenAllImages.addEventListener("click", () => {
    const images = tabItems.filter((item) => item.media_kind === "image");
    if (images.length > 0) {
      void openCapture(images);
    }
  });

  els.btnCopyAllImages.addEventListener("click", () => {
    const images = tabItems.filter((item) => item.media_kind === "image");
    if (images.length > 0) {
      void copyCaptureCode(images, els.btnCopyAllImages);
    }
  });

  els.btnClearMedia.addEventListener("click", async () => {
    if (!activeTab?.id) {
      return;
    }
    tabItems = [];
    youtubeDetected = false;
    renderMediaList();
    renderActiveTab(activeTab);
    await ext.runtime.sendMessage({ action: "CLEAR_TAB_MEDIA", tabId: activeTab.id });
  });

  try {
    activeTab = await getActiveTab();
  } catch {
    activeTab = null;
  }

  if (activeTab?.id && isHttpUrl(activeTab.url) && !isOwnAppUrl(activeTab.url)) {
    const tabStorageKey = `${TAB_STORE_PREFIX}${activeTab.id}`;
    let hasLiveUpdate = false;
    if (ext.storage?.onChanged?.addListener) {
      ext.storage.onChanged.addListener((changes, area) => {
        if (area !== "session" || !changes || !(tabStorageKey in changes)) {
          return;
        }
        hasLiveUpdate = true;
        const next = changes[tabStorageKey]?.newValue;
        if (!next || typeof next !== "object") {
          tabItems = [];
          youtubeDetected = false;
        } else {
          tabItems = Array.isArray(next.items) ? next.items : [];
          youtubeDetected = Boolean(next.youtubeDetected);
        }
        renderActiveTab(activeTab);
        renderMediaList();
      });
    }

    try {
      const res = await ext.runtime.sendMessage({
        action: "GET_TAB_MEDIA",
        tabId: activeTab.id,
      });
      if (!hasLiveUpdate && res?.ok) {
        tabItems = Array.isArray(res.items) ? res.items : [];
        youtubeDetected = Boolean(res.youtubeDetected);
      }
    } catch {
      // Ignore background read errors.
    }
  }

  renderActiveTab(activeTab);
  renderMediaList();
}

void init();
