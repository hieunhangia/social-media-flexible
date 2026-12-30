import { ext, getCookiesForDomain } from "./browser-api.js";
import {
  DEFAULT_CONFIG,
  buildDirectImagePayload,
  buildServerDownloadTarget,
  cookieDomainsForUrl,
  isHttpUrl,
  normalizeServerUrl,
  resolveDownloadUrl,
  toBackendCookieItems,
} from "./shared.js";

const CONFIG_STORAGE_KEY = "smf_ext_config";
const CONTEXT_MENU_ID = "smf-download-item";
const CONTEXT_MENU_PATTERNS = [
  "https://*.facebook.com/*",
  "https://fb.watch/*",
  "https://*.instagram.com/*",
  "https://*.tiktok.com/*",
];
const AUTO_DOWNLOAD_POLL_MS = 1500;
const AUTO_DOWNLOAD_MAX_ATTEMPTS = 120;

let badgeTimer = null;
const watchedJobs = new Set();

function isConfigReady(config) {
  return Boolean(config && config.serverUrl && config.apiToken);
}

async function loadConfig() {
  const stored = await ext.storage.local.get(CONFIG_STORAGE_KEY);
  const raw = stored?.[CONFIG_STORAGE_KEY];
  if (!raw || typeof raw !== "object") {
    return { ...DEFAULT_CONFIG };
  }
  let serverUrl = DEFAULT_CONFIG.serverUrl;
  if (typeof raw.serverUrl === "string" && raw.serverUrl.trim().length > 0) {
    try {
      serverUrl = normalizeServerUrl(raw.serverUrl);
    } catch {
      serverUrl = DEFAULT_CONFIG.serverUrl;
    }
  }
  const apiToken =
    typeof raw.apiToken === "string" ? raw.apiToken.trim() : DEFAULT_CONFIG.apiToken;
  const includeCookiesForPrivate =
    typeof raw.includeCookiesForPrivate === "boolean"
      ? raw.includeCookiesForPrivate
      : DEFAULT_CONFIG.includeCookiesForPrivate;
  const autoDownloadToDevice =
    typeof raw.autoDownloadToDevice === "boolean"
      ? raw.autoDownloadToDevice
      : DEFAULT_CONFIG.autoDownloadToDevice;

  return { serverUrl, apiToken, includeCookiesForPrivate, autoDownloadToDevice };
}

async function saveConfig(partial) {
  const current = await loadConfig();
  const next = { ...current };

  if (partial && typeof partial === "object") {
    if (partial.serverUrl !== undefined) {
      const rawUrl = String(partial.serverUrl).trim();
      next.serverUrl = rawUrl ? normalizeServerUrl(rawUrl) : "";
    }
    if (partial.apiToken !== undefined) {
      next.apiToken = String(partial.apiToken).trim();
    }
    if (partial.includeCookiesForPrivate !== undefined) {
      next.includeCookiesForPrivate = Boolean(partial.includeCookiesForPrivate);
    }
    if (partial.autoDownloadToDevice !== undefined) {
      next.autoDownloadToDevice = Boolean(partial.autoDownloadToDevice);
    }
  }

  await ext.storage.local.set({ [CONFIG_STORAGE_KEY]: next });
  return next;
}

async function callServer(config, path, { method = "GET", body } = {}) {
  if (!isConfigReady(config)) {
    return {
      ok: false,
      status: 0,
      code: "unconfigured",
      error: "Chưa cấu hình VPS Server URL hoặc API Token.",
    };
  }
  const url = `${config.serverUrl}${path}`;
  const headers = {
    Authorization: `Bearer ${config.apiToken}`,
  };
  const init = { method, headers };

  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body);
  }

  let response;
  try {
    response = await fetch(url, init);
  } catch (err) {
    return {
      ok: false,
      status: 0,
      code: "network_error",
      error: `Không thể kết nối tới server (${config.serverUrl}): ${err?.message || "offline"}`,
    };
  }

  let payload = null;
  try {
    payload = await response.json();
  } catch {
    payload = null;
  }

  if (!response.ok) {
    const code = payload?.error?.code || `http_${response.status}`;
    const error =
      payload?.error?.message ||
      (response.status === 401
        ? "API Token không hợp lệ (401)."
        : `Server trả lỗi HTTP ${response.status}`);
    return {
      ok: false,
      status: response.status,
      code,
      error,
    };
  }

  return { ok: true, data: payload };
}

async function collectCookiesForUrl(url, cookieStoreId) {
  const domains = cookieDomainsForUrl(url);
  if (domains.length === 0) {
    return [];
  }
  const collected = [];
  for (const domain of domains) {
    try {
      const items = await getCookiesForDomain(domain, cookieStoreId);
      if (Array.isArray(items) && items.length > 0) {
        collected.push(...items);
      }
    } catch {
      // Gracefully skip if browser/container denies cookie permission.
    }
  }
  return toBackendCookieItems(collected);
}

