import {
  ApiError,
  buildWsUrl,
  cancelJob,
  createJob,
  fetchJobArchiveLink,
  fetchJobFileLink,
  getJob,
  getStoredToken,
  retryJob,
  setStoredToken,
} from "/static/api.js";
import {
  buildCreateJobBody,
  decodeCaptureHash,
  extractHostname,
  inferMediaFormat,
  summarizeCaptureMedia,
} from "/static/capture-payload.js";
import {
  formatBytes,
  formatExpiryCountdown,
  formatSpeed,
  statusLabel,
} from "/static/format.js";

const ACTIVE_STATUSES = new Set(["queued", "extracting", "downloading", "remuxing"]);
const RETRYABLE_STATUSES = new Set(["failed", "canceled"]);
const FALLBACK_POLL_MS = 2000;
const EXPIRY_REFRESH_MS = 30000;

const state = {
  payload: null,
  selectedIndices: new Set(),
  currentJob: null,
  ws: null,
  pollTimer: null,
  expiryTimer: null,
  autoDownloadedJobIds: new Set(),
  inFlight: false,
};

const els = {
  btnSettings: document.getElementById("btn-settings"),
  tokenPanel: document.getElementById("token-panel"),
  tokenAlert: document.getElementById("token-alert"),
  inputToken: document.getElementById("input-token"),
  btnToggleToken: document.getElementById("btn-toggle-token"),
  btnSaveToken: document.getElementById("btn-save-token"),
  captureInvalid: document.getElementById("capture-invalid"),
  captureInvalidText: document.getElementById("capture-invalid-text"),
  captureCard: document.getElementById("capture-card"),
  captureBadges: document.getElementById("capture-badges"),
  inputTitle: document.getElementById("input-title"),
  sourceUrlLink: document.getElementById("source-url-link"),
  modeSummary: document.getElementById("mode-summary"),
  mediaItemsSection: document.getElementById("media-items-section"),
  selectionToolbar: document.getElementById("selection-toolbar"),
  selectionCount: document.getElementById("selection-count"),
  btnSelectAll: document.getElementById("btn-select-all"),
  btnClearSelection: document.getElementById("btn-clear-selection"),
  mediaItemsList: document.getElementById("media-items-list"),
  chkAutoSave: document.getElementById("chk-auto-save"),
  captureError: document.getElementById("capture-error"),
  btnDownloadNow: document.getElementById("btn-download-now"),
  jobPanel: document.getElementById("job-panel"),
  jobContainer: document.getElementById("job-container"),
  toastContainer: document.getElementById("toast-container"),
};

function showToast(message, variant = "info", durationMs = 4500) {
  const toast = document.createElement("div");
  toast.className = `toast ${variant}`;
  toast.textContent = message;
  els.toastContainer.appendChild(toast);
  window.setTimeout(() => toast.remove(), durationMs);
}

function setTokenPanelOpen(open, alertMessage = "") {
  els.tokenPanel.hidden = !open;
  els.btnSettings.setAttribute("aria-expanded", open ? "true" : "false");
  if (alertMessage) {
    els.tokenAlert.textContent = alertMessage;
    els.tokenAlert.hidden = false;
  } else {
    els.tokenAlert.textContent = "";
    els.tokenAlert.hidden = true;
  }
}

function showCaptureError(message) {
  if (!message) {
    els.captureError.textContent = "";
    els.captureError.hidden = true;
    return;
  }
  els.captureError.textContent = message;
  els.captureError.hidden = false;
}

function createBadge(text, extraClass = "") {
  const span = document.createElement("span");
  span.className = extraClass ? `badge ${extraClass}` : "badge";
  span.textContent = text;
  return span;
}

function stopTracking() {
  if (state.ws) {
    const socket = state.ws;
    state.ws = null;
    socket.onopen = null;
    socket.onmessage = null;
    socket.onerror = null;
    socket.onclose = null;
    try {
      socket.close();
    } catch {
      // Ignore close error.
    }
  }
  if (state.pollTimer !== null) {
    window.clearInterval(state.pollTimer);
    state.pollTimer = null;
  }
  if (state.expiryTimer !== null) {
    window.clearInterval(state.expiryTimer);
    state.expiryTimer = null;
  }
}

