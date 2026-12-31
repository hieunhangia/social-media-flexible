import { useState } from "react";
import {
  ACTIVE_STATUSES,
  RETRYABLE_STATUSES,
  displayUrl,
  formatBytes,
  formatExpiryCountdown,
  formatJobError,
  formatRelativeTime,
  formatSpeed,
  friendlyFileType,
  isSafeHttpUrl,
  platformLabel,
  statusLabel,
} from "../lib/format.ts";
import type { ApiJob } from "../types/api.ts";
import { Badge } from "./Badge.tsx";

export interface JobCardProps {
  job: ApiJob;
  nowMs: number;
  showPlatformAndSource?: boolean;
  showCreatedAt?: boolean;
  showDelete?: boolean;
  onCancel: (job: ApiJob) => Promise<void>;
  onRetry: (job: ApiJob) => Promise<void>;
  onDelete?: (job: ApiJob) => Promise<void>;
  onCookieRetry?: (job: ApiJob) => void;
  onDownloadFile: (job: ApiJob, index: number, filename: string) => Promise<void>;
  onCopyFileLink: (job: ApiJob, index: number) => Promise<void>;
  onDownloadArchive: (job: ApiJob) => Promise<void>;
  onCopyArchiveLink: (job: ApiJob) => Promise<void>;
}

