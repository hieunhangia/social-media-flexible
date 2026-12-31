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
  inferMediaFormat,
  summarizeCaptureMedia,
} from "/static/capture-payload.js";
import {
  displayUrl,
  formatBytes,
  formatClientError,
  formatExpiryCountdown,
  formatJobError,
  formatSpeed,
  friendlyFileType,
  platformLabel,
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

function showToast(message, variant = "info", durationMs = 4000) {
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

function createMediaIcon(kind) {
  const svgNS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(svgNS, "svg");
  svg.setAttribute("width", "22");
  svg.setAttribute("height", "22");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.7");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");

  if (kind === "image") {
    const rect = document.createElementNS(svgNS, "rect");
    rect.setAttribute("x", "3");
    rect.setAttribute("y", "3");
    rect.setAttribute("width", "18");
    rect.setAttribute("height", "18");
    rect.setAttribute("rx", "2");
    const circle = document.createElementNS(svgNS, "circle");
    circle.setAttribute("cx", "9");
    circle.setAttribute("cy", "9");
    circle.setAttribute("r", "2");
    const path = document.createElementNS(svgNS, "path");
    path.setAttribute("d", "m21 15-3.09-3.09a2 2 0 0 0-2.82 0L6 21");
    svg.append(rect, circle, path);
  } else if (kind === "audio") {
    const path = document.createElementNS(svgNS, "path");
    path.setAttribute("d", "M9 18V5l12-2v13");
    const c1 = document.createElementNS(svgNS, "circle");
    c1.setAttribute("cx", "6");
    c1.setAttribute("cy", "18");
    c1.setAttribute("r", "3");
    const c2 = document.createElementNS(svgNS, "circle");
    c2.setAttribute("cx", "18");
    c2.setAttribute("cy", "16");
    c2.setAttribute("r", "3");
    svg.append(path, c1, c2);
  } else {
    const rect = document.createElementNS(svgNS, "rect");
    rect.setAttribute("x", "2");
    rect.setAttribute("y", "4");
    rect.setAttribute("width", "20");
    rect.setAttribute("height", "16");
    rect.setAttribute("rx", "3");
    const poly = document.createElementNS(svgNS, "polygon");
    poly.setAttribute("points", "10,9 15,12 10,15");
    poly.setAttribute("fill", "currentColor");
    poly.setAttribute("stroke", "none");
    svg.append(rect, poly);
  }

  return svg;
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
    message || "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại.",
  );
}

