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
    return "—";
  }
  return `${formatBytes(num)}/s`;
}

export function formatRelativeTime(epochMs) {
  const ts = Number(epochMs);
  if (!Number.isFinite(ts) || ts <= 0) {
    return "—";
  }
  const diffSec = Math.floor((Date.now() - ts) / 1000);
  if (diffSec < 5) return "vừa xong";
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
    return "—";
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
    return { text: `Hết hạn sau ${diffSec} giây`, expired: false, urgent };
  }
  const diffMin = Math.ceil(diffSec / 60);
  if (diffMin < 60) {
    return { text: `Hết hạn sau ${diffMin} phút`, expired: false, urgent };
  }
  const hours = Math.floor(diffMin / 60);
  const mins = diffMin % 60;
  const text = mins > 0 ? `Hết hạn sau ${hours}h ${mins}m` : `Hết hạn sau ${hours} giờ`;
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
  if (matchesDomain(normalized, "tiktok.com")) {
    return "tiktok";
  }
  return "unknown";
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

const STATUS_LABELS = Object.freeze({
  queued: "Đang chờ",
  extracting: "Đang phân tích",
  downloading: "Đang tải",
  remuxing: "Đang ghép",
  uploading: "Đang tải lên kho",
  completed: "Hoàn thành",
  failed: "Lỗi",
  canceled: "Đã hủy",
});

export function statusLabel(status) {
  return STATUS_LABELS[status] || String(status || "Không rõ");
}
