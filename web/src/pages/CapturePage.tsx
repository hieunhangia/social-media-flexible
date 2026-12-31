import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link } from "wouter";
import { Badge } from "../components/Badge.tsx";
import { Header } from "../components/Header.tsx";
import { MediaKindIcon } from "../components/Icons.tsx";
import { JobCard } from "../components/JobCard.tsx";
import { TokenPanel } from "../components/TokenPanel.tsx";
import { useAuth } from "../context/AuthContext.tsx";
import { useCookieModal } from "../context/CookieModalContext.tsx";
import { useToast } from "../context/ToastContext.tsx";
import { useNowTick } from "../hooks/useNowTick.ts";
import { useSingleJobTracker } from "../hooks/useSingleJobTracker.ts";
import {
  ApiError,
  cancelJob,
  createJob,
  fetchJobArchiveLink,
  fetchJobFileLink,
  retryJob,
} from "../lib/api.ts";
import {
  buildCreateJobBody,
  decodeCaptureHash,
  inferMediaFormat,
  summarizeCaptureMedia,
} from "../lib/capture-payload.ts";
import { getStoredCookieCode } from "../lib/cookie-storage.ts";
import { copyTempLink, triggerTempDownload } from "../lib/download.ts";
import { reconcileMissingJob, removeHistoryJob } from "../lib/history-storage.ts";
import {
  displayUrl,
  formatBytes,
  formatClientError,
  formatExpiryCountdown,
  formatJobError,
  platformLabel,
} from "../lib/format.ts";
import type { ApiJob, CaptureItem, CapturePayload } from "../types/api.ts";

function CaptureItemRow({
  item,
  checked,
  multi,
  onToggle,
}: {
  item: CaptureItem;
  checked: boolean;
  multi: boolean;
  onToggle: () => void;
}) {
  const [imgFailed, setImgFailed] = useState(false);

  return (
    <div className="capture-item">
      {multi && (
        <label className="capture-check">
          <input type="checkbox" checked={checked} onChange={onToggle} />
        </label>
      )}
      <div className="capture-thumb-wrap">
        {item.media_kind === "image" && !imgFailed ? (
          <img
            className="capture-thumb"
            src={item.url}
            alt="Ảnh xem trước"
            loading="lazy"
            referrerPolicy="no-referrer"
            onError={() => setImgFailed(true)}
          />
        ) : (
          <div className="capture-thumb-fallback">
            <MediaKindIcon kind={item.media_kind} />
          </div>
        )}
      </div>
      <div className="capture-item-info">
        <div className="capture-item-title">{item.filename_hint || item.label || "Tệp nội dung"}</div>
        <div className="job-badges">
          <Badge>{inferMediaFormat(item)}</Badge>
          {item.width > 0 && item.height > 0 && <Badge>{`${item.width} × ${item.height}`}</Badge>}
          {item.size_bytes > 0 && <Badge variant="ok">{formatBytes(item.size_bytes)}</Badge>}
        </div>
      </div>
    </div>
  );
}

