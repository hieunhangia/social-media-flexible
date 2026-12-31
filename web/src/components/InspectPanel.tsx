import { useEffect, useState } from "react";
import { displayUrl, formatDurationClock, platformLabel } from "../lib/format.ts";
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

export function InspectPanel({ result, busy, onDownload }: InspectPanelProps) {
  const videoOptions = result.video_options ?? [];
  const audioOptions = result.audio_options ?? [];

  const [selectedVideoId, setSelectedVideoId] = useState(
    result.default_video_id || videoOptions[0]?.id || "",
  );
  const [selectedAudioId, setSelectedAudioId] = useState(
    result.default_audio_id || audioOptions[0]?.id || "",
  );

  useEffect(() => {
    setSelectedVideoId(result.default_video_id || result.video_options?.[0]?.id || "");
    setSelectedAudioId(result.default_audio_id || result.audio_options?.[0]?.id || "");
  }, [result]);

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

  return (
    <section className="inspect-panel" aria-label="Chọn chất lượng tải">
      <div className="inspect-header">
        <div className="inspect-meta">
          <div className="inspect-title">{title}</div>
          <div className="inspect-subtitle">{subtitleParts.join(" · ")}</div>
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
            {(Number(result.item_count) || 1) > 1
              ? `Phát hiện album gồm ${Number(result.item_count)} tệp hình ảnh/media.`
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
    </section>
  );
}
