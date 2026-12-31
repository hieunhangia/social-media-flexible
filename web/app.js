import {
  ApiError,
  buildWsUrl,
  cancelJob,
  createJob,
  deleteJob,
  fetchJobArchiveLink,
  fetchJobFileLink,
  getStoredToken,
  inspectMedia,
  listJobs,
  retryJob,
  setStoredToken,
} from "/static/api.js";
import {
  detectPlatformClient,
  displayUrl,
  formatBytes,
  formatClientError,
  formatExpiryCountdown,
  formatJobError,
  formatRelativeTime,
  formatSpeed,
  friendlyFileType,
  isLoginRequiredErrorCode,
  isSafeHttpUrl,
  platformLabel,
  statusLabel,
} from "/static/format.js";

const ACTIVE_STATUSES = new Set(["queued", "extracting", "downloading", "remuxing"]);
const RETRYABLE_STATUSES = new Set(["failed", "canceled"]);
const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 10000;
const EXPIRY_REFRESH_MS = 30000;

const state = {
  jobsById: new Map(),
  activeFilter: "all",
  authError: false,
  ws: null,
  reconnectAttempt: 0,
  reconnectTimer: null,
  inFlightActions: new Set(),
  inspectResult: null,
  inspecting: false,
  submittingSelection: false,
  ephemeralCookie: null,
  cookieModal: null,
  cookieSubmitting: false,
  promptedJobIds: new Set(),
};

const els = {
  connectionStatus: document.getElementById("connection-status"),
  btnSettings: document.getElementById("btn-settings"),
  settingsPanel: document.getElementById("settings-panel"),
  settingsAlert: document.getElementById("settings-alert"),
  inputToken: document.getElementById("input-token"),
  btnToggleToken: document.getElementById("btn-toggle-token"),
  btnSaveToken: document.getElementById("btn-save-token"),
  downloadForm: document.getElementById("download-form"),
  inputUrl: document.getElementById("input-url"),
  detectedPlatform: document.getElementById("detected-platform"),
  btnSubmit: document.getElementById("btn-submit"),
  formError: document.getElementById("form-error"),
  inspectLoading: document.getElementById("inspect-loading"),
  inspectPanel: document.getElementById("inspect-panel"),
  inspectTitle: document.getElementById("inspect-title"),
  inspectSubtitle: document.getElementById("inspect-subtitle"),
  inspectPicker: document.getElementById("inspect-picker"),
  selectVideo: document.getElementById("select-video"),
  selectAudio: document.getElementById("select-audio"),
  btnDlVideo: document.getElementById("btn-dl-video"),
  btnDlAudio: document.getElementById("btn-dl-audio"),
  btnDlMerged: document.getElementById("btn-dl-merged"),
  inspectMergeHint: document.getElementById("inspect-merge-hint"),
  inspectAlbumRow: document.getElementById("inspect-album-row"),
  inspectAlbumText: document.getElementById("inspect-album-text"),
  btnDlAlbum: document.getElementById("btn-dl-album"),
  btnRefresh: document.getElementById("btn-refresh"),
  jobsList: document.getElementById("jobs-list"),
  jobsEmpty: document.getElementById("jobs-empty"),
  cookieModal: document.getElementById("cookie-modal"),
  cookieModalMessage: document.getElementById("cookie-modal-message"),
  cookieModalForm: document.getElementById("cookie-modal-form"),
  cookieModalInput: document.getElementById("cookie-modal-input"),
  cookieModalError: document.getElementById("cookie-modal-error"),
  btnCookieClose: document.getElementById("btn-cookie-close"),
  btnCookieCancel: document.getElementById("btn-cookie-cancel"),
  btnCookieToggle: document.getElementById("btn-cookie-toggle"),
  btnCookieSubmit: document.getElementById("btn-cookie-submit"),
  toastContainer: document.getElementById("toast-container"),
  filterTabs: Array.from(document.querySelectorAll(".tab[data-filter]")),
  countEls: {
    all: document.querySelector('[data-count="all"]'),
    active: document.querySelector('[data-count="active"]'),
    completed: document.querySelector('[data-count="completed"]'),
    failed: document.querySelector('[data-count="failed"]'),
  },
};

function showToast(message, variant = "info", durationMs = 4000) {
  const toast = document.createElement("div");
  toast.className = `toast ${variant}`;
  toast.textContent = message;
  els.toastContainer.appendChild(toast);
  window.setTimeout(() => {
    toast.remove();
  }, durationMs);
}

function setConnectionStatus(text, variant = "") {
  const textEl = els.connectionStatus.querySelector(".status-text");
  if (textEl) {
    textEl.textContent = text;
  }
  els.connectionStatus.className = variant ? `status-pill ${variant}` : "status-pill";
}