export function CapturePage() {
  const { token, handleAuthFailure, setSettingsOpen } = useAuth();
  const { showToast } = useToast();
  const { cookieCode, openCookieModal } = useCookieModal();

  const [payload, setPayload] = useState<CapturePayload | null>(null);
  const [decodeError, setDecodeError] = useState("");
  const [titleInput, setTitleInput] = useState("");
  const [selectedIndices, setSelectedIndices] = useState<Set<number>>(() => new Set());
  const [autoSave, setAutoSave] = useState(true);
  const [captureError, setCaptureError] = useState("");
  const [submitting, setSubmitting] = useState(false);

  const tokenInputRef = useRef<HTMLInputElement | null>(null);
  const jobPanelRef = useRef<HTMLElement | null>(null);
  const autoDownloadedIdsRef = useRef<Set<string>>(new Set());
  const promptedJobIdsRef = useRef<Set<string>>(new Set());
  const autoSaveRef = useRef(autoSave);
  const tokenRef = useRef(token);
  const cookieCodeRef = useRef(cookieCode);

  autoSaveRef.current = autoSave;
  tokenRef.current = token;
  cookieCodeRef.current = cookieCode;

  const resolveSavedCookie = useCallback(
    (): string | undefined => (cookieCodeRef.current || getStoredCookieCode()).trim() || undefined,
    [],
  );

  const applyJobUpdateRef = useRef<(job: ApiJob) => void>(() => {});
  const trackJobRef = useRef<(jobId: string) => void>(() => {});
  const markCurrentJobExpiredRef = useRef<() => void>(() => {});

  const downloadCallbacks = useMemo(
    () => ({
      showToast,
      onAuthFailure: (message: string) => handleAuthFailure(message),
      onExpired: () => markCurrentJobExpiredRef.current(),
    }),
    [handleAuthFailure, showToast],
  );

  const handleJobCompleted = useCallback(
    (job: ApiJob) => {
      if (!autoSaveRef.current || autoDownloadedIdsRef.current.has(job.id)) {
        return;
      }
      const outputs = job.output_files ?? [];
      if (outputs.length === 0) return;
      const expiry = formatExpiryCountdown(job.expires_at_ms);
      if (expiry.expired) return;

      autoDownloadedIdsRef.current.add(job.id);
      const activeToken = tokenRef.current;
      if (outputs.length === 1) {
        void triggerTempDownload(
          () => fetchJobFileLink(activeToken, job.id, 0),
          outputs[0]?.filename || "media",
          downloadCallbacks,
        );
      } else {
        void triggerTempDownload(
          () => fetchJobArchiveLink(activeToken, job.id),
          "album.zip",
          downloadCallbacks,
        );
      }
    },
    [downloadCallbacks],
  );

  const openCookieRetryForJob = useCallback(
    (job: ApiJob) => {
      openCookieModal({
        message: formatJobError(job),
        onSubmit: async (cookieCode) => {
          const created = await createJob(tokenRef.current, {
            source_url: job.source_url,
            title: job.title || undefined,
            cookie_code: cookieCode,
          });
          applyJobUpdateRef.current(created);
          trackJobRef.current(created.id);
          showToast("Đã lưu cookie trên trình duyệt và gửi tác vụ.", "ok");
        },
      });
    },
    [openCookieModal, showToast],
  );

  const handleActiveJobNeedsCookie = useCallback(
    (job: ApiJob) => {
      if (promptedJobIdsRef.current.has(job.id)) return;
      promptedJobIdsRef.current.add(job.id);
      openCookieRetryForJob(job);
    },
    [openCookieRetryForJob],
  );

  const { currentJob, applyJobUpdate, markCurrentJobExpired, trackJob, resetJob } =
    useSingleJobTracker({
      token,
      onAuthFailure: handleAuthFailure,
      onJobCompleted: handleJobCompleted,
      onActiveJobNeedsCookie: handleActiveJobNeedsCookie,
    });
  applyJobUpdateRef.current = applyJobUpdate;
  trackJobRef.current = trackJob;
  markCurrentJobExpiredRef.current = markCurrentJobExpired;

  const nowMs = useNowTick(30000, currentJob?.status === "completed");

  const loadFromHash = useCallback(() => {
    resetJob();
    setCaptureError("");
    const decoded = decodeCaptureHash(window.location.hash);
    if (!decoded.ok) {
      setPayload(null);
      setTitleInput("");
      setSelectedIndices(new Set());
      setDecodeError(decoded.error);
      return;
    }
    setDecodeError("");
    setPayload(decoded.payload);
    setTitleInput(decoded.payload.title || "");
    setSelectedIndices(new Set(decoded.payload.items.map((_, idx) => idx)));
  }, [resetJob]);

  useEffect(() => {
    document.title = "Xác nhận tải · Tải Media";
    loadFromHash();
    window.addEventListener("hashchange", loadFromHash);
    return () => {
      document.title = "Tải Media";
      window.removeEventListener("hashchange", loadFromHash);
    };
  }, [loadFromHash]);

  useEffect(() => {
    if (!token && payload) {
      handleAuthFailure("Nhập mã truy cập trước khi nhấn Tải ngay.");
    }
  }, [handleAuthFailure, payload, token]);

  const summary = useMemo(() => (payload ? summarizeCaptureMedia(payload) : null), [payload]);
  const pLabel = payload ? platformLabel(payload.platform) : "";
  const items = payload?.items ?? [];
  const multi = items.length > 1;
  const disableDownload = submitting || (multi && selectedIndices.size === 0);

  const toggleItem = (idx: number) => {
    setSelectedIndices((prev) => {
      const next = new Set(prev);
      if (next.has(idx)) next.delete(idx);
      else next.add(idx);
      return next;
    });
  };

  const handleDownloadNow = async () => {
    if (!payload || submitting) return;
    setCaptureError("");

    if (!token) {
      handleAuthFailure("Vui lòng nhập mã truy cập trước khi tải.");
      window.setTimeout(() => tokenInputRef.current?.focus(), 0);
      return;
    }

    let body;
    try {
      body = buildCreateJobBody(payload, {
        titleOverride: titleInput,
        selectedIndices: Array.from(selectedIndices).sort((a, b) => a - b),
      });
    } catch (err) {
      setCaptureError(err instanceof Error ? err.message : "Thông tin chưa hợp lệ.");
      return;
    }

    const savedCookie = resolveSavedCookie();
    const requestBody = savedCookie ? { ...body, cookie_code: savedCookie } : body;

    setSubmitting(true);
    try {
      const job = await createJob(token, requestBody);
      applyJobUpdate(job);
      trackJob(job.id);
      showToast("Đã bắt đầu tải xuống.", "ok");
      window.setTimeout(() => {
        jobPanelRef.current?.scrollIntoView({ behavior: "smooth", block: "nearest" });
      }, 0);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure(formatClientError(err));
        return;
      }
      if (err instanceof ApiError && err.requiresCookie) {
        openCookieModal({
          message: formatClientError(err),
          onSubmit: async (submittedCookie) => {
            const job = await createJob(token, { ...body, cookie_code: submittedCookie });
            applyJobUpdate(job);
            trackJob(job.id);
            showToast("Đã lưu cookie trên trình duyệt và gửi tác vụ.", "ok");
          },
        });
        return;
      }
      setCaptureError(formatClientError(err, "Không thể bắt đầu tải lúc này. Vui lòng thử lại."));
    } finally {
      setSubmitting(false);
    }
  };

  const handleCancelJob = async (job: ApiJob) => {
    try {
      const updated = await cancelJob(token, job.id);
      applyJobUpdate(updated);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure(formatClientError(err));
        return;
      }
      if (err instanceof ApiError && err.status === 404) {
        applyJobUpdate(reconcileMissingJob(job));
        showToast("Tác vụ này không còn tồn tại trên máy chủ.", "warn");
        return;
      }
      showToast(formatClientError(err, "Không thể hủy lúc này. Vui lòng thử lại."), "err");
    }
  };

  const handleRetryJob = async (job: ApiJob) => {
    const savedCookie = resolveSavedCookie();
    try {
      const updated = await retryJob(token, job.id, savedCookie);
      applyJobUpdate(updated);
      trackJob(updated.id);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthFailure(formatClientError(err));
        return;
      }
      if (err instanceof ApiError && err.status === 404) {
        try {
          const created = await createJob(token, {
            source_url: job.source_url,
            title: job.title || undefined,
            ...(savedCookie ? { cookie_code: savedCookie } : {}),
          });
          removeHistoryJob(job.id);
          applyJobUpdate(created);
          trackJob(created.id);
          showToast("Đã thêm lại vào hàng chờ.", "ok");
        } catch (createErr) {
          if (createErr instanceof ApiError && createErr.status === 401) {
            handleAuthFailure(formatClientError(createErr));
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

  return (
    <div className="container">
      <Header showBackLink />

      <TokenPanel
        subtitle="Dùng chung với trang chủ trên trình duyệt này."
        inputRef={tokenInputRef}
        onTokenSaved={() => {
          setSettingsOpen(false);
          showToast("Đã lưu mã truy cập.", "ok");
        }}
      />

      {decodeError && (
        <section className="card empty-state">
          <p>{decodeError}</p>
          <Link href="/" className="btn btn-primary">
            Về trang chủ
          </Link>
        </section>
      )}

      {payload && summary && (
        <section className="card capture-card">
          <div className="section-heading-row">
            <div>
              <h1>Xác nhận tải xuống</h1>
              <p className="section-subtitle">
                {summary.lane === "server"
                  ? "Hệ thống sẽ tự động lấy chất lượng tốt nhất từ đường dẫn này."
                  : summary.hasManifest || summary.hasDashAudio
                    ? "Hình ảnh và âm thanh sẽ được hoàn thiện tự động trước khi tải về."
                    : "Chọn các mục bên dưới rồi nhấn Tải ngay."}
              </p>
            </div>
            <div className="job-badges">
              {pLabel && <Badge className={`platform-${payload.platform}`}>{pLabel}</Badge>}
              <Badge>{summary.kindLabel}</Badge>
              {summary.totalKnownBytes > 0 && (
                <Badge variant="ok">{formatBytes(summary.totalKnownBytes)}</Badge>
              )}
            </div>
          </div>

          <div className="capture-meta">
            <div className="field">
              <label htmlFor="input-title" className="field-label-inline">
                <span>Tên gợi nhớ</span>
                <span className="optional-hint">Không bắt buộc</span>
              </label>
              <input
                id="input-title"
                type="text"
                autoComplete="off"
                placeholder="Để trống để đặt tên tự động"
                value={titleInput}
                onChange={(event) => setTitleInput(event.target.value)}
              />
            </div>
            <div className="capture-source-row">
              <span className="capture-source-label">Nguồn:</span>
              <a
                className="job-url"
                href={payload.source_url}
                target="_blank"
                rel="noopener noreferrer"
                title={payload.source_url}
              >
                {displayUrl(payload.source_url)}
              </a>
            </div>
          </div>

          {summary.lane === "direct" && (
            <div className="capture-items-section">
              {multi && (
                <div className="capture-selection-toolbar">
                  <span>{`Đã chọn ${selectedIndices.size}/${items.length} mục`}</span>
                  <div className="capture-selection-actions">
                    <button
                      type="button"
                      className="btn btn-ghost btn-sm"
                      onClick={() => setSelectedIndices(new Set(items.map((_, idx) => idx)))}
                    >
                      Chọn tất cả
                    </button>
                    <button
                      type="button"
                      className="btn btn-ghost btn-sm"
                      onClick={() => setSelectedIndices(new Set())}
                    >
                      Bỏ chọn
                    </button>
                  </div>
                </div>
              )}
              <div className="capture-items-list">
                {items.map((item, idx) => (
                  <CaptureItemRow
                    key={`${item.url}-${idx}`}
                    item={item}
                    checked={selectedIndices.has(idx)}
                    multi={multi}
                    onToggle={() => toggleItem(idx)}
                  />
                ))}
              </div>
            </div>
          )}

          <div className="capture-footer">
            <label className="checkbox-inline">
              <input
                type="checkbox"
                checked={autoSave}
                onChange={(event) => setAutoSave(event.target.checked)}
              />
              <span>Tự động tải về máy khi hoàn tất</span>
            </label>
            <div className="capture-cta-group">
              {captureError && (
                <p className="inline-error" role="alert">
                  {captureError}
                </p>
              )}
              <button
                type="button"
                className="btn btn-primary btn-lg"
                disabled={disableDownload}
                onClick={() => void handleDownloadNow()}
              >
                {submitting ? "Đang bắt đầu..." : "Tải ngay"}
              </button>
            </div>
          </div>
        </section>
      )}

      {currentJob && (
        <section ref={jobPanelRef} className="jobs-section">
          <div className="section-heading-row">
            <h2>Trạng thái tải</h2>
            <Link href="/" className="btn btn-ghost btn-sm">
              Xem tất cả ↗
            </Link>
          </div>
          <JobCard
            job={currentJob}
            nowMs={nowMs}
            showPlatformAndSource={false}
            showCreatedAt={false}
            showDelete={false}
            onCancel={handleCancelJob}
            onRetry={handleRetryJob}
            onCookieRetry={openCookieRetryForJob}
            onDownloadFile={(target, idx, filename) =>
              triggerTempDownload(
                () => fetchJobFileLink(token, target.id, idx),
                filename,
                downloadCallbacks,
              )
            }
            onCopyFileLink={(target, idx) =>
              copyTempLink(() => fetchJobFileLink(token, target.id, idx), downloadCallbacks)
            }
            onDownloadArchive={(target) =>
              triggerTempDownload(
                () => fetchJobArchiveLink(token, target.id),
                "album.zip",
                downloadCallbacks,
              )
            }
            onCopyArchiveLink={(target) =>
              copyTempLink(() => fetchJobArchiveLink(token, target.id), downloadCallbacks)
            }
          />
        </section>
      )}
    </div>
  );
}
