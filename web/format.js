export function formatBytes(bytes) {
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

export function formatSpeed(bps) {
  const num = Number(bps);
  if (!Number.isFinite(num) || num <= 0) {
    return "";
  }
  return `${formatBytes(num)}/s`;
}

export function formatRelativeTime(epochMs) {
  const ts = Number(epochMs);
  if (!Number.isFinite(ts) || ts <= 0) {
    return "";
  }
  const diffSec = Math.floor((Date.now() - ts) / 1000);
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

export function formatDurationSeconds(seconds) {
  const num = Number(seconds);
  if (!Number.isFinite(num) || num <= 0) {
    return "";
  }
  const total = Math.floor(num);
  if (total < 60) return `${total} giây`;
  if (total % 3600 === 0) return `${total / 3600} giờ`;
  if (total < 3600) {
    const mins = Math.floor(total / 60);
    return `${mins} phút`;
  }
  const hours = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  return mins > 0 ? `${hours} giờ ${mins} phút` : `${hours} giờ`;
}

export function formatExpiryCountdown(expiresAtMs) {
  const ts = Number(expiresAtMs);
  if (!Number.isFinite(ts) || ts <= 0) {
    return { text: "", expired: false, urgent: false };
  }
  const diffMs = ts - Date.now();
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

function matchesDomain(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

export function detectPlatformClient(url) {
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

const PLATFORM_LABELS = Object.freeze({
  facebook: "Facebook",
  instagram: "Instagram",
  tiktok: "TikTok",
  youtube: "YouTube",
});

export function platformLabel(platform) {
  return PLATFORM_LABELS[platform] || "";
}

export function isSafeHttpUrl(url) {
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

export function displayUrl(url) {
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

const STATUS_LABELS = Object.freeze({
  queued: "Đang chờ",
  extracting: "Đang chuẩn bị",
  downloading: "Đang tải",
  remuxing: "Đang hoàn thiện",
  completed: "Đã xong",
  failed: "Không thành công",
  canceled: "Đã hủy",
});

export function statusLabel(status) {
  return STATUS_LABELS[status] || "Không rõ";
}

export function friendlyFileType(contentType, filename = "") {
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

export function friendlyErrorMessage(rawMessage) {
  if (typeof rawMessage !== "string" || !rawMessage.trim()) {
    return "Không thể tải nội dung này. Vui lòng thử lại.";
  }
  const lower = rawMessage.toLowerCase();

  if (
    lower.includes("not a bot") ||
    lower.includes("confirm you're not a bot") ||
    lower.includes("confirm you’re not a bot") ||
    lower.includes("po token") ||
    lower.includes("sabr")
  ) {
    return "YouTube đang chặn IP máy chủ (yêu cầu xác minh không phải bot). Hãy cấu hình PO Token hoặc cookies YouTube trên máy chủ, hoặc tải trực tiếp bằng ứng dụng trên máy.";
  }
  if (
    lower.includes("tiktok") &&
    (lower.includes("ip address is blocked") || lower.includes("10204"))
  ) {
    return "TikTok đang chặn IP hoặc giới hạn vùng máy chủ với video này. Hãy cấu hình Proxy trên máy chủ hoặc tải trực tiếp bằng ứng dụng trên máy.";
  }
  if (lower.includes("private") || lower.includes("login") || lower.includes("cookie") || lower.includes("sign in") || lower.includes("authentication")) {
    return "Nội dung này đang ở chế độ riêng tư hoặc yêu cầu đăng nhập nên chưa thể tải.";
  }
  if (lower.includes("not found") || lower.includes("404") || lower.includes("deleted") || lower.includes("removed") || lower.includes("unavailable")) {
    return "Không tìm thấy nội dung. Có thể bài viết đã bị xóa hoặc đường dẫn không còn tồn tại.";
  }
  if (lower.includes("unsupported") || lower.includes("invalid url") || lower.includes("bad url")) {
    return "Đường dẫn này chưa được hỗ trợ. Hãy thử đường dẫn khác.";
  }
  if (lower.includes("403") || lower.includes("forbidden") || lower.includes("blocked") || lower.includes("captcha")) {
    return "Trang nguồn tạm thời từ chối yêu cầu. Vui lòng thử lại sau ít phút.";
  }
  if (lower.includes("429") || lower.includes("rate limit") || lower.includes("too many requests")) {
    return "Bạn thao tác hơi nhanh. Vui lòng đợi một lát rồi thử lại.";
  }
  if (lower.includes("timeout") || lower.includes("timed out") || lower.includes("network") || lower.includes("connection") || lower.includes("dns")) {
    return "Kết nối tạm thời gián đoạn. Vui lòng thử lại sau ít phút.";
  }
  if (lower.includes("too large") || lower.includes("size limit") || lower.includes("quota") || lower.includes("space") || lower.includes("storage")) {
    return "Dung lượng tệp vượt quá giới hạn lưu trữ tạm. Vui lòng xóa bớt mục cũ hoặc chọn nội dung nhỏ hơn.";
  }
  if (lower.includes("canceled") || lower.includes("cancelled")) {
    return "Đã hủy tải xuống.";
  }
  return "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.";
}