function handleAuthFailure(message) {
  setTokenPanelOpen(
    true,
    message || "API Token chưa hợp lệ (401). Vui lòng nhập đúng API_TOKEN và nhấn Lưu token.",
  );
}

async function triggerTempDownload(fetchLinkFn, fallbackFilename) {
  try {
    const link = await fetchLinkFn();
    if (!link || !link.url) {
      showToast("Không lấy được liên kết tải xuống.", "err");
      return;
    }
    const anchor = document.createElement("a");
    anchor.href = link.url;
    anchor.setAttribute("download", link.filename || fallbackFilename || "");
    anchor.rel = "noopener noreferrer";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    const mins = Math.max(1, Math.ceil((Number(link.expires_in_seconds) || 0) / 60));
    showToast(`Đang tải file về máy (link còn hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure();
      return;
    }
    if (err instanceof ApiError && err.status === 410) {
      showToast("File và link tải đã hết hạn và bị xóa khỏi hệ thống.", "warn");
      return;
    }
    showToast(`Không thể tải file: ${err.message}`, "err");
  }
}

async function copyTempLink(fetchLinkFn) {
  try {
    const link = await fetchLinkFn();
    if (!link || !link.url) {
      showToast("Không lấy được liên kết tải xuống.", "err");
      return;
    }
    const absUrl = new URL(link.url, window.location.origin).toString();
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(absUrl);
    } else {
      const textarea = document.createElement("textarea");
      textarea.value = absUrl;
      textarea.style.position = "fixed";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      document.execCommand("copy");
      textarea.remove();
    }
    const mins = Math.max(1, Math.ceil((Number(link.expires_in_seconds) || 0) / 60));
    showToast(`Đã sao chép link tạm (hết hạn sau ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure();
      return;
    }
    if (err instanceof ApiError && err.status === 410) {
      showToast("File và link tải đã hết hạn.", "warn");
      return;
    }
    showToast(`Không thể sao chép link: ${err.message}`, "err");
  }
}

function updateSelectionUi() {
  const items = state.payload?.items || [];
  if (items.length <= 1) {
    els.selectionToolbar.hidden = true;
    els.btnDownloadNow.disabled = state.inFlight;
    return;
  }
  els.selectionToolbar.hidden = false;
  const count = state.selectedIndices.size;
  els.selectionCount.textContent = `Đã chọn ${count}/${items.length} mục`;
  els.btnDownloadNow.disabled = state.inFlight || count === 0;
}

function renderPayload() {
  const payload = state.payload;
  if (!payload) {
    els.captureCard.hidden = true;
    return;
  }

  els.captureInvalid.hidden = true;
  els.captureCard.hidden = false;
  showCaptureError("");

  const summary = summarizeCaptureMedia(payload);
  els.captureBadges.replaceChildren();
  const platformLabel =
    payload.platform !== "unknown" ? payload.platform : summary.sourceHost || "web";
  els.captureBadges.appendChild(createBadge(platformLabel, `platform-${payload.platform}`));
  els.captureBadges.appendChild(
    createBadge(summary.laneLabel, summary.lane === "direct" ? "lane-direct" : "lane-server"),
  );
  els.captureBadges.appendChild(createBadge(summary.kindLabel));
  if (summary.totalKnownBytes > 0) {
    els.captureBadges.appendChild(createBadge(formatBytes(summary.totalKnownBytes), "ok"));
  }

  els.inputTitle.value = payload.title || "";
  els.sourceUrlLink.href = payload.source_url;
  els.sourceUrlLink.textContent = payload.source_url;

  if (summary.lane === "server") {
    els.modeSummary.textContent =
      "VPS sẽ tự động phân tích và trích xuất media chất lượng cao nhất từ trang nguồn bằng yt-dlp / gallery-dl.";
    els.mediaItemsSection.hidden = true;
    els.mediaItemsList.replaceChildren();
    updateSelectionUi();
    return;
  }

  if (summary.hasManifest) {
    els.modeSummary.textContent =
      "Luồng HLS / DASH sẽ được VPS tải đa luồng và pipe trực tiếp sang FFmpeg để ghép lossless sang MP4 (lưu tạm 1 giờ).";
  } else if (summary.hasDashAudio) {
    els.modeSummary.textContent =
      "Video và âm thanh tách rời sẽ được tải song song đa luồng và ghép lossless bằng ffmpeg.";
  } else {
    els.modeSummary.textContent =
      "Media sẽ được VPS tải trực tiếp bằng engine đa luồng (tối đa 8 kết nối), lưu tạm 1 giờ ngay trong container.";
  }

  els.mediaItemsSection.hidden = false;
  els.mediaItemsList.replaceChildren();
  const multi = payload.items.length > 1;

  payload.items.forEach((item, idx) => {
    const row = document.createElement("div");
    row.className = "capture-item";

    if (multi) {
      const checkWrap = document.createElement("label");
      checkWrap.className = "capture-check";
      const checkbox = document.createElement("input");
      checkbox.type = "checkbox";
      checkbox.checked = state.selectedIndices.has(idx);
      checkbox.addEventListener("change", () => {
        if (checkbox.checked) {
          state.selectedIndices.add(idx);
        } else {
          state.selectedIndices.delete(idx);
        }
        updateSelectionUi();
      });
      checkWrap.appendChild(checkbox);
      row.appendChild(checkWrap);
    }

    const preview = document.createElement("div");
    preview.className = "capture-thumb-wrap";
    if (item.media_kind === "image") {
      const img = document.createElement("img");
      img.className = "capture-thumb";
      img.src = item.url;
      img.alt = item.label || "Ảnh xem trước";
      img.loading = "lazy";
      img.referrerPolicy = "no-referrer";
      img.addEventListener("error", () => {
        const fallback = document.createElement("div");
        fallback.className = "capture-thumb-fallback kind-image";
        fallback.textContent = "IMG";
        preview.replaceChildren(fallback);
      });
      preview.appendChild(img);
    } else {
      const icon = document.createElement("div");
      const cls =
        item.delivery === "manifest_ffmpeg"
          ? "stream-hls"
          : item.media_kind === "audio"
            ? "kind-audio"
            : item.audio_url
              ? "stream-dash"
              : "kind-video";
      icon.className = `capture-thumb-fallback ${cls}`;
      icon.textContent =
        item.delivery === "manifest_ffmpeg"
          ? item.url.split(/[?#]/, 1)[0].toLowerCase().endsWith(".mpd")
            ? "DASH"
            : "HLS"
          : item.media_kind === "audio"
            ? "AUDIO"
            : item.audio_url
              ? "HD+A"
              : "VIDEO";
      preview.appendChild(icon);
    }
    row.appendChild(preview);

    const info = document.createElement("div");
    info.className = "capture-item-info";

    const titleLine = document.createElement("div");
    titleLine.className = "capture-item-title";
    titleLine.textContent = item.filename_hint || item.label || item.media_kind;
    info.appendChild(titleLine);

    const tags = document.createElement("div");
    tags.className = "job-badges";
    tags.appendChild(createBadge(inferMediaFormat(item)));
    if (item.width > 0 && item.height > 0) {
      tags.appendChild(createBadge(`${item.width}×${item.height}`));
    }
    if (item.size_bytes > 0) {
      tags.appendChild(createBadge(formatBytes(item.size_bytes), "ok"));
    }
    const cdnHost = extractHostname(item.url);
    if (cdnHost) {
      tags.appendChild(createBadge(cdnHost));
    }
    if (item.audio_url) {
      tags.appendChild(createBadge("Có track âm thanh riêng", "lane-server"));
    }
    info.appendChild(tags);

    const urlLine = document.createElement("div");
    urlLine.className = "capture-item-url";
    urlLine.textContent = item.url;
    info.appendChild(urlLine);

    row.appendChild(info);
    els.mediaItemsList.appendChild(row);
  });

  updateSelectionUi();
}

function maybeAutoSaveCompletedJob(job) {
  if (!job || job.status !== "completed" || !els.chkAutoSave.checked) {
    return;
  }
  if (state.autoDownloadedJobIds.has(job.id)) {
    return;
  }
  const outputs = Array.isArray(job.output_files) ? job.output_files : [];
  if (outputs.length === 0) {
    return;
  }
  const expiry = formatExpiryCountdown(job.expires_at_ms);
  if (expiry.expired) {
    return;
  }
  state.autoDownloadedJobIds.add(job.id);
  const token = getStoredToken();
  if (outputs.length === 1) {
    void triggerTempDownload(
      () => fetchJobFileLink(token, job.id, 0),
      outputs[0]?.filename || "media",
    );
  } else {
    void triggerTempDownload(() => fetchJobArchiveLink(token, job.id), "album.zip");
  }
}

function renderJobPanel() {
  const job = state.currentJob;
  if (!job) {
    els.jobPanel.hidden = true;
    els.jobContainer.replaceChildren();
    return;
  }

  els.jobPanel.hidden = false;
  const card = document.createElement("article");
  card.className = "job-card";

  const top = document.createElement("div");
  top.className = "job-top";

  const titleBlock = document.createElement("div");
  titleBlock.className = "job-title-block";
  const titleEl = document.createElement("div");
  titleEl.className = "job-title";
  titleEl.textContent = job.title || job.source_url;
  titleBlock.appendChild(titleEl);
  top.appendChild(titleBlock);

  const badges = document.createElement("div");
  badges.className = "job-badges";
  const status = job.status || "queued";
  const expiry = formatExpiryCountdown(job.expires_at_ms);
  badges.appendChild(createBadge(statusLabel(status), `status-${status}`));
  if (expiry.text) {
    badges.appendChild(createBadge(expiry.text, expiry.expired ? "err" : expiry.urgent ? "warn" : ""));
  }
  top.appendChild(badges);
  card.appendChild(top);

  const progressWrap = document.createElement("div");
  progressWrap.className = "progress-wrap";
  const totalBytes = Number(job.total_bytes) > 0 ? Number(job.total_bytes) : null;
  const downloadedBytes = Math.max(0, Number(job.downloaded_bytes) || 0);
  const clampedPct = Math.min(100, Math.max(0, Number(job.progress_percent) || 0));

  const track = document.createElement("div");
  track.className = "progress-track";
  const fill = document.createElement("div");
  fill.className = `progress-fill status-${status}`;
  fill.style.width = `${status === "completed" ? 100 : clampedPct}%`;
  track.appendChild(fill);
  progressWrap.appendChild(track);

  const meta = document.createElement("div");
  meta.className = "progress-meta";
  const stats = document.createElement("div");
  stats.className = "progress-stats";
  const sizeSpan = document.createElement("span");
  if (totalBytes !== null) {
    sizeSpan.textContent = `${formatBytes(downloadedBytes)} / ${formatBytes(totalBytes)} (${clampedPct.toFixed(1)}%)`;
  } else if (status === "completed") {
    sizeSpan.textContent = `${formatBytes(downloadedBytes)} (100%)`;
  } else {
    sizeSpan.textContent = `${formatBytes(downloadedBytes)} / ?`;
  }
  const speedSpan = document.createElement("span");
  speedSpan.textContent = `Tốc độ: ${formatSpeed(job.speed_bps)}`;
  stats.append(sizeSpan, speedSpan);
  meta.appendChild(stats);
  progressWrap.appendChild(meta);
  card.appendChild(progressWrap);

  if (job.error_message) {
    const errEl = document.createElement("div");
    errEl.className = "job-error";
    errEl.textContent = job.error_message;
    card.appendChild(errEl);
  }

  const outputs = Array.isArray(job.output_files) ? job.output_files : [];
  if (outputs.length > 0 && !expiry.expired) {
    const outBox = document.createElement("div");
    outBox.className = "job-outputs";

    if (outputs.length > 1) {
      const header = document.createElement("div");
      header.className = "job-outputs-header";
      const countSpan = document.createElement("span");
      countSpan.textContent = `${outputs.length} tệp`;
      const headerActions = document.createElement("div");
      headerActions.className = "job-output-actions";

      const zipBtn = document.createElement("button");
      zipBtn.type = "button";
      zipBtn.className = "btn btn-primary btn-sm";
      zipBtn.textContent = "Tải tất cả (.zip)";
      zipBtn.addEventListener("click", () => {
        void triggerTempDownload(() => fetchJobArchiveLink(getStoredToken(), job.id), "album.zip");
      });
      const copyZipBtn = document.createElement("button");
      copyZipBtn.type = "button";
      copyZipBtn.className = "btn btn-ghost btn-sm";
      copyZipBtn.textContent = "Copy link .zip";
      copyZipBtn.addEventListener("click", () => {
        void copyTempLink(() => fetchJobArchiveLink(getStoredToken(), job.id));
      });
      headerActions.append(zipBtn, copyZipBtn);
      header.append(countSpan, headerActions);
      outBox.appendChild(header);
    }

    outputs.forEach((file, idx) => {
      const row = document.createElement("div");
      row.className = "job-output-row";

      const info = document.createElement("div");
      info.className = "job-output-info";
      const nameEl = document.createElement("div");
      nameEl.className = "job-output-name";
      nameEl.textContent = file?.filename || `file_${idx}`;
      const pathEl = document.createElement("div");
      pathEl.className = "job-output-path";
      pathEl.textContent = `${formatBytes(file?.size_bytes || 0)} · ${file?.content_type || "application/octet-stream"}`;
      info.append(nameEl, pathEl);

      const rowActions = document.createElement("div");
      rowActions.className = "job-output-actions";

      const dlBtn = document.createElement("button");
      dlBtn.type = "button";
      dlBtn.className = "btn btn-primary btn-sm";
      dlBtn.textContent = "Tải về máy";
      dlBtn.addEventListener("click", () => {
        void triggerTempDownload(
          () => fetchJobFileLink(getStoredToken(), job.id, idx),
          file?.filename || "media",
        );
      });
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "btn btn-ghost btn-sm";
      copyBtn.textContent = "Copy link";
      copyBtn.addEventListener("click", () => {
        void copyTempLink(() => fetchJobFileLink(getStoredToken(), job.id, idx));
      });
      rowActions.append(dlBtn, copyBtn);

      row.append(info, rowActions);
      outBox.appendChild(row);
    });
    card.appendChild(outBox);
  } else if (status === "completed") {
    const expiredBox = document.createElement("div");
    expiredBox.className = "job-expired";
    expiredBox.textContent = "File và link tải đã hết hạn và được xóa tự động khỏi hệ thống.";
    card.appendChild(expiredBox);
  }

  const actions = document.createElement("div");
  actions.className = "job-actions";

  if (ACTIVE_STATUSES.has(status)) {
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "btn btn-warn btn-sm";
    cancelBtn.textContent = "Hủy";
    cancelBtn.addEventListener("click", async () => {
      cancelBtn.disabled = true;
      try {
        const updated = await cancelJob(getStoredToken(), job.id);
        applyJobUpdate(updated);
      } catch (err) {
        showToast(`Không thể hủy: ${err.message}`, "err");
      } finally {
        cancelBtn.disabled = false;
      }
    });
    actions.appendChild(cancelBtn);
  }

  if (RETRYABLE_STATUSES.has(status) && job.lane === "server") {
    const retryBtn = document.createElement("button");
    retryBtn.type = "button";
    retryBtn.className = "btn btn-secondary btn-sm";
    retryBtn.textContent = "Thử lại";
    retryBtn.addEventListener("click", async () => {
      retryBtn.disabled = true;
      try {
        const updated = await retryJob(getStoredToken(), job.id);
        applyJobUpdate(updated);
        startTrackingJob(updated.id);
      } catch (err) {
        showToast(`Không thể thử lại: ${err.message}`, "err");
      } finally {
        retryBtn.disabled = false;
      }
    });
    actions.appendChild(retryBtn);
  }

  if (actions.children.length > 0) {
    card.appendChild(actions);
  }

  els.jobContainer.replaceChildren(card);
}

function applyJobUpdate(updated) {
  if (!updated || !updated.id) {
    return;
  }
  state.currentJob = updated;
  renderJobPanel();
  if (updated.status === "completed") {
    maybeAutoSaveCompletedJob(updated);
  }
  if (!ACTIVE_STATUSES.has(updated.status) && state.pollTimer !== null) {
    window.clearInterval(state.pollTimer);
    state.pollTimer = null;
  }
}

function startTrackingJob(jobId) {
  stopTracking();
  const token = getStoredToken();
  if (!token) {
    return;
  }

  try {
    const socket = new WebSocket(buildWsUrl(token));
    state.ws = socket;
    socket.onmessage = (event) => {
      if (state.ws !== socket) return;
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch {
        return;
      }
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "snapshot" && Array.isArray(msg.jobs)) {
        const match = msg.jobs.find((j) => j && j.id === jobId);
        if (match) applyJobUpdate(match);
      } else if ((msg.type === "job_created" || msg.type === "job_updated") && msg.job?.id === jobId) {
        applyJobUpdate(msg.job);
      }
    };
    socket.onclose = () => {
      if (state.ws === socket) {
        state.ws = null;
      }
    };
  } catch {
    state.ws = null;
  }

  state.pollTimer = window.setInterval(async () => {
    if (!state.currentJob || state.currentJob.id !== jobId) {
      return;
    }
    if (!ACTIVE_STATUSES.has(state.currentJob.status)) {
      window.clearInterval(state.pollTimer);
      state.pollTimer = null;
      return;
    }
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      return;
    }
    try {
      const fresh = await getJob(getStoredToken(), jobId);
      applyJobUpdate(fresh);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        stopTracking();
        handleAuthFailure();
      }
    }
  }, FALLBACK_POLL_MS);

  state.expiryTimer = window.setInterval(() => {
    if (state.currentJob && state.currentJob.status === "completed") {
      renderJobPanel();
    }
  }, EXPIRY_REFRESH_MS);
}

