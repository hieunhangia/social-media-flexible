import {
  ApiError,
  buildWsUrl,
  cancelJob,
  createJob,
  deleteJob,
  fetchJobArchiveLink,
  fetchJobFileLink,
  fetchSystemStatus,
  getStoredToken,
  listJobs,
  retryJob,
  setStoredToken,
  updateYtdlp,
} from "/static/api.js";
import {
  detectPlatformClient,
  formatBytes,
  formatDurationSeconds,
  formatExpiryCountdown,
  formatRelativeTime,
  formatSpeed,
  isSafeHttpUrl,
  statusLabel,
} from "/static/format.js";

const ACTIVE_STATUSES = new Set(["queued", "extracting", "downloading", "remuxing", "uploading"]);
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
};

const els = {
  wsStatus: document.getElementById("ws-status"),
  ytdlpStatus: document.getElementById("ytdlp-status"),
  gallerydlStatus: document.getElementById("gallerydl-status"),
  ffmpegStatus: document.getElementById("ffmpeg-status"),
  denoStatus: document.getElementById("deno-status"),
  storageStatus: document.getElementById("storage-status"),
  btnUpdateYtdlp: document.getElementById("btn-update-ytdlp"),
  btnSettings: document.getElementById("btn-settings"),
  settingsPanel: document.getElementById("settings-panel"),
  settingsAlert: document.getElementById("settings-alert"),
  inputToken: document.getElementById("input-token"),
  btnToggleToken: document.getElementById("btn-toggle-token"),
  btnSaveToken: document.getElementById("btn-save-token"),
  objectStorageValue: document.getElementById("object-storage-value"),
  serverVersion: document.getElementById("server-version"),
  storageUsageValue: document.getElementById("storage-usage-value"),
  downloadForm: document.getElementById("download-form"),
  inputUrl: document.getElementById("input-url"),
  inputTitle: document.getElementById("input-title"),
  detectedPlatform: document.getElementById("detected-platform"),
  btnSubmit: document.getElementById("btn-submit"),
  formError: document.getElementById("form-error"),
  btnRefresh: document.getElementById("btn-refresh"),
  jobsList: document.getElementById("jobs-list"),
  jobsEmpty: document.getElementById("jobs-empty"),
  toastContainer: document.getElementById("toast-container"),
  filterTabs: Array.from(document.querySelectorAll(".tab[data-filter]")),
  countEls: {
    all: document.querySelector('[data-count="all"]'),
    active: document.querySelector('[data-count="active"]'),
    completed: document.querySelector('[data-count="completed"]'),
    failed: document.querySelector('[data-count="failed"]'),
  },
};

function showToast(message, variant = "info", durationMs = 4500) {
  const toast = document.createElement("div");
  toast.className = `toast ${variant}`;
  toast.textContent = message;
  els.toastContainer.appendChild(toast);
  window.setTimeout(() => {
    toast.remove();
  }, durationMs);
}

function setWsBadge(text, variant = "") {
  els.wsStatus.textContent = text;
  els.wsStatus.className = variant ? `badge ${variant}` : "badge";
}

function setBinaryBadge(el, label, status) {
  if (!status) {
    el.textContent = `${label}: —`;
    el.className = "badge";
    return;
  }
  if (status.available) {
    const versionText = status.version ? ` ${status.version}` : " OK";
    el.textContent = `${label}:${versionText}`;
    el.className = "badge ok";
  } else {
    el.textContent = `${label}: thiếu`;
    el.className = "badge err";
  }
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
  setWsBadge("Lỗi xác thực", "err");
  showSettingsAlert(
    message || "API Token không hợp lệ (401). Vui lòng nhập đúng token và nhấn Lưu & Kết nối lại.",
  );
  setSettingsOpen(true);
  renderJobs();
}

function clearAuthFailure() {
  state.authError = false;
  showSettingsAlert("");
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
  setWsBadge("Đang kết nối...", "warn");

  let socket;
  try {
    socket = new WebSocket(buildWsUrl(getStoredToken()));
  } catch {
    setWsBadge("Server Offline", "err");
    scheduleReconnect();
    return;
  }

  state.ws = socket;

  socket.onopen = () => {
    if (state.ws !== socket) return;
    state.reconnectAttempt = 0;
    setWsBadge("Trực tuyến", "ok");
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
      state.jobsById.set(msg.job.id, msg.job);
      renderJobs();
    } else if (msg.type === "job_deleted" && msg.id) {
      state.jobsById.delete(msg.id);
      renderJobs();
    }
  };

  socket.onerror = () => {
    if (state.ws !== socket) return;
    if (!state.authError) {
      setWsBadge("Server Offline", "err");
    }
  };

  socket.onclose = () => {
    if (state.ws !== socket) return;
    state.ws = null;
    if (state.authError) {
      return;
    }
    setWsBadge("Server Offline", "err");
    scheduleReconnect();
  };
}