function flashBadge(text, color) {
  if (!ext.action?.setBadgeText) {
    return;
  }
  try {
    ext.action.setBadgeText({ text });
    ext.action.setBadgeBackgroundColor({ color });
  } catch {
    return;
  }
  if (badgeTimer !== null) {
    clearTimeout(badgeTimer);
  }
  badgeTimer = setTimeout(() => {
    badgeTimer = null;
    try {
      ext.action.setBadgeText({ text: "" });
    } catch {
      // Ignore badge clear errors.
    }
  }, 3000);
}

async function registerContextMenu() {
  if (!ext.contextMenus) {
    return;
  }
  try {
    await ext.contextMenus.removeAll();
    ext.contextMenus.create({
      id: CONTEXT_MENU_ID,
      title: "Tải với social-media-flexible",
      contexts: ["page", "link", "image", "video"],
      documentUrlPatterns: CONTEXT_MENU_PATTERNS,
    });
  } catch {
    // Ignore context menu registration errors on restricted environments.
  }
}

async function watchJobForAutoDownload(config, jobId) {
  const id = jobId !== undefined && jobId !== null ? String(jobId).trim() : "";
  if (!id || watchedJobs.has(id) || !isConfigReady(config)) {
    return;
  }
  watchedJobs.add(id);
  let consecutiveErrors = 0;

  try {
    for (let attempt = 0; attempt < AUTO_DOWNLOAD_MAX_ATTEMPTS; attempt += 1) {
      await new Promise((resolve) => setTimeout(resolve, AUTO_DOWNLOAD_POLL_MS));
      const result = await callServer(config, `/api/jobs/${encodeURIComponent(id)}`);
      if (!result.ok) {
        if (
          result.status === 401 ||
          result.status === 404 ||
          result.code === "unconfigured"
        ) {
          return;
        }
        consecutiveErrors += 1;
        if (consecutiveErrors >= 3) {
          return;
        }
        continue;
      }

      consecutiveErrors = 0;
      const job = result.data;
      const status = job?.status;
      if (status === "completed") {
        const target = buildServerDownloadTarget(config.serverUrl, job);
        if (target && ext.downloads?.download) {
          const linkRes = await callServer(config, target.linkPath);
          if (!linkRes.ok) {
            return;
          }
          const downloadUrl = resolveDownloadUrl(config.serverUrl, linkRes.data?.url);
          if (!downloadUrl) {
            return;
          }
          try {
            await ext.downloads.download({
              url: downloadUrl,
              filename: target.filename,
              saveAs: false,
            });
            flashBadge("DL", "#38bdf8");
          } catch {
            // Ignore browser download initiation failures cleanly.
          }
        }
        return;
      }
      if (status === "failed" || status === "canceled") {
        return;
      }
    }
  } finally {
    watchedJobs.delete(id);
  }
}

async function submitUrlJob(config, { url, title, includeCookies, cookieStoreId }) {
  if (!isHttpUrl(url)) {
    return { ok: false, status: 0, error: "URL không hợp lệ (chỉ hỗ trợ http/https)." };
  }
  const body = {
    source_url: url,
    title: typeof title === "string" && title.trim() ? title.trim() : null,
  };
  if (includeCookies === true) {
    const cookies = await collectCookiesForUrl(url, cookieStoreId);
    if (cookies.length > 0) {
      body.cookies = cookies;
    }
  }
  const result = await callServer(config, "/api/jobs", { method: "POST", body });
  if (result.ok) {
    flashBadge("OK", "#22c55e");
    if (config.autoDownloadToDevice === true && result.data?.id) {
      void watchJobForAutoDownload(config, result.data.id);
    }
    return { ok: true, job: result.data };
  }
  flashBadge("ERR", "#ef4444");
  return { ok: false, status: result.status, code: result.code, error: result.error };
}