async function onDownloadNow() {
  if (!state.payload || state.inFlight) {
    return;
  }
  showCaptureError("");

  const token = getStoredToken();
  if (!token) {
    handleAuthFailure("Chưa có API_TOKEN. Vui lòng nhập API_TOKEN để bắt đầu tải.");
    els.inputToken.focus();
    return;
  }

  let body;
  try {
    body = buildCreateJobBody(state.payload, {
      titleOverride: els.inputTitle.value,
      selectedIndices: Array.from(state.selectedIndices).sort((a, b) => a - b),
    });
  } catch (err) {
    showCaptureError(err?.message || "Dữ liệu không hợp lệ.");
    return;
  }

  state.inFlight = true;
  els.btnDownloadNow.disabled = true;
  els.btnDownloadNow.textContent = "Đang khởi tạo...";

  try {
    const job = await createJob(token, body);
    applyJobUpdate(job);
    startTrackingJob(job.id);
    showToast("Đã bắt đầu tải media trên VPS.", "ok");
    els.jobPanel.scrollIntoView({ behavior: "smooth", block: "nearest" });
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure();
    } else {
      showCaptureError(`Không thể tạo tác vụ: ${err.message}`);
    }
  } finally {
    state.inFlight = false;
    els.btnDownloadNow.textContent = "Tải ngay";
    updateSelectionUi();
  }
}

