import type { ApiJob, JobStatus, Platform } from "../types/api.ts";

export const ACTIVE_STATUSES: ReadonlySet<JobStatus> = new Set([
  "queued",
  "extracting",
  "downloading",
  "remuxing",
]);

export const RETRYABLE_STATUSES: ReadonlySet<JobStatus> = new Set(["failed", "canceled"]);

export function formatBytes(bytes: number | null | undefined): string {
  const num = Number(bytes);
  if (!Number.isFinite(num) || num <= 0) {
    return "0 B";
  }
  const units = ["B", "KB", "MB", "GB"];
  let value = num;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx += 1;
  }
  const formatted =
    unitIdx === 0
      ? Math.round(value).toString()
      : value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2);
  return `${formatted} ${units[unitIdx]}`;
}

export function formatSpeed(bps: number | null | undefined): string {
  const num = Number(bps);
  if (!Number.isFinite(num) || num <= 0) {
    return "";
  }
  return `${formatBytes(num)}/s`;
}

export function formatDurationClock(seconds: number | null | undefined): string {
  const num = Number(seconds);
  if (!Number.isFinite(num) || num <= 0) return "";
  const total = Math.floor(num);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

export function formatRelativeTime(epochMs: number | null | undefined, nowMs = Date.now()): string {
  const ts = Number(epochMs);
  if (!Number.isFinite(ts) || ts <= 0) {
    return "";
  }
  const diffSec = Math.floor((nowMs - ts) / 1000);
  if (diffSec < 10) return "Vừa xong";
  if (diffSec < 60) return `${diffSec} giây trước`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin} phút trước`;
  const diffHour = Math.floor(diffMin / 60);
  if (diffHour < 24) return `${diffHour} giờ trước`;
  const diffDay = Math.floor(diffHour / 24);
  if (diffDay < 30) return `${diffDay} ngày trước`;
  return new Date(ts).toLocaleDateString("vi-VN");
}

export interface ExpiryCountdown {
  text: string;
  expired: boolean;
  urgent: boolean;
}

export function formatExpiryCountdown(
  expiresAtMs: number | null | undefined,
  nowMs = Date.now(),
): ExpiryCountdown {
  const ts = Number(expiresAtMs);
  if (!Number.isFinite(ts) || ts <= 0) {
    return { text: "", expired: false, urgent: false };
  }
  const diffMs = ts - nowMs;
  if (diffMs <= 0) {
    return { text: "Đã hết hạn", expired: true, urgent: false };
  }
  const diffSec = Math.ceil(diffMs / 1000);
  const urgent = diffSec <= 600;
  if (diffSec < 60) {
    return { text: `Tự xóa sau ${diffSec} giây`, expired: false, urgent };
  }
  const diffMin = Math.ceil(diffSec / 60);
  if (diffMin < 60) {
    return { text: `Tự xóa sau ${diffMin} phút`, expired: false, urgent };
  }
  const hours = Math.floor(diffMin / 60);
  const mins = diffMin % 60;
  const text = mins > 0 ? `Tự xóa sau ${hours} giờ ${mins} phút` : `Tự xóa sau ${hours} giờ`;
  return { text, expired: false, urgent };
}

function matchesDomain(host: string, domain: string): boolean {
  return host === domain || host.endsWith(`.${domain}`);
}

export function detectPlatformClient(url: string | null | undefined): Platform {
  if (typeof url !== "string") {
    return "unknown";
  }
  const trimmed = url.trim();
  if (!trimmed) {
    return "unknown";
  }

  const schemeIdx = trimmed.indexOf("://");
  const withoutScheme = schemeIdx >= 0 ? trimmed.slice(schemeIdx + 3) : trimmed;
  const authority = withoutScheme.split(/[/?#\\]/, 1)[0] || "";
  const atIdx = authority.lastIndexOf("@");
  const hostPort = atIdx >= 0 ? authority.slice(atIdx + 1) : authority;
  const host = hostPort.startsWith("[") ? hostPort : hostPort.split(":", 1)[0] || "";
  const normalized = host.replace(/\.+$/, "").toLowerCase();

  if (!normalized) {
    return "unknown";
  }

  if (
    matchesDomain(normalized, "facebook.com") ||
    matchesDomain(normalized, "fb.watch") ||
    matchesDomain(normalized, "fb.com")
  ) {
    return "facebook";
  }
  if (matchesDomain(normalized, "instagram.com") || matchesDomain(normalized, "instagr.am")) {
    return "instagram";
  }
  if (matchesDomain(normalized, "tiktok.com") || matchesDomain(normalized, "tiktokv.com")) {
    return "tiktok";
  }
  if (
    matchesDomain(normalized, "youtube.com") ||
    matchesDomain(normalized, "youtu.be") ||
    matchesDomain(normalized, "youtube-nocookie.com")
  ) {
    return "youtube";
  }
  return "unknown";
}

const PLATFORM_LABELS: Readonly<Record<Platform, string>> = {
  facebook: "Facebook",
  instagram: "Instagram",
  tiktok: "TikTok",
  youtube: "YouTube",
  unknown: "",
};

export function platformLabel(platform: Platform | string | null | undefined): string {
  if (!platform) return "";
  return PLATFORM_LABELS[platform as Platform] || "";
}

export function isSafeHttpUrl(url: unknown): url is string {
  if (typeof url !== "string") {
    return false;
  }
  const trimmed = url.trim();
  if (!trimmed) {
    return false;
  }
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

export function displayUrl(url: string | null | undefined): string {
  if (!isSafeHttpUrl(url)) {
    return typeof url === "string" ? url : "";
  }
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.replace(/^www\./i, "");
    const path = parsed.pathname === "/" ? "" : parsed.pathname;
    return `${host}${path}`;
  } catch {
    return url;
  }
}

const STATUS_LABELS: Readonly<Record<JobStatus, string>> = {
  queued: "Đang chờ",
  extracting: "Đang chuẩn bị",
  downloading: "Đang tải",
  remuxing: "Đang hoàn thiện",
  completed: "Đã xong",
  failed: "Không thành công",
  canceled: "Đã hủy",
};

export function statusLabel(status: JobStatus | string | null | undefined): string {
  if (!status) return "Không rõ";
  return STATUS_LABELS[status as JobStatus] || "Không rõ";
}

export function friendlyFileType(contentType: string | null | undefined, filename = ""): string {
  const mime = typeof contentType === "string" ? contentType.toLowerCase() : "";
  if (mime.startsWith("video/")) return "Video";
  if (mime.startsWith("image/")) return "Hình ảnh";
  if (mime.startsWith("audio/")) return "Âm thanh";
  if (mime.includes("zip") || mime.includes("compressed")) return "Tệp nén";

  const name = typeof filename === "string" ? filename.toLowerCase() : "";
  const dot = name.lastIndexOf(".");
  const ext = dot >= 0 ? name.slice(dot + 1) : "";
  if (["mp4", "mov", "webm", "mkv", "avi", "m4v"].includes(ext)) return "Video";
  if (["jpg", "jpeg", "png", "webp", "gif", "heic", "avif"].includes(ext)) return "Hình ảnh";
  if (["mp3", "m4a", "wav", "aac", "ogg", "flac", "opus"].includes(ext)) return "Âm thanh";
  if (["zip", "rar", "7z"].includes(ext)) return "Tệp nén";
  return "Tệp tin";
}

export function formatJobError(job: Partial<ApiJob> | null | undefined): string {
  if (typeof job?.user_error_message === "string" && job.user_error_message.trim()) {
    return job.user_error_message.trim();
  }
  return "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.";
}

interface ClientErrorShape {
  status?: number;
  code?: string;
  userMessage?: string | null;
}

export function formatClientError(
  err: unknown,
  fallbackMessage = "Đã xảy ra lỗi. Vui lòng thử lại.",
): string {
  if (err && typeof err === "object") {
    const shaped = err as ClientErrorShape;
    if (typeof shaped.userMessage === "string" && shaped.userMessage.trim()) {
      return shaped.userMessage.trim();
    }
    if (shaped.status === 0 || shaped.code === "network_error") {
      return "Không thể kết nối tới máy chủ. Vui lòng kiểm tra mạng và thử lại.";
    }
    if (shaped.status === 401) {
      return "Phiên đăng nhập đã hết hạn. Vui lòng đăng nhập lại.";
    }
    if (shaped.status === 403) {
      return "Không có quyền truy cập.";
    }
    if (shaped.status === 404) {
      return "Không tìm thấy nội dung hoặc tác vụ yêu cầu.";
    }
    if (shaped.status === 410) {
      return "Tệp này đã hết thời gian lưu và được dọn dẹp.";
    }
    if (shaped.status === 413) {
      return "Yêu cầu gửi lên quá lớn. Vui lòng chọn ít mục hơn rồi thử lại.";
    }
    if (shaped.status === 429) {
      return "Bạn thao tác hơi nhanh. Vui lòng đợi một lát rồi thử lại.";
    }
    if (shaped.status === 502 || shaped.status === 503 || shaped.status === 504) {
      return "Máy chủ đang quá tải hoặc gặp sự cố tạm thời. Vui lòng thử lại sau ít phút.";
    }
    if (typeof shaped.status === "number" && shaped.status >= 500) {
      return "Máy chủ đang gặp sự cố. Vui lòng thử lại sau.";
    }
  }
  return fallbackMessage;
}