function setSettingsOpen(open) {
  els.settingsPanel.hidden = !open;
  els.btnSettings.setAttribute("aria-expanded", open ? "true" : "false");
}

function showSettingsAlert(message) {
  if (!message) {
    els.settingsAlert.textContent = "";
    els.settingsAlert.hidden = true;
    return;
  }
  els.settingsAlert.textContent = message;
  els.settingsAlert.hidden = false;
}

function showFormError(message) {
  if (!message) {
    els.formError.textContent = "";
    els.formError.hidden = true;
    return;
  }
  els.formError.textContent = message;
  els.formError.hidden = false;
}

function clearReconnectTimer() {
  if (state.reconnectTimer !== null) {
    window.clearTimeout(state.reconnectTimer);
    state.reconnectTimer = null;
  }
}

function closeSocket() {
  clearReconnectTimer();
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
      // Ignore close errors.
    }
  }
}

function handleAuthFailure(message) {
  state.authError = true;
  closeSocket();
  setConnectionStatus("Cần mã truy cập", "err");
  showSettingsAlert(message || "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại.");
  setSettingsOpen(true);
  renderJobs();
}

function clearAuthFailure() {
  state.authError = false;
  showSettingsAlert("");
}

function showCookieModalError(message) {
  if (!message) {
    els.cookieModalError.textContent = "";
    els.cookieModalError.hidden = true;
    return;
  }
  els.cookieModalError.textContent = message;
  els.cookieModalError.hidden = false;
}

function openCookieModal(config) {
  state.cookieModal = config;
  state.cookieSubmitting = false;
  els.cookieModalMessage.textContent =
    config?.message || "Nội dung này yêu cầu đăng nhập để tiếp tục tải.";
  els.cookieModalInput.value = "";
  els.cookieModalInput.type = "password";
  els.btnCookieToggle.textContent = "Hiện";
  els.btnCookieSubmit.disabled = false;
  els.btnCookieSubmit.textContent = "Tiếp tục";
  showCookieModalError("");
  els.cookieModal.hidden = false;
  window.setTimeout(() => {
    els.cookieModalInput.focus();
  }, 0);
}

function closeCookieModal() {
  state.cookieModal = null;
  state.cookieSubmitting = false;
  els.cookieModalInput.value = "";
  els.cookieModalInput.type = "password";
  els.btnCookieToggle.textContent = "Hiện";
  els.btnCookieSubmit.disabled = false;
  els.btnCookieSubmit.textContent = "Tiếp tục";
  showCookieModalError("");
  els.cookieModal.hidden = true;
}

function getEphemeralCookieForUrl(sourceUrl) {
  if (
    state.ephemeralCookie &&
    typeof sourceUrl === "string" &&
    state.ephemeralCookie.sourceUrl === sourceUrl
  ) {
    return state.ephemeralCookie.cookieCode;
  }
  return undefined;
}

function maybePromptCookieForJobFailure(prevJob, nextJob) {
  if (
    !nextJob?.id ||
    nextJob.status !== "failed" ||
    !isLoginRequiredErrorCode(nextJob.error_code) ||
    !prevJob ||
    !ACTIVE_STATUSES.has(prevJob.status) ||
    state.promptedJobIds.has(nextJob.id) ||
    state.cookieModal !== null
  ) {
    return;
  }
  state.promptedJobIds.add(nextJob.id);
  openCookieModal({
    mode: "retry_job",
    sourceUrl: nextJob.source_url,
    title: nextJob.title || undefined,
    message: formatJobError(nextJob),
  });
}

function scheduleReconnect() {
  if (state.authError || state.reconnectTimer !== null) {
    return;
  }
  const delay = Math.min(RECONNECT_BASE_MS * 2 ** state.reconnectAttempt, RECONNECT_MAX_MS);
  state.reconnectAttempt += 1;
  state.reconnectTimer = window.setTimeout(() => {
    state.reconnectTimer = null;
    connectWebSocket();
  }, delay);
}

function connectWebSocket() {
  if (state.authError) {
    return;
  }
  closeSocket();
  setConnectionStatus("Đang kết nối", "warn");

  let socket;
  try {
    socket = new WebSocket(buildWsUrl(getStoredToken()));
  } catch {
    setConnectionStatus("Mất kết nối", "err");
    scheduleReconnect();
    return;
  }

  state.ws = socket;

  socket.onopen = () => {
    if (state.ws !== socket) return;
    state.reconnectAttempt = 0;
    setConnectionStatus("Sẵn sàng", "ok");
  };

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
      state.jobsById.clear();
      for (const job of msg.jobs) {
        if (job && job.id) {
          state.jobsById.set(job.id, job);
        }
      }
      renderJobs();
    } else if ((msg.type === "job_created" || msg.type === "job_updated") && msg.job?.id) {
      const prevJob = state.jobsById.get(msg.job.id);
      state.jobsById.set(msg.job.id, msg.job);
      renderJobs();
      if (msg.type === "job_updated") {
        maybePromptCookieForJobFailure(prevJob, msg.job);
      }
    } else if (msg.type === "job_deleted" && msg.id) {
      state.jobsById.delete(msg.id);
      renderJobs();
    }
  };

  socket.onerror = () => {
    if (state.ws !== socket) return;
    if (!state.authError) {
      setConnectionStatus("Mất kết nối", "err");
    }
  };

  socket.onclose = () => {
    if (state.ws !== socket) return;
    state.ws = null;
    if (state.authError) {
      return;
    }
    setConnectionStatus("Mất kết nối", "err");
    scheduleReconnect();
  };
}