export function JobCard({
  job,
  nowMs,
  showPlatformAndSource = true,
  showCreatedAt = true,
  showDelete = true,
  onCancel,
  onRetry,
  onDelete,
  onCookieRetry,
  onDownloadFile,
  onCopyFileLink,
  onDownloadArchive,
  onCopyArchiveLink,
}: JobCardProps) {
  const [busyKeys, setBusyKeys] = useState<ReadonlySet<string>>(() => new Set());

  const runAction = async (key: string, fn: () => Promise<void>) => {
    if (busyKeys.has(key)) return;
    setBusyKeys((prev) => new Set(prev).add(key));
    try {
      await fn();
    } finally {
      setBusyKeys((prev) => {
        const next = new Set(prev);
        next.delete(key);
        return next;
      });
    }
  };

  const status = job.status;
  const pLabel = platformLabel(job.platform);
  const expiry = formatExpiryCountdown(job.expires_at_ms, nowMs);
  const hasTitle = Boolean(job.title?.trim());
  const isActive = ACTIVE_STATUSES.has(status);
  const outputs = job.output_files ?? [];
  const hasLiveOutputs = outputs.length > 0 && !expiry.expired;
  const relTime = showCreatedAt ? formatRelativeTime(job.created_at_ms, nowMs) : "";

  const totalBytes =
    typeof job.total_bytes === "number" && Number.isFinite(job.total_bytes) && job.total_bytes > 0
      ? job.total_bytes
      : null;
  const downloadedBytes = Math.max(0, Number(job.downloaded_bytes) || 0);
  const rawPct = Number(job.progress_percent);
  const clampedPct = Number.isFinite(rawPct) ? Math.min(100, Math.max(0, rawPct)) : 0;
  const isIndeterminate =
    status === "queued" || status === "extracting" || status === "remuxing" || totalBytes === null;

  let progressText = "Đang bắt đầu tải...";
  if (status === "queued") {
    progressText = "Đang trong hàng chờ...";
  } else if (status === "extracting") {
    progressText = "Đang tìm nội dung tải về...";
  } else if (status === "remuxing") {
    progressText = "Đang hoàn thiện tệp...";
  } else if (totalBytes !== null) {
    progressText = `${formatBytes(downloadedBytes)} / ${formatBytes(totalBytes)} (${Math.round(clampedPct)}%)`;
  } else if (downloadedBytes > 0) {
    progressText = `Đã tải ${formatBytes(downloadedBytes)}`;
  }

  const speedText = status === "downloading" ? formatSpeed(job.speed_bps) : "";
  const canRetry = RETRYABLE_STATUSES.has(status) && job.lane === "server";
  const showFooter = Boolean(relTime) || (outputs.length > 0 && Boolean(expiry.text)) || isActive || canRetry || (showDelete && Boolean(onDelete));

  return (
    <article className="job-card" data-job-id={job.id}>
      <div className="job-top">
        <div className="job-title-block">
          <div className="job-title">{hasTitle ? job.title?.trim() : displayUrl(job.source_url)}</div>
          {showPlatformAndSource && isSafeHttpUrl(job.source_url) && (
            <div className="job-meta-line">
              <a
                className="job-url"
                href={job.source_url}
                target="_blank"
                rel="noopener noreferrer"
                title={job.source_url}
              >
                {hasTitle ? displayUrl(job.source_url) : "Mở trang gốc ↗"}
              </a>
            </div>
          )}
        </div>
        <div className="job-badges">
          {showPlatformAndSource && pLabel && (
            <Badge className={`platform-${job.platform}`}>{pLabel}</Badge>
          )}
          <Badge className={`status-${status} has-dot`}>{statusLabel(status)}</Badge>
        </div>
      </div>

      {isActive && (
        <div className="progress-wrap">
          <div className="progress-track">
            <div
              className={isIndeterminate ? "progress-fill indeterminate" : "progress-fill"}
              style={isIndeterminate ? undefined : { width: `${clampedPct}%` }}
            />
          </div>
          <div className="progress-meta">
            <div className="progress-stats">
              <span>{progressText}</span>
              {speedText && <span>{speedText}</span>}
            </div>
          </div>
        </div>
      )}

      {status === "failed" && <div className="job-error">{formatJobError(job)}</div>}

      {hasLiveOutputs ? (
        <div className="job-outputs">
          {outputs.length > 1 && (
            <div className="job-outputs-header">
              <span>{outputs.length} tệp đã sẵn sàng</span>
              <div className="job-output-actions">
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  disabled={busyKeys.has("dl-zip")}
                  onClick={() => void runAction("dl-zip", () => onDownloadArchive(job))}
                >
                  Tải tất cả (.zip)
                </button>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  disabled={busyKeys.has("copy-zip")}
                  onClick={() => void runAction("copy-zip", () => onCopyArchiveLink(job))}
                >
                  Sao chép liên kết
                </button>
              </div>
            </div>
          )}

          {outputs.map((file, idx) => {
            const filename = file.filename || `tep_${idx + 1}`;
            const kindText = friendlyFileType(file.content_type, filename);
            return (
              <div key={`${file.storage_key}-${idx}`} className="job-output-row">
                <div className="job-output-info">
                  <div className="job-output-name">{filename}</div>
                  <div className="job-output-meta">
                    {formatBytes(file.size_bytes)} · {kindText}
                  </div>
                </div>
                <div className="job-output-actions">
                  <button
                    type="button"
                    className="btn btn-primary btn-sm"
                    disabled={busyKeys.has(`dl:${idx}`)}
                    onClick={() => void runAction(`dl:${idx}`, () => onDownloadFile(job, idx, filename))}
                  >
                    Tải về
                  </button>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    disabled={busyKeys.has(`copy:${idx}`)}
                    onClick={() => void runAction(`copy:${idx}`, () => onCopyFileLink(job, idx))}
                  >
                    Sao chép liên kết
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      ) : (
        status === "completed" && (
          <div className="job-expired">
            Tệp này đã hết thời gian lưu và được tự động dọn dẹp.
          </div>
        )
      )}

      {showFooter && (
        <div className="job-footer">
          <div className="job-time">
            {relTime && <span>{relTime}</span>}
            {outputs.length > 0 && expiry.text && (
              <>
                {relTime && <span aria-hidden="true">·</span>}
                <span
                  className={
                    expiry.expired
                      ? "expiry-text expired"
                      : expiry.urgent
                        ? "expiry-text urgent"
                        : "expiry-text"
                  }
                >
                  {expiry.text}
                </span>
              </>
            )}
          </div>
          <div className="job-actions">
            {isActive && (
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                disabled={busyKeys.has("cancel")}
                onClick={() => void runAction("cancel", () => onCancel(job))}
              >
                Hủy
              </button>
            )}
            {canRetry && status === "failed" && job.requires_cookie && onCookieRetry && (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                onClick={() => onCookieRetry(job)}
              >
                Dán cookie
              </button>
            )}
            {canRetry && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                disabled={busyKeys.has("retry")}
                onClick={() => void runAction("retry", () => onRetry(job))}
              >
                Thử lại
              </button>
            )}
            {showDelete && onDelete && (
              <button
                type="button"
                className="btn btn-danger-ghost btn-sm"
                disabled={busyKeys.has("delete")}
                onClick={() => void runAction("delete", () => onDelete(job))}
              >
                Xóa
              </button>
            )}
          </div>
        </div>
      )}
    </article>
  );
}