function loadFromHash() {
  stopTracking();
  state.currentJob = null;
  renderJobPanel();

  const decoded = decodeCaptureHash(window.location.hash);
  if (!decoded.ok) {
    state.payload = null;
    state.selectedIndices.clear();
    els.captureCard.hidden = true;
    els.captureInvalidText.textContent = decoded.error;
    els.captureInvalid.hidden = false;
    return;
  }

  state.payload = decoded.payload;
  state.selectedIndices = new Set(decoded.payload.items.map((_, idx) => idx));
  renderPayload();
}

function bindEvents() {
  els.btnSettings.addEventListener("click", () => {
    setTokenPanelOpen(els.tokenPanel.hidden);
  });

  els.btnToggleToken.addEventListener("click", () => {
    const isPassword = els.inputToken.type === "password";
    els.inputToken.type = isPassword ? "text" : "password";
    els.btnToggleToken.textContent = isPassword ? "Ẩn" : "Hiện";
  });

  els.btnSaveToken.addEventListener("click", () => {
    const saved = setStoredToken(els.inputToken.value);
    els.inputToken.value = saved;
    if (!saved) {
      handleAuthFailure("API_TOKEN không được để trống.");
      return;
    }
    setTokenPanelOpen(false);
    showToast("Đã lưu API Token.", "ok");
  });

  els.btnSelectAll.addEventListener("click", () => {
    if (!state.payload) return;
    state.selectedIndices = new Set(state.payload.items.map((_, idx) => idx));
    renderPayload();
  });

  els.btnClearSelection.addEventListener("click", () => {
    state.selectedIndices.clear();
    renderPayload();
  });

  els.btnDownloadNow.addEventListener("click", () => {
    void onDownloadNow();
  });

  window.addEventListener("hashchange", loadFromHash);
  window.addEventListener("beforeunload", stopTracking);
}

function init() {
  const token = getStoredToken();
  els.inputToken.value = token;
  bindEvents();
  loadFromHash();
  if (!token && state.payload) {
    setTokenPanelOpen(true, "Nhập API_TOKEN của VPS trước khi nhấn Tải ngay.");
  }
}

init();