function updatePlatformPill() {
  const platform = detectPlatformClient(els.inputUrl.value);
  const label = platformLabel(platform);
  if (!label) {
    els.detectedPlatform.hidden = true;
    els.detectedPlatform.textContent = "";
    els.detectedPlatform.className = "badge platform-badge";
    return;
  }
  els.detectedPlatform.textContent = label;
  els.detectedPlatform.className = `badge platform-badge platform-${platform}`;
  els.detectedPlatform.hidden = false;
}

async function loadJobs() {
  try {
    const data = await listJobs(getStoredToken(), 100);
    clearAuthFailure();
    state.jobsById.clear();
    if (Array.isArray(data?.jobs)) {
      for (const job of data.jobs) {
        if (job && job.id) {
          state.jobsById.set(job.id, job);
        }
      }
    }
    renderJobs();
    return true;
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure(formatClientError(err));
      return false;
    }
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) {
      setConnectionStatus("Mất kết nối", "err");
    }
    showToast(
      formatClientError(err, "Không tải được danh sách. Vui lòng thử lại sau."),
      "err",
    );
    renderJobs();
    return false;
  }
}

function matchesFilter(job, filter) {
  if (filter === "active") return ACTIVE_STATUSES.has(job.status);
  if (filter === "completed") return job.status === "completed";
  if (filter === "failed") return job.status === "failed" || job.status === "canceled";
  return true;
}

function updateFilterCounts(allJobs) {
  let active = 0;
  let completed = 0;
  let failed = 0;
  for (const job of allJobs) {
    if (ACTIVE_STATUSES.has(job.status)) active += 1;
    else if (job.status === "completed") completed += 1;
    else if (job.status === "failed" || job.status === "canceled") failed += 1;
  }
  els.countEls.all.textContent = String(allJobs.length);
  els.countEls.active.textContent = String(active);
  els.countEls.completed.textContent = String(completed);
  els.countEls.failed.textContent = String(failed);
}

function createBadge(text, extraClass = "") {
  const span = document.createElement("span");
  span.className = extraClass ? `badge ${extraClass}` : "badge";
  span.textContent = text;
  return span;
}

function createActionButton(label, className, actionKey, onClick) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = `btn btn-sm ${className}`;
  btn.textContent = label;
  btn.disabled = state.inFlightActions.has(actionKey);
  btn.addEventListener("click", async () => {
    if (state.inFlightActions.has(actionKey)) return;
    state.inFlightActions.add(actionKey);
    btn.disabled = true;
    try {
      await onClick();
    } finally {
      state.inFlightActions.delete(actionKey);
      btn.disabled = false;
      renderJobs();
    }
  });
  return btn;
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
      void loadJobs();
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
      void loadJobs();
      return;
    }
    showToast(
      formatClientError(err, "Không thể sao chép liên kết. Vui lòng thử lại."),
      "err",
    );
  }
}

