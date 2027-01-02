import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useLocation, useSearch } from "wouter";
import { Badge } from "../components/Badge.tsx";
import { Header } from "../components/Header.tsx";
import { LinkIcon, RefreshIcon } from "../components/Icons.tsx";
import { InspectLoading } from "../components/InspectLoading.tsx";
import { InspectPanel } from "../components/InspectPanel.tsx";
import type { InspectSelection } from "../components/InspectPanel.tsx";
import { JobCard } from "../components/JobCard.tsx";
import { SettingsPanel } from "../components/SettingsPanel.tsx";
import { buildLoginRedirectUrl, useAuth } from "../context/AuthContext.tsx";
import { useCookieModal } from "../context/CookieModalContext.tsx";
import { useToast } from "../context/ToastContext.tsx";
import { useJobsRealtime } from "../hooks/useJobsRealtime.ts";
import { useNowTick } from "../hooks/useNowTick.ts";
import {
  ApiError,
  cancelJob,
  clearJobHistory,
  createJob,
  deleteJob,
  fetchJobArchiveLink,
  fetchJobFileLink,
  inspectMedia,
  retryJob,
} from "../lib/api.ts";
import { copyTempLink, triggerTempDownload } from "../lib/download.ts";
import {
  ACTIVE_STATUSES,
  detectPlatformClient,
  formatClientError,
  formatJobError,
  isSafeHttpUrl,
  platformLabel,
} from "../lib/format.ts";
import type { ApiJob, CreateJobPayload, InspectResult } from "../types/api.ts";

type FilterKey = "all" | "active" | "completed" | "failed";

const FILTER_LABELS: ReadonlyArray<{ key: FilterKey; label: string }> = [
  { key: "all", label: "Tất cả" },
  { key: "active", label: "Đang xử lý" },
  { key: "completed", label: "Đã xong" },
  { key: "failed", label: "Chưa thành công" },
];

const EMPTY_MESSAGES: Readonly<Record<FilterKey, string>> = {
  all: "Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu.",
  active: "Hiện không có mục nào đang xử lý.",
  completed: "Chưa có mục nào hoàn tất.",
  failed: "Không có mục nào gặp sự cố.",
};

function matchesFilter(job: ApiJob, filter: FilterKey): boolean {
  if (filter === "active") return ACTIVE_STATUSES.has(job.status);
  if (filter === "completed") return job.status === "completed";
  if (filter === "failed") return job.status === "failed" || job.status === "canceled";
  return true;
}

