export type Platform = "facebook" | "instagram" | "tiktok" | "youtube" | "unknown";

export type MediaKind = "image" | "video" | "album" | "audio" | "unknown";

export type JobLane = "direct" | "server";

export type JobStatus =
  | "queued"
  | "extracting"
  | "downloading"
  | "remuxing"
  | "completed"
  | "failed"
  | "canceled";

export type TrackDelivery = "direct_http" | "manifest_ffmpeg";

export type DownloadMode = "auto" | "merged" | "video_only" | "audio_only";

export interface StoredFile {
  storage_key: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  crc32: number | null;
}

export interface ApiJob {
  id: string;
  source_url: string;
  platform: Platform;
  lane: JobLane;
  media_kind: MediaKind;
  title: string | null;
  status: JobStatus;
  progress_percent: number;
  downloaded_bytes: number;
  total_bytes: number | null;
  speed_bps: number;
  output_files: StoredFile[];
  expires_at_ms: number | null;
  error_message: string | null;
  created_at_ms: number;
  updated_at_ms: number;
  error_code: string | null;
  user_error_message: string | null;
  requires_cookie: boolean;
}

export interface FormatOption {
  id: string;
  label: string;
  ext: string;
  height: number | null;
  width: number | null;
  fps: number | null;
  vcodec: string | null;
  acodec: string | null;
  tbr_kbps: number | null;
  abr_kbps: number | null;
  filesize_bytes: number | null;
  has_video: boolean;
  has_audio: boolean;
  protocol: string | null;
  note: string | null;
  language: string | null;
  is_direct_fallback: boolean;
}

export interface InspectResult {
  source_url: string;
  platform: Platform;
  media_kind: MediaKind;
  title: string | null;
  duration_seconds: number | null;
  thumbnail_url: string | null;
  video_options: FormatOption[];
  audio_options: FormatOption[];
  default_video_id: string | null;
  default_audio_id: string | null;
  item_count: number;
}

export interface DownloadLinkResponse {
  url: string;
  filename: string;
  content_type: string;
  size_bytes: number;
  expires_at_ms: number;
  expires_in_seconds: number;
}

export interface ApiErrorBody {
  code: string;
  detail_code?: string;
  message: string;
  user_message?: string;
  requires_cookie?: boolean;
}

export interface ApiErrorResponse {
  error: ApiErrorBody;
}

export interface VerifyAuthResponse {
  ok: boolean;
}

export interface DeleteJobResponse {
  deleted: boolean;
  id: string;
}

export type WsEvent =
  | { type: "job_updated"; job: ApiJob }
  | { type: "job_deleted"; id: string }
  | { type: "job_not_found"; id: string };

export type WsClientMessage =
  | { type: "subscribe"; ids: string[] }
  | { type: "unsubscribe"; ids: string[] };

export interface DirectMediaItem {
  url: string;
  audio_url: string | null;
  filename_hint: string | null;
  media_kind: "video" | "audio" | "image";
  delivery: TrackDelivery;
  headers: Record<string, string>;
}

export interface CreateJobPayload {
  source_url: string;
  title?: string;
  direct_items?: DirectMediaItem[];
  cookie_code?: string;
  video_format_id?: string;
  audio_format_id?: string;
  download_mode?: DownloadMode;
}

export interface CaptureItem {
  url: string;
  audio_url: string | null;
  media_kind: "video" | "audio" | "image";
  delivery: TrackDelivery;
  mime_type: string | null;
  size_bytes: number;
  width: number;
  height: number;
  label: string;
  filename_hint: string | null;
  referer: string | null;
  origin: string | null;
}

export interface CapturePayload {
  source_url: string;
  title: string | null;
  platform: Platform;
  items: CaptureItem[];
}