function buildJobCard(job) {
  const card = document.createElement("article");
  card.className = "job-card";
  card.dataset.jobId = job.id;

  const status = job.status || "queued";
  const platform = job.platform || "unknown";
  const pLabel = platformLabel(platform);
  const expiry = formatExpiryCountdown(job.expires_at_ms);

  // Header row: title + source link + status badges
  const top = document.createElement("div");
  top.className = "job-top";

  const titleBlock = document.createElement("div");
  titleBlock.className = "job-title-block";

  const hasTitle = typeof job.title === "string" && job.title.trim() !== "";
  const titleEl = document.createElement("div");
  titleEl.className = "job-title";
  titleEl.textContent = hasTitle ? job.title.trim() : displayUrl(job.source_url);
  titleBlock.appendChild(titleEl);

  if (hasTitle && isSafeHttpUrl(job.source_url)) {
    const metaLine = document.createElement("div");
    metaLine.className = "job-meta-line";
    const link = document.createElement("a");
    link.className = "job-url";
    link.href = job.source_url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.textContent = displayUrl(job.source_url);
    link.title = job.source_url;
    metaLine.appendChild(link);
    titleBlock.appendChild(metaLine);
  } else if (isSafeHttpUrl(job.source_url) && !hasTitle) {
    const metaLine = document.createElement("div");
    metaLine.className = "job-meta-line";
    const link = document.createElement("a");
    link.className = "job-url";
    link.href = job.source_url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.textContent = "Mở trang gốc ↗";
    metaLine.appendChild(link);
    titleBlock.appendChild(metaLine);
  }

  const badges = document.createElement("div");
  badges.className = "job-badges";
  if (pLabel) {
    badges.appendChild(createBadge(pLabel, `platform-${platform}`));
  }
  badges.appendChild(createBadge(statusLabel(status), `status-${status} has-dot`));

  top.appendChild(titleBlock);
  top.appendChild(badges);
  card.appendChild(top);

  // Progress bar only while active
  if (ACTIVE_STATUSES.has(status)) {
    const progressWrap = document.createElement("div");
    progressWrap.className = "progress-wrap";

    const totalBytes =
      typeof job.total_bytes === "number" && Number.isFinite(job.total_bytes) && job.total_bytes > 0
        ? job.total_bytes
        : null;
    const downloadedBytes =
      typeof job.downloaded_bytes === "number" && Number.isFinite(job.downloaded_bytes)
        ? Math.max(0, job.downloaded_bytes)
        : 0;
    const rawPct = Number(job.progress_percent);
    const clampedPct = Number.isFinite(rawPct) ? Math.min(100, Math.max(0, rawPct)) : 0;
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

  // Friendly error message
  if (status === "failed") {
    const errEl = document.createElement("div");
    errEl.className = "job-error";
    errEl.textContent = formatJobError(job);
    card.appendChild(errEl);
  }

  // Output files
  const outputs = Array.isArray(job.output_files) ? job.output_files : [];
  if (outputs.length > 0 && !expiry.expired) {
    const outBox = document.createElement("div");
    outBox.className = "job-outputs";

    if (outputs.length > 1) {
      const outHeader = document.createElement("div");
      outHeader.className = "job-outputs-header";

      const countSpan = document.createElement("span");
      countSpan.textContent = `${outputs.length} tệp đã sẵn sàng`;

      const headerActions = document.createElement("div");
      headerActions.className = "job-output-actions";

      headerActions.appendChild(
        createActionButton("Tải tất cả (.zip)", "btn-primary", `dl-zip:${job.id}`, async () => {
          await triggerTempDownload(() => fetchJobArchiveLink(getStoredToken(), job.id), "album.zip");
        }),
      );
      headerActions.appendChild(
        createActionButton("Sao chép liên kết", "btn-ghost", `copy-zip:${job.id}`, async () => {
          await copyTempLink(() => fetchJobArchiveLink(getStoredToken(), job.id));
        }),
      );

      outHeader.appendChild(countSpan);
      outHeader.appendChild(headerActions);
      outBox.appendChild(outHeader);
    }

    outputs.forEach((file, idx) => {
      const row = document.createElement("div");
      row.className = "job-output-row";

      const info = document.createElement("div");
      info.className = "job-output-info";

      const fileName = file?.filename || `tep_${idx + 1}`;
      const sizeText = formatBytes(file?.size_bytes || 0);
      const kindText = friendlyFileType(file?.content_type, fileName);

      const nameEl = document.createElement("div");
      nameEl.className = "job-output-name";
      nameEl.textContent = fileName;

      const metaEl = document.createElement("div");
      metaEl.className = "job-output-meta";
      metaEl.textContent = `${sizeText} · ${kindText}`;

      info.appendChild(nameEl);
      info.appendChild(metaEl);

      const rowActions = document.createElement("div");
      rowActions.className = "job-output-actions";

      rowActions.appendChild(
        createActionButton("Tải về", "btn-primary", `dl:${job.id}:${idx}`, async () => {
          await triggerTempDownload(
            () => fetchJobFileLink(getStoredToken(), job.id, idx),
            fileName,
          );
        }),
      );
      rowActions.appendChild(
        createActionButton("Sao chép liên kết", "btn-ghost", `copy:${job.id}:${idx}`, async () => {
          await copyTempLink(() => fetchJobFileLink(getStoredToken(), job.id, idx));
        }),
      );

      row.appendChild(info);
      row.appendChild(rowActions);
      outBox.appendChild(row);
    });

    card.appendChild(outBox);
  } else if (status === "completed") {
    const expiredBox = document.createElement("div");
    expiredBox.className = "job-expired";
    expiredBox.textContent = "Tệp này đã hết thời gian lưu và được tự động dọn dẹp.";
    card.appendChild(expiredBox);
  }

  // Footer: timestamp, expiry note & actions
  const footer = document.createElement("div");
  footer.className = "job-footer";

  const timeInfo = document.createElement("div");
  timeInfo.className = "job-time";
  const relTime = formatRelativeTime(job.created_at_ms);
  if (relTime) {
    const createdSpan = document.createElement("span");
    createdSpan.textContent = relTime;
    timeInfo.appendChild(createdSpan);
  }
  if (outputs.length > 0 && expiry.text) {
    if (relTime) {
      const dot = document.createElement("span");
      dot.textContent = "·";
      dot.setAttribute("aria-hidden", "true");
      timeInfo.appendChild(dot);
    }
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
    actions.appendChild(
      createActionButton("Hủy", "btn-ghost", `cancel:${job.id}`, async () => {
        try {
          const updated = await cancelJob(getStoredToken(), job.id);
          if (updated?.id) state.jobsById.set(updated.id, updated);
          showToast("Đã hủy.", "info");
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) {
            handleAuthFailure(formatClientError(err));
            return;
          }
          showToast(
            formatClientError(err, "Không thể hủy lúc này. Vui lòng thử lại."),
            "err",
          );
        }
      }),
    );
  }

  if (RETRYABLE_STATUSES.has(status) && job.lane === "server") {
    if (status === "failed" && isLoginRequiredErrorCode(job.error_code)) {
      actions.appendChild(
        createActionButton("Dán cookie", "btn-primary", `cookie-retry:${job.id}`, async () => {
          openCookieModal({
            mode: "retry_job",
            sourceUrl: job.source_url,
            title: job.title || undefined,
            message: formatJobError(job),
          });
        }),
      );
    }
    actions.appendChild(
      createActionButton("Thử lại", "btn-secondary", `retry:${job.id}`, async () => {
        try {
          const updated = await retryJob(getStoredToken(), job.id);
          if (updated?.id) state.jobsById.set(updated.id, updated);
          showToast("Đã thêm lại vào hàng chờ.", "ok");
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) {
            handleAuthFailure(formatClientError(err));
            return;
          }
          showToast(
            formatClientError(err, "Không thể thử lại lúc này. Vui lòng thử lại."),
            "err",
          );
        }
      }),
    );
  }

  const hasLiveFiles = outputs.length > 0 && !expiry.expired;
  actions.appendChild(
    createActionButton("Xóa", "btn-danger-ghost", `delete:${job.id}`, async () => {
      if (hasLiveFiles) {
        const confirmed = window.confirm(
          `Xóa mục này và ${outputs.length} tệp đi kèm?`,
        );
        if (!confirmed) return;
      }
      try {
        await deleteJob(getStoredToken(), job.id);
        state.jobsById.delete(job.id);
        showToast("Đã xóa.", "ok");
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          handleAuthFailure(formatClientError(err));
          return;
        }
        showToast(
          formatClientError(err, "Không thể xóa lúc này. Vui lòng thử lại."),
          "err",
        );
      }
    }),
  );

  footer.appendChild(timeInfo);
  footer.appendChild(actions);
  card.appendChild(footer);

  return card;
}