async function submitDirectJob(config, { sourceUrl, title, items, includeCookies, cookieStoreId }) {
  if (!isHttpUrl(sourceUrl)) {
    return { ok: false, status: 0, error: "sourceUrl không hợp lệ." };
  }
  if (!Array.isArray(items) || items.length === 0) {
    return { ok: false, status: 0, error: "Danh sách direct_items không được rỗng." };
  }
  const normalizedItems = items.map((item) => {
    if (!item || typeof item !== "object") {
      return item;
    }
    const headers =
      item.headers && typeof item.headers === "object" ? { ...item.headers } : {};
    if (!headers.Referer && !headers.referer) {
      headers.Referer = sourceUrl;
    }
    return { ...item, headers };
  });
  const body = {
    source_url: sourceUrl,
    title: typeof title === "string" && title.trim() ? title.trim() : null,
    direct_items: normalizedItems,
  };
  if (includeCookies === true) {
    const cookies = await collectCookiesForUrl(sourceUrl, cookieStoreId);
    if (cookies.length > 0) {
      body.cookies = cookies;
    }
  }
  const result = await callServer(config, "/api/jobs", { method: "POST", body });
  if (result.ok) {
    flashBadge("OK", "#22c55e");
    if (config.autoDownloadToDevice === true && result.data?.id) {
      void watchJobForAutoDownload(config, result.data.id);
    }
    return { ok: true, job: result.data };
  }
  flashBadge("ERR", "#ef4444");
  return { ok: false, status: result.status, code: result.code, error: result.error };
}

ext.runtime.onInstalled.addListener(() => {
  void registerContextMenu();
});

if (ext.runtime.onStartup) {
  ext.runtime.onStartup.addListener(() => {
    void registerContextMenu();
  });
}

if (ext.contextMenus?.onClicked) {
  ext.contextMenus.onClicked.addListener((info, tab) => {
    if (info.menuItemId !== CONTEXT_MENU_ID) {
      return;
    }
    void (async () => {
      const config = await loadConfig();
      const pageUrl = info.pageUrl || tab?.url || "";
      const cookieStoreId = tab?.cookieStoreId;

      if (
        (info.mediaType === "image" || info.mediaType === "video") &&
        isHttpUrl(info.srcUrl)
      ) {
        try {
          const payload = buildDirectImagePayload(
            pageUrl,
            info.srcUrl,
            info.mediaType,
            tab?.title || null,
          );
          await submitDirectJob(config, {
            sourceUrl: payload.source_url,
            title: payload.title,
            items: payload.direct_items,
            includeCookies: config.includeCookiesForPrivate,
            cookieStoreId,
          });
        } catch {
          flashBadge("ERR", "#ef4444");
        }
        return;
      }

      const targetUrl = info.linkUrl || pageUrl;
      await submitUrlJob(config, {
        url: targetUrl,
        title: tab?.title || null,
        includeCookies: config.includeCookiesForPrivate,
        cookieStoreId,
      });
    })();
  });
}

async function handleMessage(msg, sender) {
  if (!msg || typeof msg !== "object") {
    return { ok: false, error: "invalid message" };
  }

  switch (msg.action) {
    case "GET_CONFIG": {
      const config = await loadConfig();
      return { ok: true, config };
    }
    case "SAVE_CONFIG": {
      const config = await saveConfig(msg.config);
      return { ok: true, config };
    }
    case "CHECK_SERVER": {
      const config = await loadConfig();
      const result = await callServer(config, "/api/system/status");
      if (result.ok) {
        return { ok: true, status: result.data };
      }
      return { ok: false, status: result.status, code: result.code, error: result.error };
    }
    case "GET_RECENT_JOBS": {
      const config = await loadConfig();
      const result = await callServer(config, "/api/jobs?limit=6");
      if (result.ok) {
        const jobs = Array.isArray(result.data?.jobs) ? result.data.jobs : [];
        return { ok: true, jobs };
      }
      return { ok: false, status: result.status, code: result.code, error: result.error };
    }
    case "SUBMIT_TAB_URL": {
      const config = await loadConfig();
      const cookieStoreId = msg.cookieStoreId || sender?.tab?.cookieStoreId;
      const includeCookies =
        msg.includeCookies === undefined
          ? config.includeCookiesForPrivate
          : msg.includeCookies === true;
      return submitUrlJob(config, {
        url: msg.url,
        title: msg.title,
        includeCookies,
        cookieStoreId,
      });
    }
    case "SUBMIT_DIRECT_MEDIA": {
      const config = await loadConfig();
      const cookieStoreId = msg.cookieStoreId || sender?.tab?.cookieStoreId;
      const includeCookies =
        msg.includeCookies === undefined
          ? config.includeCookiesForPrivate
          : msg.includeCookies === true;
      return submitDirectJob(config, {
        sourceUrl: msg.sourceUrl,
        title: msg.title,
        items: msg.items,
        includeCookies,
        cookieStoreId,
      });
    }
    case "OPEN_WEB_UI": {
      const config = await loadConfig();
      if (!config.serverUrl) {
        return { ok: false, error: "Chưa cấu hình VPS Server URL." };
      }
      await ext.tabs.create({ url: config.serverUrl });
      return { ok: true };
    }
    default:
      return { ok: false, error: "unknown action" };
  }
}

ext.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  (async () => {
    try {
      const response = await handleMessage(msg, sender);
      sendResponse(response);
    } catch (err) {
      sendResponse({
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  })();
  return true;
});