export function HomePage() {
  const { status, user, handleAuthError } = useAuth();
  const [, setLocation] = useLocation();
  const { showToast } = useToast();
  const { modalConfig, openCookieModal } = useCookieModal();
  const search = useSearch();

  const { queryUrl, queryReferer, queryOrigin } = useMemo(() => {
    const params = new URLSearchParams(search);
    const url = (params.get("url") ?? "").trim();
    const rawReferer = (params.get("referer") ?? "").trim();
    const rawOrigin = (params.get("origin") ?? "").trim();
    return {
      queryUrl: url,
      queryReferer: isSafeHttpUrl(rawReferer) ? rawReferer : undefined,
      queryOrigin: isSafeHttpUrl(rawOrigin) ? rawOrigin : undefined,
    };
  }, [search]);

  useEffect(() => {
    if (status === "unauthenticated") {
      const current = `${window.location.pathname}${window.location.search}`;
      setLocation(buildLoginRedirectUrl(current), { replace: true });
    }
  }, [search, setLocation, status]);

  const [urlInput, setUrlInput] = useState("");
  const [formError, setFormError] = useState("");
  const [inspecting, setInspecting] = useState(false);
  const [inspectResult, setInspectResult] = useState<InspectResult | null>(null);
  const [submittingSelection, setSubmittingSelection] = useState(false);
  const [activeFilter, setActiveFilter] = useState<FilterKey>("all");
  const [refreshing, setRefreshing] = useState(false);

  const urlInputRef = useRef<HTMLInputElement | null>(null);
  const activeHeadersRef = useRef<{ sourceUrl: string; referer?: string; origin?: string } | null>(
    null,
  );
  const lastSyncedQueryUrlRef = useRef<string | null>(null);
  const lastAutoInspectKeyRef = useRef<string | null>(null);
  const promptedJobIdsRef = useRef<Set<string>>(new Set());
  const modalOpenRef = useRef(false);
  modalOpenRef.current = modalConfig !== null;

  const openRetryJobCookieModalRef = useRef<(job: ApiJob) => void>(() => {});

  const handleActiveJobNeedsCookie = useCallback((job: ApiJob) => {
    if (promptedJobIdsRef.current.has(job.id) || modalOpenRef.current) {
      return;
    }
    promptedJobIdsRef.current.add(job.id);
    openRetryJobCookieModalRef.current(job);
  }, []);

  const handleErrorToast = useCallback(
    (message: string) => {
      showToast(message, "err");
    },
    [showToast],
  );

  const isAuthenticated = status === "authenticated" && user !== null;

  const {
    jobsById,
    loadingJobs,
    connectionState,
    upsertJob,
    removeJob,
    markJobExpired,
    clearTerminalJobsLocal,
    syncJobs,
    reconnectNow,
  } = useJobsRealtime({
    enabled: isAuthenticated,
    userId: user?.id ?? null,
    onAuthError: handleAuthError,
    onErrorToast: handleErrorToast,
    onActiveJobNeedsCookie: handleActiveJobNeedsCookie,
  });

  const openRetryJobCookieModal = useCallback(
    (job: ApiJob) => {
      openCookieModal({
        message: formatJobError(job),
        onSubmit: async (submittedCookie) => {
          const created = await createJob({
            source_url: job.source_url,
            title: job.title || undefined,
            cookie_code: submittedCookie,
          });
          upsertJob(created);
          showToast("Đã lưu cookie vào tài khoản và gửi tác vụ.", "ok");
        },
      });
    },
    [openCookieModal, showToast, upsertJob],
  );
  openRetryJobCookieModalRef.current = openRetryJobCookieModal;

  const allJobs = useMemo(
    () =>
      Array.from(jobsById.values()).sort(
        (a, b) => (Number(b.created_at_ms) || 0) - (Number(a.created_at_ms) || 0),
      ),
    [jobsById],
  );

  const nowMs = useNowTick(30000, isAuthenticated && allJobs.length > 0);

  const counts = useMemo(() => {
    let active = 0;
    let completed = 0;
    let failed = 0;
    for (const job of allJobs) {
      if (ACTIVE_STATUSES.has(job.status)) active += 1;
      else if (job.status === "completed") completed += 1;
      else if (job.status === "failed" || job.status === "canceled") failed += 1;
    }
    return {
      all: allJobs.length,
      active,
      completed,
      failed,
    };
  }, [allJobs]);

  const visibleJobs = useMemo(
    () => allJobs.filter((job) => matchesFilter(job, activeFilter)),
    [allJobs, activeFilter],
  );

  const detectedPlatform = detectPlatformClient(urlInput);
  const detectedLabel = platformLabel(detectedPlatform);

  const handleUrlChange = (nextValue: string) => {
    setUrlInput(nextValue);
    if (formError) setFormError("");
  };

  const runInspect = useCallback(
    async (rawUrl: string, headers?: { referer?: string; origin?: string }) => {
      const sourceUrl = rawUrl.trim();
      if (!isSafeHttpUrl(sourceUrl)) {
        setFormError("Vui lòng dán một đường dẫn hợp lệ (bắt đầu bằng http:// hoặc https://).");
        urlInputRef.current?.focus();
        return;
      }

      if (!isAuthenticated) {
        return;
      }

      activeHeadersRef.current =
        headers && (headers.referer || headers.origin)
          ? { sourceUrl, referer: headers.referer, origin: headers.origin }
          : null;

      setFormError("");
      setInspecting(true);
      setInspectResult(null);

      try {
        const result = await inspectMedia({ source_url: sourceUrl });
        setInspectResult(result);
      } catch (err) {
        if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
          handleAuthError(err.status);
          return;
        }
        const message = formatClientError(
          err,
          "Không thể kiểm tra các tùy chọn chất lượng cho đường dẫn này.",
        );
        setFormError(message);
        if (err instanceof ApiError && err.requiresCookie) {
          openCookieModal({
            message,
            onSubmit: async (submittedCookie) => {
              const result = await inspectMedia({
                source_url: sourceUrl,
                cookie_code: submittedCookie,
              });
              setInspectResult(result);
              setFormError("");
              showToast("Đã lưu cookie vào tài khoản.", "ok");
            },
          });
        }
      } finally {
        setInspecting(false);
      }
    },
    [handleAuthError, isAuthenticated, openCookieModal, showToast],
  );

  useEffect(() => {
    if (!queryUrl) {
      return;
    }

    if (lastSyncedQueryUrlRef.current !== queryUrl) {
      lastSyncedQueryUrlRef.current = queryUrl;
      setUrlInput(queryUrl);
      setFormError("");
    }

    if (!isAuthenticated) {
      return;
    }

    if (!isSafeHttpUrl(queryUrl)) {
      const invalidKey = `invalid\0${queryUrl}`;
      if (lastAutoInspectKeyRef.current !== invalidKey) {
        lastAutoInspectKeyRef.current = invalidKey;
        setFormError("Vui lòng dán một đường dẫn hợp lệ (bắt đầu bằng http:// hoặc https://).");
      }
      return;
    }

    const autoKey = `${user.id}\0${queryUrl}\0${queryReferer ?? ""}\0${queryOrigin ?? ""}`;
    if (lastAutoInspectKeyRef.current !== autoKey) {
      lastAutoInspectKeyRef.current = autoKey;
      void runInspect(
        queryUrl,
        queryReferer || queryOrigin
          ? { referer: queryReferer, origin: queryOrigin }
          : undefined,
      );
    }
  }, [isAuthenticated, queryOrigin, queryReferer, queryUrl, runInspect, user?.id]);

  const handleInspectSubmit = async (event: FormEvent) => {
    event.preventDefault();
    const trimmed = urlInput.trim();
    const headers =
      trimmed === queryUrl && (queryReferer || queryOrigin)
        ? { referer: queryReferer, origin: queryOrigin }
        : undefined;
    await runInspect(trimmed, headers);
  };

  const handleSelectedDownload = async (selection: InspectSelection) => {
    if (!inspectResult || submittingSelection || !isAuthenticated) return;
    setFormError("");

    const payload: CreateJobPayload = {
      source_url: inspectResult.source_url,
      title: inspectResult.title || undefined,
      download_mode: selection.mode,
    };

    const activeHeaders = activeHeadersRef.current;
    if (activeHeaders && activeHeaders.sourceUrl === inspectResult.source_url.trim()) {
      if (activeHeaders.referer) {
        payload.referer = activeHeaders.referer;
      }
      if (activeHeaders.origin) {
        payload.origin = activeHeaders.origin;
      }
    }

    if (selection.mode === "video_only") {
      if (!selection.videoFormatId) return;
      payload.video_format_id = selection.videoFormatId;
    } else if (selection.mode === "audio_only") {
      if (!selection.audioFormatId) return;
      payload.audio_format_id = selection.audioFormatId;
    } else if (selection.mode === "merged") {
      if (!selection.videoFormatId) return;
      payload.video_format_id = selection.videoFormatId;
      if (selection.audioFormatId) {
        payload.audio_format_id = selection.audioFormatId;
      }
    }

    setSubmittingSelection(true);
    try {
      const job = await createJob(payload);
      upsertJob(job);
      const toastMsg =
        selection.mode === "video_only"
          ? "Đã thêm bản chỉ video vào danh sách tải."
          : selection.mode === "audio_only"
            ? "Đã thêm bản chỉ âm thanh vào danh sách tải."
            : selection.mode === "auto"
              ? "Đã thêm album vào danh sách tải."
              : "Đã thêm bản ghép đã chọn vào danh sách tải.";
      showToast(toastMsg, "ok");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      if (err instanceof ApiError && err.requiresCookie) {
        openCookieModal({
          message: formatClientError(err),
          onSubmit: async (submittedCookie) => {
            const job = await createJob({ ...payload, cookie_code: submittedCookie });
            upsertJob(job);
            showToast("Đã lưu cookie vào tài khoản và gửi tác vụ.", "ok");
          },
        });
        return;
      }
      setFormError(formatClientError(err, "Không thể gửi yêu cầu tải lúc này. Vui lòng thử lại."));
    } finally {
      setSubmittingSelection(false);
    }
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      const ok = await syncJobs();
      if (ok && connectionState !== "ready") {
        reconnectNow();
      }
    } finally {
      setRefreshing(false);
    }
  };

  const makeDownloadCallbacks = (jobId: string) => ({
    showToast,
    onAuthFailure: (code: 401 | 403) => handleAuthError(code),
    onExpired: () => {
      markJobExpired(jobId);
    },
  });

  const handleCancelJob = async (job: ApiJob) => {
    try {
      const updated = await cancelJob(job.id);
      upsertJob(updated);
      showToast("Đã hủy.", "info");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      if (err instanceof ApiError && err.status === 404) {
        removeJob(job.id);
        showToast("Tác vụ này không còn tồn tại trên máy chủ.", "warn");
        return;
      }
      showToast(formatClientError(err, "Không thể hủy lúc này. Vui lòng thử lại."), "err");
    }
  };

  const handleRetryJob = async (job: ApiJob) => {
    try {
      const updated = await retryJob(job.id);
      upsertJob(updated);
      showToast("Đã thêm lại vào hàng chờ.", "ok");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      if (err instanceof ApiError && err.status === 404) {
        try {
          const created = await createJob({
            source_url: job.source_url,
            title: job.title || undefined,
          });
          removeJob(job.id);
          upsertJob(created);
          showToast("Đã thêm lại vào hàng chờ.", "ok");
        } catch (createErr) {
          if (
            createErr instanceof ApiError &&
            (createErr.status === 401 || createErr.status === 403)
          ) {
            handleAuthError(createErr.status);
            return;
          }
          showToast(
            formatClientError(createErr, "Không thể thử lại lúc này. Vui lòng thử lại."),
            "err",
          );
        }
        return;
      }
      showToast(formatClientError(err, "Không thể thử lại lúc này. Vui lòng thử lại."), "err");
    }
  };

  const handleDeleteJob = async (job: ApiJob) => {
    const outputs = job.output_files ?? [];
    const hasLiveFiles =
      outputs.length > 0 && !(job.expires_at_ms && job.expires_at_ms <= Date.now());
    if (hasLiveFiles) {
      const confirmed = window.confirm(`Xóa mục này và ${outputs.length} tệp đi kèm?`);
      if (!confirmed) return;
    }

    try {
      await deleteJob(job.id);
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      if (!(err instanceof ApiError && err.status === 404)) {
        showToast(formatClientError(err, "Không thể xóa lúc này. Vui lòng thử lại."), "err");
        return;
      }
    }

    removeJob(job.id);
    showToast("Đã xóa.", "ok");
  };

  const handleClearHistory = async () => {
    const terminalCount = counts.completed + counts.failed;
    if (terminalCount === 0) return;

    const confirmed = window.confirm(
      `Xóa ${terminalCount} mục đã kết thúc khỏi lịch sử tải của tài khoản này?`,
    );
    if (!confirmed) return;

    try {
      await clearJobHistory();
      clearTerminalJobsLocal();
      showToast("Đã xóa lịch sử tải của tài khoản.", "ok");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      showToast(formatClientError(err, "Không thể xóa lịch sử lúc này. Vui lòng thử lại."), "err");
    }
  };

  if (!isAuthenticated) {
    return (
      <div className="container">
        <div className="empty-state">Đang kiểm tra đăng nhập...</div>
      </div>
    );
  }

  return (
    <div className="container">
      <Header connectionState={connectionState} />

      <SettingsPanel />

      <section className="card hero-card" aria-labelledby="quick-download-heading">
        <div className="hero-header">
          <div>
            <h1 id="quick-download-heading">Tải video &amp; hình ảnh</h1>
            <p className="section-subtitle">
              Dán đường dẫn từ YouTube, TikTok, Facebook hoặc Instagram
            </p>
          </div>
          {detectedLabel && (
            <Badge className={`platform-badge platform-${detectedPlatform}`}>
              {detectedLabel}
            </Badge>
          )}
        </div>

        <form className="download-form" onSubmit={(event) => void handleInspectSubmit(event)} noValidate>
          <div className="url-composer">
            <div className="url-input-wrap">
              <LinkIcon />
              <label htmlFor="input-url" className="sr-only">
                Đường dẫn video hoặc bài viết
              </label>
              <input
                ref={urlInputRef}
                id="input-url"
                name="source_url"
                type="url"
                required
                placeholder="Dán đường dẫn video hoặc bài viết tại đây..."
                autoComplete="off"
                inputMode="url"
                value={urlInput}
                onChange={(event) => handleUrlChange(event.target.value)}
              />
            </div>
            <button type="submit" className="btn btn-primary btn-submit" disabled={inspecting}>
              {inspecting ? "Đang kiểm tra..." : "Kiểm tra link"}
            </button>
          </div>

          {formError && (
            <p className="inline-error" role="alert">
              {formError}
            </p>
          )}
        </form>

        {inspecting && <InspectLoading />}

        {!inspecting && inspectResult && (
          <InspectPanel
            result={inspectResult}
            busy={submittingSelection}
            onDownload={(selection) => void handleSelectedDownload(selection)}
          />
        )}
      </section>

      <section className="jobs-section" aria-labelledby="jobs-heading">
        <div className="jobs-toolbar">
          <div className="jobs-toolbar-top">
            <h2 id="jobs-heading">Lịch sử tải</h2>
            <div className="jobs-toolbar-actions">
              {counts.completed + counts.failed > 0 && (
                <button
                  type="button"
                  className="btn btn-danger-ghost btn-sm"
                  onClick={() => void handleClearHistory()}
                >
                  Xóa lịch sử
                </button>
              )}
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                disabled={refreshing}
                onClick={() => void handleRefresh()}
              >
                <RefreshIcon />
                <span>Làm mới</span>
              </button>
            </div>
          </div>

          <div className="filter-tabs" role="tablist" aria-label="Lọc danh sách">
            {FILTER_LABELS.map((tab) => {
              const isActive = tab.key === activeFilter;
              return (
                <button
                  key={tab.key}
                  type="button"
                  className={isActive ? "tab active" : "tab"}
                  role="tab"
                  aria-selected={isActive}
                  onClick={() => setActiveFilter(tab.key)}
                >
                  <span>{tab.label}</span>
                  <span className="tab-count">{counts[tab.key]}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="jobs-list" aria-live="polite">
          {visibleJobs.map((job) => (
            <JobCard
              key={job.id}
              job={job}
              nowMs={nowMs}
              onCancel={handleCancelJob}
              onRetry={handleRetryJob}
              onDelete={handleDeleteJob}
              onCookieRetry={openRetryJobCookieModal}
              onDownloadFile={(target, idx, filename) =>
                triggerTempDownload(
                  () => fetchJobFileLink(target.id, idx),
                  filename,
                  makeDownloadCallbacks(target.id),
                )
              }
              onCopyFileLink={(target, idx) =>
                copyTempLink(
                  () => fetchJobFileLink(target.id, idx),
                  makeDownloadCallbacks(target.id),
                )
              }
              onDownloadArchive={(target) =>
                triggerTempDownload(
                  () => fetchJobArchiveLink(target.id),
                  "album.zip",
                  makeDownloadCallbacks(target.id),
                )
              }
              onCopyArchiveLink={(target) =>
                copyTempLink(
                  () => fetchJobArchiveLink(target.id),
                  makeDownloadCallbacks(target.id),
                )
              }
            />
          ))}
        </div>

        {loadingJobs && allJobs.length === 0 ? (
          <div className="empty-state">Đang tải lịch sử...</div>
        ) : (
          visibleJobs.length === 0 && (
            <div className="empty-state">{EMPTY_MESSAGES[activeFilter]}</div>
          )
        )}
      </section>
    </div>
  );
}