function renderJobs() {
  const allJobs = Array.from(state.jobsById.values()).sort(
    (a, b) => (Number(b.created_at_ms) || 0) - (Number(a.created_at_ms) || 0),
  );
  updateFilterCounts(allJobs);

  const visibleJobs = allJobs.filter((job) => matchesFilter(job, state.activeFilter));
  els.jobsList.replaceChildren();

  if (state.authError && allJobs.length === 0) {
    els.jobsEmpty.textContent = "Vui lòng nhập mã truy cập ở trên để xem và tải nội dung của bạn.";
    els.jobsEmpty.className = "empty-state auth-required";
    els.jobsEmpty.hidden = false;
    return;
  }

  if (visibleJobs.length === 0) {
    const filterMessages = {
      all: "Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu.",
      active: "Hiện không có mục nào đang xử lý.",
      completed: "Chưa có mục nào hoàn tất.",
      failed: "Không có mục nào gặp sự cố.",
    };
    els.jobsEmpty.textContent = filterMessages[state.activeFilter] || filterMessages.all;
    els.jobsEmpty.className = "empty-state";
    els.jobsEmpty.hidden = false;
    return;
  }

  els.jobsEmpty.hidden = true;
  const fragment = document.createDocumentFragment();
  for (const job of visibleJobs) {
    fragment.appendChild(buildJobCard(job));
  }
  els.jobsList.appendChild(fragment);
}