async function triggerTempDownload(fetchLinkFn, fallbackFilename) {
  try {
    const link = await fetchLinkFn();
    if (!link || !link.url) {
      showToast("Không lấy được tệp tải về. Vui lòng thử lại.", "err");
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
    showToast(`Đang tải về máy (liên kết có hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure(formatClientError(err));
      return;
    }
    if (err instanceof ApiError && err.status === 410) {
      showToast(
        formatClientError(err, "Tệp này đã hết thời gian lưu và được dọn dẹp."),
        "warn",
      );
      return;
    }
    showToast(
      formatClientError(err, "Không thể tải tệp lúc này. Vui lòng thử lại."),
      "err",
    );
  }
}

async function copyTempLink(fetchLinkFn) {
  try {
    const link = await fetchLinkFn();
    if (!link || !link.url) {
      showToast("Không lấy được liên kết chia sẻ.", "err");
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
    showToast(`Đã sao chép liên kết (có hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure(formatClientError(err));
      return;
    }
    if (err instanceof ApiError && err.status === 410) {
      showToast(
        formatClientError(err, "Tệp này đã hết thời gian lưu và được dọn dẹp."),
        "warn",
      );
      return;
    }
    showToast(
      formatClientError(err, "Không thể sao chép liên kết. Vui lòng thử lại."),
      "err",
    );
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
  const pLabel = platformLabel(payload.platform);
  if (pLabel) {
    els.captureBadges.appendChild(createBadge(pLabel, `platform-${payload.platform}`));
  }
  els.captureBadges.appendChild(createBadge(summary.kindLabel));
  if (summary.totalKnownBytes > 0) {
    els.captureBadges.appendChild(createBadge(formatBytes(summary.totalKnownBytes), "ok"));
  }

  els.inputTitle.value = payload.title || "";
  els.sourceUrlLink.href = payload.source_url;
  els.sourceUrlLink.textContent = displayUrl(payload.source_url);
  els.sourceUrlLink.title = payload.source_url;

  if (summary.lane === "server") {
    els.modeSummary.textContent = "Hệ thống sẽ tự động lấy chất lượng tốt nhất từ đường dẫn này.";
    els.mediaItemsSection.hidden = true;
    els.mediaItemsList.replaceChildren();
    updateSelectionUi();
    return;
  }

  if (summary.hasManifest || summary.hasDashAudio) {
    els.modeSummary.textContent = "Hình ảnh và âm thanh sẽ được hoàn thiện tự động trước khi tải về.";
  } else {
    els.modeSummary.textContent = "Chọn các mục bên dưới rồi nhấn Tải ngay.";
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
      img.alt = "Ảnh xem trước";
      img.loading = "lazy";
      img.referrerPolicy = "no-referrer";
      img.addEventListener("error", () => {
        const fallback = document.createElement("div");
        fallback.className = "capture-thumb-fallback";
        fallback.appendChild(createMediaIcon("image"));
        preview.replaceChildren(fallback);
      });
      preview.appendChild(img);
    } else {
      const fallback = document.createElement("div");
      fallback.className = "capture-thumb-fallback";
      fallback.appendChild(createMediaIcon(item.media_kind));
      preview.appendChild(fallback);
    }
    row.appendChild(preview);

    const info = document.createElement("div");
    info.className = "capture-item-info";

    const titleLine = document.createElement("div");
    titleLine.className = "capture-item-title";
    titleLine.textContent = item.filename_hint || item.label || "Tệp nội dung";
    info.appendChild(titleLine);

    const tags = document.createElement("div");
    tags.className = "job-badges";
    tags.appendChild(createBadge(inferMediaFormat(item)));
    if (item.width > 0 && item.height > 0) {
      tags.appendChild(createBadge(`${item.width} × ${item.height}`));
    }
    if (item.size_bytes > 0) {
      tags.appendChild(createBadge(formatBytes(item.size_bytes), "ok"));
    }
    info.appendChild(tags);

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

  const status = job.status || "queued";
  const expiry = formatExpiryCountdown(job.expires_at_ms);

  const top = document.createElement("div");
  top.className = "job-top";

  const titleBlock = document.createElement("div");
  titleBlock.className = "job-title-block";
  const titleEl = document.createElement("div");
  titleEl.className = "job-title";
  titleEl.textContent = job.title || displayUrl(job.source_url);
  titleBlock.appendChild(titleEl);
  top.appendChild(titleBlock);

  const badges = document.createElement("div");
  badges.className = "job-badges";
  badges.appendChild(createBadge(statusLabel(status), `status-${status} has-dot`));
  top.appendChild(badges);
  card.appendChild(top);

  if (ACTIVE_STATUSES.has(status)) {
    const progressWrap = document.createElement("div");
    progressWrap.className = "progress-wrap";
    const totalBytes = Number(job.total_bytes) > 0 ? Number(job.total_bytes) : null;
    const downloadedBytes = Math.max(0, Number(job.downloaded_bytes) || 0);
    const clampedPct = Math.min(100, Math.max(0, Number(job.progress_percent) || 0));
    const isIndeterminate =
      status === "queued" || status === "extracting" || status === "remuxing" || totalBytes === null;

    const track = document.createElement("div");
    track.className = "progress-track";
    const fill = document.createElement("div");
    fill.className = isIndeterminate ? "progress-fill indeterminate" : "progress-fill";
    if (!isIndeterminate) {
      fill.style.width = `${clampedPct}%`;
    }
    track.appendChild(fill);
    progressWrap.appendChild(track);

    const meta = document.createElement("div");
    meta.className = "progress-meta";
    const stats = document.createElement("div");
    stats.className = "progress-stats";

    const detailSpan = document.createElement("span");
    if (status === "queued") {
      detailSpan.textContent = "Đang trong hàng chờ...";
    } else if (status === "extracting") {
      detailSpan.textContent = "Đang tìm nội dung tải về...";
    } else if (status === "remuxing") {
      detailSpan.textContent = "Đang hoàn thiện tệp...";
    } else if (totalBytes !== null) {
      detailSpan.textContent = `${formatBytes(downloadedBytes)} / ${formatBytes(totalBytes)} (${Math.round(clampedPct)}%)`;
    } else if (downloadedBytes > 0) {
      detailSpan.textContent = `Đã tải ${formatBytes(downloadedBytes)}`;
    } else {
      detailSpan.textContent = "Đang bắt đầu tải...";
    }
    stats.appendChild(detailSpan);

    const speedText = formatSpeed(job.speed_bps);
    if (speedText && status === "downloading") {
      const speedSpan = document.createElement("span");
      speedSpan.textContent = speedText;
      stats.appendChild(speedSpan);
    }
    meta.appendChild(stats);
    progressWrap.appendChild(meta);
    card.appendChild(progressWrap);
  }

  if (status === "failed") {
    const errEl = document.createElement("div");
    errEl.className = "job-error";
    errEl.textContent = formatJobError(job);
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
      countSpan.textContent = `${outputs.length} tệp đã sẵn sàng`;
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
      copyZipBtn.textContent = "Sao chép liên kết";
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
      const fileName = file?.filename || `tep_${idx + 1}`;
      const nameEl = document.createElement("div");
      nameEl.className = "job-output-name";
      nameEl.textContent = fileName;
      const metaEl = document.createElement("div");
      metaEl.className = "job-output-meta";
      metaEl.textContent = `${formatBytes(file?.size_bytes || 0)} · ${friendlyFileType(file?.content_type, fileName)}`;
      info.append(nameEl, metaEl);

      const rowActions = document.createElement("div");
      rowActions.className = "job-output-actions";

      const dlBtn = document.createElement("button");
      dlBtn.type = "button";
      dlBtn.className = "btn btn-primary btn-sm";
      dlBtn.textContent = "Tải về";
      dlBtn.addEventListener("click", () => {
        void triggerTempDownload(
          () => fetchJobFileLink(getStoredToken(), job.id, idx),
          fileName,
        );
      });
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "btn btn-ghost btn-sm";
      copyBtn.textContent = "Sao chép liên kết";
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
    expiredBox.textContent = "Tệp này đã hết thời gian lưu và được tự động dọn dẹp.";
    card.appendChild(expiredBox);
  }

  const footer = document.createElement("div");
  footer.className = "job-footer";

  const timeInfo = document.createElement("div");
  timeInfo.className = "job-time";
  if (outputs.length > 0 && expiry.text) {
    const expSpan = document.createElement("span");
    expSpan.className = expiry.expired
      ? "expiry-text expired"
      : expiry.urgent
        ? "expiry-text urgent"
        : "expiry-text";
    expSpan.textContent = expiry.text;
    timeInfo.appendChild(expSpan);
  }

  const actions = document.createElement("div");
  actions.className = "job-actions";

  if (ACTIVE_STATUSES.has(status)) {
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "btn btn-ghost btn-sm";
    cancelBtn.textContent = "Hủy";
    cancelBtn.addEventListener("click", async () => {
      cancelBtn.disabled = true;
      try {
        const updated = await cancelJob(getStoredToken(), job.id);
        applyJobUpdate(updated);
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          handleAuthFailure(formatClientError(err));
          return;
        }
        showToast(
          formatClientError(err, "Không thể hủy lúc này. Vui lòng thử lại."),
          "err",
        );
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
        if (err instanceof ApiError && err.status === 401) {
          handleAuthFailure(formatClientError(err));
          return;
        }
        showToast(
          formatClientError(err, "Không thể thử lại lúc này. Vui lòng thử lại."),
          "err",
        );
      } finally {
        retryBtn.disabled = false;
      }
    });
    actions.appendChild(retryBtn);
  }

  if (timeInfo.children.length > 0 || actions.children.length > 0) {
    footer.append(timeInfo, actions);
    card.appendChild(footer);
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
        handleAuthFailure(formatClientError(err));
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
    handleAuthFailure("Vui lòng nhập mã truy cập trước khi tải.");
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
    showCaptureError(err?.message || "Thông tin chưa hợp lệ.");
    return;
  }

  state.inFlight = true;
  els.btnDownloadNow.disabled = true;
  els.btnDownloadNow.textContent = "Đang bắt đầu...";

  try {
    const job = await createJob(token, body);
    applyJobUpdate(job);
    startTrackingJob(job.id);
    showToast("Đã bắt đầu tải xuống.", "ok");
    els.jobPanel.scrollIntoView({ behavior: "smooth", block: "nearest" });
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure(formatClientError(err));
    } else {
      showCaptureError(
        formatClientError(err, "Không thể bắt đầu tải lúc này. Vui lòng thử lại."),
      );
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
      handleAuthFailure("Vui lòng nhập mã truy cập.");
      return;
    }
    setTokenPanelOpen(false);
    showToast("Đã lưu mã truy cập.", "ok");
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
    setTokenPanelOpen(true, "Nhập mã truy cập trước khi nhấn Tải ngay.");
  }
}

init();
