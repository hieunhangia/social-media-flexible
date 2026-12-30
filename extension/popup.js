import { ext, getActiveTab } from "./browser-api.js";
import {
  detectPlatform,
  isHttpUrl,
  normalizeServerUrl,
  statusLabel,
} from "./shared.js";

const ACTIVE_STATUSES = new Set(["queued", "extracting", "downloading", "remuxing", "uploading"]);
const POLL_INTERVAL_MS = 2000;

const els = {
  connBadge: document.getElementById("conn-badge"),
  btnOpenUi: document.getElementById("btn-open-ui"),
  tabPlatform: document.getElementById("tab-platform"),
  tabUrl: document.getElementById("tab-url"),
  chkCookies: document.getElementById("chk-cookies"),
  chkAutoDownload: document.getElementById("chk-auto-download"),
  btnDownloadTab: document.getElementById("btn-download-tab"),
  actionFeedback: document.getElementById("action-feedback"),
  btnRefreshJobs: document.getElementById("btn-refresh-jobs"),
  recentJobs: document.getElementById("recent-jobs"),
  recentEmpty: document.getElementById("recent-empty"),
  settingsDetails: document.getElementById("settings-details"),
  inputServerUrl: document.getElementById("input-server-url"),
  inputApiToken: document.getElementById("input-api-token"),
  btnSaveSettings: document.getElementById("btn-save-settings"),
  settingsFeedback: document.getElementById("settings-feedback"),
};

let activeTab = null;
let pollTimer = null;

function sendBg(message) {
  return ext.runtime.sendMessage(message);
}

function setConnBadge(text, variant = "") {
  els.connBadge.textContent = text;
  els.connBadge.className = variant ? `badge ${variant}` : "badge";
}

function showFeedback(el, message, variant = "info") {
  if (!message) {
    el.textContent = "";
    el.hidden = true;
    return;
  }
  el.textContent = message;
  el.className = `feedback ${variant}`;
  el.hidden = false;
}