function formatDurationClock(seconds) {
  const num = Number(seconds);
  if (!Number.isFinite(num) || num <= 0) return "";
  const total = Math.floor(num);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

function renderInspectPanel() {
  els.inspectLoading.hidden = !state.inspecting;

  const result = state.inspectResult;
  if (!result || state.inspecting) {
    els.inspectPanel.hidden = true;
    return;
  }

  els.inspectPanel.hidden = false;
  const pLabel = platformLabel(result.platform || "unknown");
  els.inspectTitle.textContent =
    (typeof result.title === "string" && result.title.trim()) || displayUrl(result.source_url);

  const videoOptions = Array.isArray(result.video_options) ? result.video_options : [];
  const audioOptions = Array.isArray(result.audio_options) ? result.audio_options : [];
  const parts = [];
  if (pLabel) parts.push(pLabel);
  const clock = formatDurationClock(result.duration_seconds);
  if (clock) parts.push(clock);
  if (videoOptions.length > 0) parts.push(`${videoOptions.length} chất lượng hình ảnh`);
  if (audioOptions.length > 0) parts.push(`${audioOptions.length} chất lượng âm thanh`);
  if (result.media_kind === "album" && result.item_count > 1) {
    parts.push(`${result.item_count} tệp`);
  }
  els.inspectSubtitle.textContent = parts.join(" · ");

  const hasAnyStream = videoOptions.length > 0 || audioOptions.length > 0;
  els.inspectPicker.hidden = !hasAnyStream;

  if (hasAnyStream) {
    els.selectVideo.replaceChildren();
    if (videoOptions.length > 0) {
      for (const opt of videoOptions) {
        const el = document.createElement("option");
        el.value = opt.id;
        el.textContent = opt.label || opt.id;
        els.selectVideo.appendChild(el);
      }
      if (result.default_video_id) {
        els.selectVideo.value = result.default_video_id;
      }
      els.selectVideo.disabled = state.submittingSelection;
      els.btnDlVideo.disabled = state.submittingSelection;
    } else {
      const el = document.createElement("option");
      el.value = "";
      el.textContent = "Không có tùy chọn hình ảnh";
      els.selectVideo.appendChild(el);
      els.selectVideo.disabled = true;
      els.btnDlVideo.disabled = true;
    }

    els.selectAudio.replaceChildren();
    if (audioOptions.length > 0) {
      for (const opt of audioOptions) {
        const el = document.createElement("option");
        el.value = opt.id;
        el.textContent = opt.label || opt.id;
        els.selectAudio.appendChild(el);
      }
      if (result.default_audio_id) {
        els.selectAudio.value = result.default_audio_id;
      }
      els.selectAudio.disabled = state.submittingSelection;
      els.btnDlAudio.disabled = state.submittingSelection;
    } else {
      const el = document.createElement("option");
      el.value = "";
      el.textContent = "Không có âm thanh riêng";
      els.selectAudio.appendChild(el);
      els.selectAudio.disabled = true;
      els.btnDlAudio.disabled = true;
    }

    if (videoOptions.length > 0 && audioOptions.length > 0) {
      els.btnDlMerged.disabled = state.submittingSelection;
      els.inspectMergeHint.textContent = "Hình + tiếng";
    } else if (videoOptions.length > 0) {
      els.btnDlMerged.disabled = state.submittingSelection;
      els.inspectMergeHint.textContent = "Bản đã chọn";
    } else {
      els.btnDlMerged.disabled = true;
      els.inspectMergeHint.textContent = "Cần chọn hình";
    }
  }

  const showAlbum = result.media_kind === "album" || (!hasAnyStream && result.media_kind === "image");
  els.inspectAlbumRow.hidden = !showAlbum;
  if (showAlbum) {
    const count = Number(result.item_count) || 1;
    els.inspectAlbumText.textContent =
      count > 1
        ? `Phát hiện album gồm ${count} tệp hình ảnh/media.`
        : "Phát hiện nội dung hình ảnh.";
    els.btnDlAlbum.disabled = state.submittingSelection;
  }
}

function setInspectBusy(busy) {
  state.submittingSelection = busy;
  els.selectVideo.disabled = busy || !state.inspectResult?.video_options?.length;
  els.selectAudio.disabled = busy || !state.inspectResult?.audio_options?.length;
  els.btnDlVideo.disabled = busy || !state.inspectResult?.video_options?.length;
  els.btnDlAudio.disabled = busy || !state.inspectResult?.audio_options?.length;
  els.btnDlMerged.disabled = busy || !state.inspectResult?.video_options?.length;
  els.btnDlAlbum.disabled = busy;
}

async function submitSelectedDownload(mode) {
  const result = state.inspectResult;
  if (!result || state.submittingSelection) return;
  showFormError("");

  if (!getStoredToken()) {
    handleAuthFailure("Vui lòng nhập mã truy cập trước khi tải xuống.");
    els.inputToken.focus();
    return;
  }

  const title = result.title || undefined;
  const videoId = els.selectVideo.value || undefined;
  const audioId = els.selectAudio.value || undefined;

  const payload = {
    source_url: result.source_url,
    title,
    download_mode: mode,
  };
  const sessionCookie = getEphemeralCookieForUrl(result.source_url);
  if (sessionCookie) {
    payload.cookie_code = sessionCookie;
  }
  if (mode === "video_only") {
    if (!videoId) return;
    payload.video_format_id = videoId;
  } else if (mode === "audio_only") {
    if (!audioId) return;
    payload.audio_format_id = audioId;
  } else if (mode === "merged") {
    if (!videoId) return;
    payload.video_format_id = videoId;
    if (audioId) payload.audio_format_id = audioId;
  }

  setInspectBusy(true);
  try {
    const job = await createJob(getStoredToken(), payload);
    if (job?.id) {
      state.jobsById.set(job.id, job);
      renderJobs();
    }
    const toastMsg =
      mode === "video_only"
        ? "Đã thêm bản chỉ video vào danh sách tải."
        : mode === "audio_only"
          ? "Đã thêm bản chỉ âm thanh vào danh sách tải."
          : mode === "auto"
            ? "Đã thêm album vào danh sách tải."
            : "Đã thêm bản ghép đã chọn vào danh sách tải.";
    showToast(toastMsg, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure(formatClientError(err));
      return;
    }
    if (err instanceof ApiError && isLoginRequiredErrorCode(err.detailCode)) {
      openCookieModal({
        mode: "submit_job",
        sourceUrl: result.source_url,
        title,
        downloadPayload: { ...payload },
        message: formatClientError(err),
      });
      return;
    }
    showFormError(
      formatClientError(err, "Không thể gửi yêu cầu tải lúc này. Vui lòng thử lại."),
    );
  } finally {
    setInspectBusy(false);
  }
}

async function handleCookieModalSubmit(event) {
  event.preventDefault();
  if (!state.cookieModal || state.cookieSubmitting) return;
  showCookieModalError("");

  const cookieCode = els.cookieModalInput.value.trim();
  if (!cookieCode) {
    showCookieModalError("Vui lòng dán chuỗi cookie smfc1:... sao chép từ extension.");
    els.cookieModalInput.focus();
    return;
  }
  if (!cookieCode.startsWith("smfc1:")) {
    showCookieModalError(
      "Chuỗi cookie không đúng định dạng. Hãy nhấn \"Copy cookie tải video\" trên extension.",
    );
    els.cookieModalInput.focus();
    return;
  }

  const ctx = state.cookieModal;
  state.cookieSubmitting = true;
  els.btnCookieSubmit.disabled = true;
  els.btnCookieSubmit.textContent = "Đang xử lý...";

  try {
    if (ctx.mode === "inspect") {
      const result = await inspectMedia(getStoredToken(), {
        source_url: ctx.sourceUrl,
        cookie_code: cookieCode,
      });
      state.ephemeralCookie = { sourceUrl: result.source_url, cookieCode };
      state.inspectResult = result;
      showFormError("");
      closeCookieModal();
      renderInspectPanel();
      showToast("Đã nhận cookie tạm cho phiên này.", "ok");
    } else {
      const payload = ctx.downloadPayload
        ? { ...ctx.downloadPayload, cookie_code: cookieCode }
        : {
            source_url: ctx.sourceUrl,
            title: ctx.title,
            cookie_code: cookieCode,
          };
      const job = await createJob(getStoredToken(), payload);
      if (job?.id) {
        state.jobsById.set(job.id, job);
        renderJobs();
      }
      closeCookieModal();
      showToast("Đã gửi tác vụ với cookie tạm cho phiên này.", "ok");
    }
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      closeCookieModal();
      handleAuthFailure(formatClientError(err));
      return;
    }
    showCookieModalError(
      formatClientError(err, "Không thể sử dụng chuỗi cookie này. Vui lòng thử lại."),
    );
  } finally {
    state.cookieSubmitting = false;
    els.btnCookieSubmit.disabled = false;
    els.btnCookieSubmit.textContent = "Tiếp tục";
  }
}

