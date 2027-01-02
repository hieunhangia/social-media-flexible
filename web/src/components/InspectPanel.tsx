import { useEffect, useState } from "react";
import { displayUrl, formatDurationClock, isSafeHttpUrl, platformLabel } from "../lib/format.ts";
import type { DownloadMode, InspectResult } from "../types/api.ts";

export interface InspectSelection {
  mode: DownloadMode;
  videoFormatId?: string;
  audioFormatId?: string;
}

export interface InspectPanelProps {
  result: InspectResult;
  busy: boolean;
  onDownload: (selection: InspectSelection) => void;
}

function isSafePreviewUrl(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("/api/inspect/thumbnail/")) {
    return trimmed;
  }
  return isSafeHttpUrl(trimmed) ? trimmed : null;
}

export function InspectPanel({ result, busy, onDownload }: InspectPanelProps) {
  const videoOptions = result.video_options ?? [];
  const audioOptions = result.audio_options ?? [];

  const [selectedVideoId, setSelectedVideoId] = useState(
    result.default_video_id || videoOptions[0]?.id || "",
  );
  const [selectedAudioId, setSelectedAudioId] = useState(
    result.default_audio_id || audioOptions[0]?.id || "",
  );
  const [imgStatus, setImgStatus] = useState<"loading" | "loaded" | "error">("loading");
  const [previewOpen, setPreviewOpen] = useState(false);

  const safeThumbUrl = isSafePreviewUrl(result.thumbnail_url);

  useEffect(() => {
    setSelectedVideoId(result.default_video_id || result.video_options?.[0]?.id || "");
    setSelectedAudioId(result.default_audio_id || result.audio_options?.[0]?.id || "");
    setImgStatus("loading");
    setPreviewOpen(false);
  }, [result]);

  useEffect(() => {
    if (!previewOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setPreviewOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [previewOpen]);

  const pLabel = platformLabel(result.platform);
  const title = result.title?.trim() || displayUrl(result.source_url);
  const subtitleParts: string[] = [];
  if (pLabel) subtitleParts.push(pLabel);
  const clock = formatDurationClock(result.duration_seconds);
  if (clock) subtitleParts.push(clock);
  if (videoOptions.length > 0) subtitleParts.push(`${videoOptions.length} chất lượng hình ảnh`);
  if (audioOptions.length > 0) subtitleParts.push(`${audioOptions.length} chất lượng âm thanh`);
  if (result.media_kind === "album" && result.item_count > 1) {
    subtitleParts.push(`${result.item_count} tệp`);
  }

  const hasAnyStream = videoOptions.length > 0 || audioOptions.length > 0;
  const showAlbum =
    result.media_kind === "album" || (!hasAnyStream && result.media_kind === "image");
  const mergeHint =
    videoOptions.length > 0 && audioOptions.length > 0
      ? "Hình + tiếng"
      : videoOptions.length > 0
        ? "Bản đã chọn"
        : "Cần chọn hình";

  const itemCount = Number(result.item_count) || 1;
  const isMultiAlbum = result.media_kind === "album" && itemCount > 1;
  const thumbBadge = isMultiAlbum
    ? `${itemCount} tệp`
    : clock
      ? clock
      : result.media_kind === "image"
        ? "Ảnh"
        : null;

  const showThumb = Boolean(safeThumbUrl) && imgStatus !== "error";

  return (
    <section className="inspect-panel" aria-label="Chọn chất lượng tải">
      <div className="inspect-header">
        {showThumb && safeThumbUrl && (
          <button
            type="button"
            className={
              imgStatus === "loading" ? "inspect-thumb-btn is-loading" : "inspect-thumb-btn"
            }
            aria-label="Xem trước ảnh lớn"
            disabled={imgStatus !== "loaded"}
            onClick={() => {
              if (imgStatus === "loaded") {
                setPreviewOpen(true);
              }
            }}
          >
            <img
              key={safeThumbUrl}
              src={safeThumbUrl}
              alt={title}
              className="inspect-thumb-img"
              loading="eager"
              decoding="async"
              referrerPolicy="no-referrer"
              onLoad={() => setImgStatus("loaded")}
              onError={() => {
                setImgStatus("error");
                setPreviewOpen(false);
              }}
            />
            {imgStatus === "loaded" && thumbBadge && (
              <span className="inspect-thumb-badge">{thumbBadge}</span>
            )}
          </button>
        )}

        <div className="inspect-meta">
          <div className="inspect-title">{title}</div>
          <div className="inspect-subtitle">{subtitleParts.join(" · ")}</div>
          {showThumb && imgStatus === "loaded" && (
            <button
              type="button"
              className="inspect-thumb-hint"
              onClick={() => setPreviewOpen(true)}
            >
              Nhấn ảnh để xem lớn
            </button>
          )}
        </div>
      </div>

      {hasAnyStream && (
        <div className="inspect-picker">
          <div className="inspect-dropdown-col">
            <label htmlFor="select-video" className="inspect-label">
              Chất lượng hình ảnh
            </label>
            <select
              id="select-video"
              className="inspect-select"
              value={videoOptions.length > 0 ? selectedVideoId : ""}
              disabled={busy || videoOptions.length === 0}
              onChange={(event) => setSelectedVideoId(event.target.value)}
            >
              {videoOptions.length > 0 ? (
                videoOptions.map((opt) => (
                  <option key={opt.id} value={opt.id}>
                    {opt.label || opt.id}
                  </option>
                ))
              ) : (
                <option value="">Không có tùy chọn hình ảnh</option>
              )}
            </select>
            <button
              type="button"
              className="btn btn-secondary inspect-sub-btn"
              disabled={busy || videoOptions.length === 0}
              onClick={() =>
                onDownload({
                  mode: "video_only",
                  videoFormatId: selectedVideoId || undefined,
                })
              }
            >
              Tải chỉ video
            </button>
          </div>

          <div className="inspect-dropdown-col">
            <label htmlFor="select-audio" className="inspect-label">
              Chất lượng âm thanh
            </label>
            <select
              id="select-audio"
              className="inspect-select"
              value={audioOptions.length > 0 ? selectedAudioId : ""}
              disabled={busy || audioOptions.length === 0}
              onChange={(event) => setSelectedAudioId(event.target.value)}
            >
              {audioOptions.length > 0 ? (
                audioOptions.map((opt) => (
                  <option key={opt.id} value={opt.id}>
                    {opt.label || opt.id}
                  </option>
                ))
              ) : (
                <option value="">Không có âm thanh riêng</option>
              )}
            </select>
            <button
              type="button"
              className="btn btn-secondary inspect-sub-btn"
              disabled={busy || audioOptions.length === 0}
              onClick={() =>
                onDownload({
                  mode: "audio_only",
                  audioFormatId: selectedAudioId || undefined,
                })
              }
            >
              Tải chỉ âm thanh
            </button>
          </div>

          <div className="inspect-merge-col">
            <button
              type="button"
              className="btn btn-primary inspect-merge-btn"
              disabled={busy || videoOptions.length === 0}
              onClick={() =>
                onDownload({
                  mode: "merged",
                  videoFormatId: selectedVideoId || undefined,
                  audioFormatId: selectedAudioId || undefined,
                })
              }
            >
              <span>Tải xuống</span>
              <span className="inspect-merge-hint">{mergeHint}</span>
            </button>
          </div>
        </div>
      )}

      {showAlbum && (
        <div className="inspect-album-row">
          <p className="inspect-album-text">
            {itemCount > 1
              ? `Phát hiện album gồm ${itemCount} tệp hình ảnh/media.`
              : "Phát hiện nội dung hình ảnh."}
          </p>
          <button
            type="button"
            className="btn btn-primary"
            disabled={busy}
            onClick={() => onDownload({ mode: "auto" })}
          >
            Tải tất cả
          </button>
        </div>
      )}

      {previewOpen && safeThumbUrl && imgStatus === "loaded" && (
        <div
          className="preview-modal-backdrop"
          role="presentation"
          onClick={() => setPreviewOpen(false)}
        >
          <div
            className="preview-modal-card"
            role="dialog"
            aria-modal="true"
            aria-label="Xem trước ảnh"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="preview-modal-bar">
              <div className="preview-modal-meta">
                <div className="preview-modal-title">{title}</div>
                {isMultiAlbum && (
                  <div className="preview-modal-subtitle">
                    {`Ảnh đại diện · ${itemCount} tệp`}
                  </div>
                )}
              </div>
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                onClick={() => setPreviewOpen(false)}
              >
                Đóng
              </button>
            </div>
            <div className="preview-modal-stage">
              <img
                src={safeThumbUrl}
                alt={title}
                className="preview-modal-img"
                referrerPolicy="no-referrer"
              />
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