function updatePlatformPill() {
  const platform = detectPlatformClient(els.inputUrl.value);
  els.detectedPlatform.textContent = platform;
  els.detectedPlatform.className = `badge platform-${platform}`;
}

function setStorageBadge(storage) {
  if (!els.storageStatus) return;
  if (!storage) {
    els.storageStatus.textContent = "Object Storage: —";
    els.storageStatus.className = "badge";
    return;
  }
  if (storage.healthy) {
    const bucket = storage.bucket || "S3";
    els.storageStatus.textContent = `Kho S3: ${bucket}`;
    els.storageStatus.className = "badge ok";
  } else {
    els.storageStatus.textContent = "Kho S3: lỗi";
    els.storageStatus.className = "badge err";
  }
}

async function loadSystemStatus() {
  try {
    const data = await fetchSystemStatus(getStoredToken());
    clearAuthFailure();
    els.serverVersion.value = data.version || "—";
    setBinaryBadge(els.ytdlpStatus, "yt-dlp", data.binaries?.yt_dlp);
    setBinaryBadge(els.gallerydlStatus, "gallery-dl", data.binaries?.gallery_dl);
    setBinaryBadge(els.ffmpegStatus, "ffmpeg", data.binaries?.ffmpeg);
    setBinaryBadge(els.denoStatus, "deno", data.binaries?.deno);
    setStorageBadge(data.storage);
    if (data.storage) {
      const endpoint = data.storage.public_endpoint || data.storage.endpoint || "—";
      const bucket = data.storage.bucket || "—";
      els.objectStorageValue.value = `${bucket} @ ${endpoint}`;
      const used = Number(data.storage.used_bytes) || 0;
      const objCount = Number(data.storage.object_count) || 0;
      const maxMb = Number(data.storage.max_storage_mb) || 0;
      const ttlSecs = Number(data.storage.file_ttl_seconds) || 0;
      const maxLabel = maxMb > 0 ? formatBytes(maxMb * 1024 * 1024) : "Không giới hạn";
      const ttlLabel = formatDurationSeconds(ttlSecs);
      els.storageUsageValue.value = `${formatBytes(used)} (${objCount} tệp) / ${maxLabel} (Hạn: ${ttlLabel})`;
    } else {
      els.objectStorageValue.value = "—";
      els.storageUsageValue.value = "—";
    }
    return true;
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure();
      return false;
    }
    setBinaryBadge(els.ytdlpStatus, "yt-dlp", null);
    setBinaryBadge(els.gallerydlStatus, "gallery-dl", null);
    setBinaryBadge(els.ffmpegStatus, "ffmpeg", null);
    setBinaryBadge(els.denoStatus, "deno", null);
    setStorageBadge(null);
    els.objectStorageValue.value = "—";
    els.storageUsageValue.value = "—";
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) {
      setWsBadge("Server Offline", "err");
    }
    return false;
  }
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
      handleAuthFailure();
      return false;
    }
    showToast(`Không tải được danh sách tác vụ: ${err.message}`, "err");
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

function createBadge(text, extraClass) {
  const span = document.createElement("span");
  span.className = `badge ${extraClass}`;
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
    showToast(`Đang tải file (link còn hiệu lực ~${mins} phút).`, "ok");
  } catch (err) {
    if (err instanceof ApiError && err.status === 401) {
      handleAuthFailure();
      return;
    }
    if (err instanceof ApiError && err.status === 410) {
      showToast("File và link tải đã hết hạn và bị xóa khỏi hệ thống.", "warn");
      void loadJobs();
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
      showToast("File và link tải đã hết hạn và bị xóa khỏi hệ thống.", "warn");
      void loadJobs();
      return;
    }
    showToast(`Không thể sao chép link: ${err.message}`, "err");
  }
}