function bindEvents() {
  els.btnSettings.addEventListener("click", () => {
    setSettingsOpen(els.settingsPanel.hidden);
  });

  els.btnToggleToken.addEventListener("click", () => {
    const isPassword = els.inputToken.type === "password";
    els.inputToken.type = isPassword ? "text" : "password";
    els.btnToggleToken.textContent = isPassword ? "Ẩn" : "Hiện";
  });

  els.btnSaveToken.addEventListener("click", async () => {
    const saved = setStoredToken(els.inputToken.value);
    els.inputToken.value = saved;
    if (!saved) {
      handleAuthFailure("Vui lòng nhập mã truy cập để bắt đầu.");
      return;
    }
    clearAuthFailure();
    state.reconnectAttempt = 0;
    const ok = await loadJobs();
    if (!ok && state.authError) return;
    if (!state.authError) {
      setSettingsOpen(false);
      connectWebSocket();
      showToast("Đã lưu mã truy cập.", "ok");
    }
  });

  els.inputUrl.addEventListener("input", () => {
    updatePlatformPill();
    if (!els.formError.hidden) showFormError("");
    const current = els.inputUrl.value.trim();
    if (state.ephemeralCookie && state.ephemeralCookie.sourceUrl !== current) {
      state.ephemeralCookie = null;
    }
  });

  els.btnCookieClose.addEventListener("click", () => closeCookieModal());
  els.btnCookieCancel.addEventListener("click", () => closeCookieModal());
  els.btnCookieToggle.addEventListener("click", () => {
    const isPassword = els.cookieModalInput.type === "password";
    els.cookieModalInput.type = isPassword ? "text" : "password";
    els.btnCookieToggle.textContent = isPassword ? "Ẩn" : "Hiện";
  });
  els.cookieModalForm.addEventListener("submit", (event) => {
    void handleCookieModalSubmit(event);
  });
  els.cookieModal.addEventListener("click", (event) => {
    if (event.target === els.cookieModal) {
      closeCookieModal();
    }
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !els.cookieModal.hidden) {
      closeCookieModal();
    }
  });

  els.btnDlVideo.addEventListener("click", () => {
    void submitSelectedDownload("video_only");
  });

  els.btnDlAudio.addEventListener("click", () => {
    void submitSelectedDownload("audio_only");
  });

  els.btnDlMerged.addEventListener("click", () => {
    void submitSelectedDownload("merged");
  });

  els.btnDlAlbum.addEventListener("click", () => {
    void submitSelectedDownload("auto");
  });

  els.downloadForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    showFormError("");

    const sourceUrl = els.inputUrl.value.trim();
    if (!isSafeHttpUrl(sourceUrl)) {
      showFormError("Vui lòng dán một đường dẫn hợp lệ (bắt đầu bằng http:// hoặc https://).");
      els.inputUrl.focus();
      return;
    }

    if (!getStoredToken()) {
      handleAuthFailure("Vui lòng nhập mã truy cập trước khi kiểm tra link.");
      els.inputToken.focus();
      return;
    }

    state.inspecting = true;
    state.inspectResult = null;
    if (state.ephemeralCookie && state.ephemeralCookie.sourceUrl !== sourceUrl) {
      state.ephemeralCookie = null;
    }
    renderInspectPanel();

    els.btnSubmit.disabled = true;
    const originalLabel = els.btnSubmit.textContent;
    els.btnSubmit.textContent = "Đang kiểm tra...";
    try {
      const result = await inspectMedia(getStoredToken(), {
        source_url: sourceUrl,
        cookie_code: getEphemeralCookieForUrl(sourceUrl),
      });
      state.inspectResult = result;
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure(formatClientError(err));
        return;
      }
      const message = formatClientError(
        err,
        "Không thể kiểm tra các tùy chọn chất lượng cho đường dẫn này.",
      );
      showFormError(message);
      if (err instanceof ApiError && isLoginRequiredErrorCode(err.detailCode)) {
        openCookieModal({
          mode: "inspect",
          sourceUrl,
          message,
        });
      }
    } finally {
      state.inspecting = false;
      els.btnSubmit.disabled = false;
      els.btnSubmit.textContent = originalLabel;
      renderInspectPanel();
    }
  });

  els.filterTabs.forEach((tab) => {
    tab.addEventListener("click", () => {
      const filter = tab.dataset.filter;
      if (!filter) return;
      state.activeFilter = filter;
      for (const item of els.filterTabs) {
        const isActive = item === tab;
        item.classList.toggle("active", isActive);
        item.setAttribute("aria-selected", isActive ? "true" : "false");
      }
      renderJobs();
    });
  });

  els.btnRefresh.addEventListener("click", async () => {
    els.btnRefresh.disabled = true;
    try {
      await loadJobs();
      if (!state.authError && (!state.ws || state.ws.readyState !== WebSocket.OPEN)) {
        connectWebSocket();
      }
    } finally {
      els.btnRefresh.disabled = false;
    }
  });
}

async function init() {
  const token = getStoredToken();
  els.inputToken.value = token;
  updatePlatformPill();
  bindEvents();

  if (!token) {
    handleAuthFailure("Vui lòng nhập mã truy cập để bắt đầu sử dụng.");
    return;
  }

  await loadJobs();
  if (state.authError) {
    return;
  }
  connectWebSocket();
  window.setInterval(() => {
    if (!state.authError && state.jobsById.size > 0) {
      renderJobs();
    }
  }, EXPIRY_REFRESH_MS);
}

init();