function stopPolling() {
  if (pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

function syncPolling(jobs) {
  const hasActive = Array.isArray(jobs) && jobs.some((job) => ACTIVE_STATUSES.has(job.status));
  if (hasActive && pollTimer === null) {
    pollTimer = setInterval(() => {
      void loadRecentJobs();
    }, POLL_INTERVAL_MS);
  } else if (!hasActive) {
    stopPolling();
  }
}

function handleAuthFailure(message) {
  setConnBadge("Lỗi token (401)", "err");
  showFeedback(
    els.settingsFeedback,
    message || "Lỗi token (401). Vui lòng kiểm tra API Token và nhấn Lưu & Kiểm tra.",
    "err",
  );
  els.settingsDetails.open = true;
}

function renderActiveTab(tab) {
  const url = typeof tab?.url === "string" ? tab.url : "";
  const platform = detectPlatform(url);
  els.tabPlatform.textContent = platform;
  els.tabPlatform.className = `pill pill-${platform}`;
  els.tabUrl.textContent = url || "Không đọc được URL tab hiện tại";
  els.tabUrl.title = url;

  const downloadable = isHttpUrl(url);
  els.btnDownloadTab.disabled = !downloadable;
  if (!downloadable && url) {
    showFeedback(els.actionFeedback, "Trang này không hỗ trợ tải (chỉ hỗ trợ http/https).", "info");
  }
}

function renderJobs(jobs) {
  while (els.recentJobs.firstChild) {
    els.recentJobs.removeChild(els.recentJobs.firstChild);
  }

  if (!Array.isArray(jobs) || jobs.length === 0) {
    els.recentEmpty.hidden = false;
    return;
  }

  els.recentEmpty.hidden = true;
  for (const job of jobs) {
    const item = document.createElement("li");
    item.className = "job-item";

    const top = document.createElement("div");
    top.className = "job-top";

    const title = document.createElement("span");
    title.className = "job-title";
    title.textContent = job.title || job.source_url || "Không có tiêu đề";
    title.title = job.source_url || "";

    const status = document.createElement("span");
    status.className = `job-status status-${job.status || "unknown"}`;
    status.textContent = statusLabel(job.status);

    top.appendChild(title);
    top.appendChild(status);
    item.appendChild(top);

    if (ACTIVE_STATUSES.has(job.status)) {
      const progress = document.createElement("div");
      progress.className = "job-progress";

      const bar = document.createElement("div");
      bar.className = "job-progress-bar";
      const pct = Math.max(0, Math.min(100, Number(job.progress_percent) || 0));
      bar.style.width = `${pct}%`;

      progress.appendChild(bar);
      item.appendChild(progress);
    }

    els.recentJobs.appendChild(item);
  }
}

async function loadConfigIntoUi() {
  const res = await sendBg({ action: "GET_CONFIG" });
  if (res?.ok && res.config) {
    els.inputServerUrl.value = res.config.serverUrl || "";
    els.inputApiToken.value = res.config.apiToken || "";
    els.chkCookies.checked = res.config.includeCookiesForPrivate !== false;
    els.chkAutoDownload.checked = res.config.autoDownloadToDevice === true;
    return res.config;
  }
  return {
    serverUrl: "",
    apiToken: "",
    includeCookiesForPrivate: true,
    autoDownloadToDevice: false,
  };
}

async function checkServer() {
  setConnBadge("Đang kiểm tra", "warn");
  const res = await sendBg({ action: "CHECK_SERVER" });
  if (res?.ok) {
    const version = res.status?.version ? ` v${res.status.version}` : "";
    setConnBadge(`Online${version}`, "ok");
    return true;
  }
  if (res?.status === 401) {
    handleAuthFailure(res.error);
    return false;
  }
  setConnBadge("Offline", "err");
  return false;
}

async function loadRecentJobs() {
  const res = await sendBg({ action: "GET_RECENT_JOBS" });
  if (res?.ok) {
    renderJobs(res.jobs);
    syncPolling(res.jobs);
    return;
  }
  stopPolling();
  if (res?.status === 401) {
    handleAuthFailure(res.error);
  }
}

async function onDownloadTab() {
  if (!activeTab || !isHttpUrl(activeTab.url)) {
    return;
  }
  els.btnDownloadTab.disabled = true;
  showFeedback(els.actionFeedback, "Đang gửi yêu cầu...", "info");

  try {
    const res = await sendBg({
      action: "SUBMIT_TAB_URL",
      url: activeTab.url,
      title: activeTab.title || null,
      includeCookies: els.chkCookies.checked,
      cookieStoreId: activeTab.cookieStoreId,
    });

    if (res?.ok) {
      showFeedback(els.actionFeedback, "Đã thêm vào hàng đợi tải.", "ok");
      await loadRecentJobs();
    } else if (res?.status === 401) {
      showFeedback(els.actionFeedback, "Lỗi token (401). Kiểm tra Cài đặt kết nối.", "err");
      handleAuthFailure(res.error);
    } else {
      showFeedback(els.actionFeedback, res?.error || "Không thể gửi tác vụ tới server.", "err");
    }
  } catch (err) {
    showFeedback(els.actionFeedback, err?.message || "Lỗi kết nối extension.", "err");
  } finally {
    els.btnDownloadTab.disabled = !isHttpUrl(activeTab?.url);
  }
}

async function onSaveSettings() {
  let normalized;
  try {
    normalized = normalizeServerUrl(els.inputServerUrl.value);
  } catch (err) {
    showFeedback(els.settingsFeedback, err?.message || "Server URL không hợp lệ.", "err");
    return;
  }

  const token = els.inputApiToken.value.trim();
  if (!token) {
    showFeedback(els.settingsFeedback, "API Token không được để trống.", "err");
    return;
  }

  if (ext.permissions?.request) {
    let granted = false;
    try {
      granted = await ext.permissions.request({ origins: [`${normalized}/*`] });
    } catch (err) {
      showFeedback(
        els.settingsFeedback,
        err?.message || "Không thể yêu cầu quyền truy cập tới domain HTTPS.",
        "err",
      );
      return;
    }
    if (!granted) {
      showFeedback(
        els.settingsFeedback,
        `Chưa được cấp quyền truy cập tới ${normalized}.`,
        "err",
      );
      return;
    }
  }

  els.btnSaveSettings.disabled = true;
  showFeedback(els.settingsFeedback, "Đang lưu...", "info");

  try {
    const saveRes = await sendBg({
      action: "SAVE_CONFIG",
      config: {
        serverUrl: normalized,
        apiToken: token,
        includeCookiesForPrivate: els.chkCookies.checked,
        autoDownloadToDevice: els.chkAutoDownload.checked,
      },
    });
    if (!saveRes?.ok) {
      showFeedback(els.settingsFeedback, saveRes?.error || "Cấu hình không hợp lệ.", "err");
      return;
    }

    els.inputServerUrl.value = saveRes.config.serverUrl;
    els.inputApiToken.value = saveRes.config.apiToken;
    els.btnOpenUi.disabled = false;
    els.btnDownloadTab.disabled = !isHttpUrl(activeTab?.url);

    const online = await checkServer();
    if (online) {
      showFeedback(els.settingsFeedback, "Đã lưu và kết nối thành công.", "ok");
      await loadRecentJobs();
    } else if (els.connBadge.textContent !== "Lỗi token (401)") {
      showFeedback(els.settingsFeedback, "Đã lưu nhưng chưa kết nối được tới server.", "err");
    }
  } catch (err) {
    showFeedback(els.settingsFeedback, err?.message || "Không thể lưu cấu hình.", "err");
  } finally {
    els.btnSaveSettings.disabled = false;
  }
}

async function init() {
  els.btnOpenUi.addEventListener("click", () => {
    void sendBg({ action: "OPEN_WEB_UI" });
  });
  els.btnDownloadTab.addEventListener("click", () => {
    void onDownloadTab();
  });
  els.btnRefreshJobs.addEventListener("click", () => {
    void loadRecentJobs();
  });
  els.btnSaveSettings.addEventListener("click", () => {
    void onSaveSettings();
  });
  els.chkAutoDownload.addEventListener("change", () => {
    void sendBg({
      action: "SAVE_CONFIG",
      config: { autoDownloadToDevice: els.chkAutoDownload.checked },
    });
  });
  window.addEventListener("unload", stopPolling);

  try {
    activeTab = await getActiveTab();
  } catch {
    activeTab = null;
  }
  renderActiveTab(activeTab);

  const config = await loadConfigIntoUi();
  if (!config.serverUrl || !config.apiToken) {
    setConnBadge("Chưa cấu hình", "warn");
    els.settingsDetails.open = true;
    els.btnOpenUi.disabled = true;
    els.btnDownloadTab.disabled = true;
    showFeedback(
      els.settingsFeedback,
      "Nhập VPS Server URL (https://...) và API Token rồi nhấn Lưu & Kiểm tra.",
      "info",
    );
    return;
  }

  els.btnOpenUi.disabled = false;
  const online = await checkServer();
  if (online) {
    await loadRecentJobs();
  }
}

void init();