function buildJobCard(job) {
  const card = document.createElement("article");
  card.className = "job-card";
  card.dataset.jobId = job.id;

  // Top row: title/url + badges
  const top = document.createElement("div");
  top.className = "job-top";

  const titleBlock = document.createElement("div");
  titleBlock.className = "job-title-block";

  const hasTitle = typeof job.title === "string" && job.title.trim() !== "";
  const titleEl = document.createElement("div");
  titleEl.className = "job-title";
  titleEl.textContent = hasTitle ? job.title.trim() : job.source_url;
  titleBlock.appendChild(titleEl);

  if (isSafeHttpUrl(job.source_url)) {
    const link = document.createElement("a");
    link.className = "job-url";
    link.href = job.source_url;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.textContent = job.source_url;
    titleBlock.appendChild(link);
  } else {
    const rawUrl = document.createElement("span");
    rawUrl.className = "job-url";
    rawUrl.textContent = job.source_url || "";
    titleBlock.appendChild(rawUrl);
  }

  const badges = document.createElement("div");
  badges.className = "job-badges";
  const platform = job.platform || "unknown";
  const lane = job.lane || "server";
  const status = job.status || "queued";
  const expiry = formatExpiryCountdown(job.expires_at_ms);
  badges.appendChild(createBadge(platform, `platform-${platform}`));
  badges.appendChild(createBadge(lane, `lane-${lane}`));
  badges.appendChild(createBadge(statusLabel(status), `status-${status}`));
  if (expiry.text) {
    const expiryVariant = expiry.expired ? "err" : expiry.urgent ? "warn" : "";
    badges.appendChild(createBadge(expiry.text, expiryVariant));
  }

  top.appendChild(titleBlock);
  top.appendChild(badges);
  card.appendChild(top);

  // Progress bar & stats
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
  stats.appendChild(sizeSpan);

  const speedSpan = document.createElement("span");
  speedSpan.textContent = `Tốc độ: ${formatSpeed(job.speed_bps)}`;
  stats.appendChild(speedSpan);

  const timeSpan = document.createElement("span");
  timeSpan.textContent = formatRelativeTime(job.created_at_ms);

  meta.appendChild(stats);
  meta.appendChild(timeSpan);
  progressWrap.appendChild(meta);
  card.appendChild(progressWrap);

  // Error message
  if (job.error_message) {
    const errEl = document.createElement("div");
    errEl.className = "job-error";
    errEl.textContent = job.error_message;
    card.appendChild(errEl);
  }

  // Output files (stored in Object Storage with 1h expiry)
  const outputs = Array.isArray(job.output_files) ? job.output_files : [];
  if (outputs.length > 0 && !expiry.expired) {
    const outBox = document.createElement("div");
    outBox.className = "job-outputs";
    if (outputs.length > 1) {
      const outHeader = document.createElement("div");
      outHeader.className = "job-outputs-header";

      const countSpan = document.createElement("span");
      countSpan.textContent = `${outputs.length} tệp`;

      const headerActions = document.createElement("div");
      headerActions.className = "job-output-actions";

      headerActions.appendChild(
        createActionButton("Tải tất cả (.zip)", "btn-primary", `dl-zip:${job.id}`, async () => {
          await triggerTempDownload(() => fetchJobArchiveLink(getStoredToken(), job.id), "album.zip");
        }),
      );
      headerActions.appendChild(
        createActionButton("Copy link .zip", "btn-ghost", `copy-zip:${job.id}`, async () => {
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

      const fileName = file?.filename || `file_${idx}`;
      const sizeText = formatBytes(file?.size_bytes || 0);
      const mimeText = file?.content_type || "application/octet-stream";

      const nameEl = document.createElement("div");
      nameEl.className = "job-output-name";
      nameEl.textContent = fileName;

      const metaEl = document.createElement("div");
      metaEl.className = "job-output-path";
      metaEl.textContent = `${sizeText} · ${mimeText}`;

      info.appendChild(nameEl);
      info.appendChild(metaEl);

      const rowActions = document.createElement("div");
      rowActions.className = "job-output-actions";

      rowActions.appendChild(
        createActionButton("Tải về máy", "btn-primary", `dl:${job.id}:${idx}`, async () => {
          await triggerTempDownload(
            () => fetchJobFileLink(getStoredToken(), job.id, idx),
            fileName,
          );
        }),
      );
      rowActions.appendChild(
        createActionButton("Copy link", "btn-ghost", `copy:${job.id}:${idx}`, async () => {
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
    expiredBox.textContent = "File và link tải đã hết hạn và được xóa tự động khỏi hệ thống.";
    card.appendChild(expiredBox);
  }

  // Actions
  const actions = document.createElement("div");
  actions.className = "job-actions";

  if (ACTIVE_STATUSES.has(status)) {
    actions.appendChild(
      createActionButton("Hủy", "btn-warn", `cancel:${job.id}`, async () => {
        try {
          const updated = await cancelJob(getStoredToken(), job.id);
          if (updated?.id) state.jobsById.set(updated.id, updated);
          showToast("Đã gửi yêu cầu hủy tác vụ.", "info");
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) {
            handleAuthFailure();
            return;
          }
          showToast(`Không thể hủy tác vụ: ${err.message}`, "err");
        }
      }),
    );
  }

  if (RETRYABLE_STATUSES.has(status) && lane === "server") {
    actions.appendChild(
      createActionButton("Thử lại", "btn-secondary", `retry:${job.id}`, async () => {
        try {
          const updated = await retryJob(getStoredToken(), job.id);
          if (updated?.id) state.jobsById.set(updated.id, updated);
          showToast("Đã đưa tác vụ vào hàng đợi tải lại.", "ok");
        } catch (err) {
          if (err instanceof ApiError && err.status === 401) {
            handleAuthFailure();
            return;
          }
          showToast(`Không thể thử lại tác vụ: ${err.message}`, "err");
        }
      }),
    );
  }

  const hasLiveFiles = outputs.length > 0 && !expiry.expired;
  actions.appendChild(
    createActionButton("Xóa", hasLiveFiles ? "btn-danger" : "btn-ghost", `delete:${job.id}`, async () => {
      if (hasLiveFiles) {
        const confirmed = window.confirm(
          `Xóa tác vụ và ${outputs.length} file tạm trên kho lưu trữ (Object Storage)?`,
        );
        if (!confirmed) return;
      }
      try {
        await deleteJob(getStoredToken(), job.id);
        state.jobsById.delete(job.id);
        showToast(
          hasLiveFiles
            ? "Đã xóa tác vụ và file trên kho lưu trữ."
            : "Đã xóa tác vụ khỏi danh sách.",
          hasLiveFiles ? "ok" : "info",
        );
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          handleAuthFailure();
          return;
        }
        showToast(`Không thể xóa tác vụ: ${err.message}`, "err");
      }
    }),
  );

  card.appendChild(actions);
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
    els.jobsEmpty.textContent =
      "Cần API Token hợp lệ để xem và quản lý tác vụ. Vui lòng cập nhật trong phần Cài đặt.";
    els.jobsEmpty.className = "empty-state auth-required";
    els.jobsEmpty.hidden = false;
    return;
  }

  if (visibleJobs.length === 0) {
    const filterMessages = {
      all: "Chưa có tác vụ tải xuống nào. Dán URL ở trên để bắt đầu.",
      active: "Không có tác vụ nào đang chạy.",
      completed: "Chưa có tác vụ nào hoàn thành.",
      failed: "Không có tác vụ lỗi hoặc đã hủy.",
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
      handleAuthFailure("Chưa có API_TOKEN. Vui lòng nhập API_TOKEN của VPS để kết nối.");
      return;
    }
    clearAuthFailure();
    state.reconnectAttempt = 0;
    const statusOk = await loadSystemStatus();
    if (!statusOk && state.authError) return;
    await loadJobs();
    if (!state.authError) {
      connectWebSocket();
      showToast("Đã lưu token và kết nối lại.", "ok");
    }
  });

  els.btnUpdateYtdlp.addEventListener("click", async () => {
    if (els.btnUpdateYtdlp.disabled) return;
    const originalText = els.btnUpdateYtdlp.textContent;
    els.btnUpdateYtdlp.disabled = true;
    els.btnUpdateYtdlp.textContent = "Đang cập nhật...";
    try {
      const res = await updateYtdlp(getStoredToken());
      const output = res?.output?.trim() || "Đã cập nhật yt-dlp thành công.";
      showToast(output, "ok", 7000);
      await loadSystemStatus();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure();
        return;
      }
      showToast(`Cập nhật yt-dlp thất bại: ${err.message}`, "err", 7000);
    } finally {
      els.btnUpdateYtdlp.disabled = false;
      els.btnUpdateYtdlp.textContent = originalText;
    }
  });

  els.inputUrl.addEventListener("input", () => {
    updatePlatformPill();
    if (!els.formError.hidden) showFormError("");
  });

  els.downloadForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    showFormError("");

    const sourceUrl = els.inputUrl.value.trim();
    const title = els.inputTitle.value.trim();

    if (!isSafeHttpUrl(sourceUrl)) {
      showFormError("URL không hợp lệ. Chỉ chấp nhận liên kết http:// hoặc https://.");
      els.inputUrl.focus();
      return;
    }

    els.btnSubmit.disabled = true;
    try {
      const job = await createJob(getStoredToken(), {
        source_url: sourceUrl,
        title: title || undefined,
      });
      if (job?.id) {
        state.jobsById.set(job.id, job);
        renderJobs();
      }
      els.inputUrl.value = "";
      els.inputTitle.value = "";
      updatePlatformPill();
      showToast("Đã thêm tác vụ tải xuống.", "ok");
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure();
        return;
      }
      showFormError(`Không thể tạo tác vụ: ${err.message}`);
    } finally {
      els.btnSubmit.disabled = false;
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
      await Promise.all([loadSystemStatus(), loadJobs()]);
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
    handleAuthFailure("Chưa có API_TOKEN. Vui lòng nhập API_TOKEN của VPS để kết nối.");
    return;
  }

  const statusOk = await loadSystemStatus();
  if (state.authError) {
    return;
  }
  await loadJobs();
  if (state.authError) {
    return;
  }
  if (statusOk || !state.authError) {
    connectWebSocket();
  }
  window.setInterval(() => {
    if (!state.authError && state.jobsById.size > 0) {
      renderJobs();
    }
  }, EXPIRY_REFRESH_MS);
}

init();
