export const DEFAULT_CONFIG = Object.freeze({
  serverUrl: "",
  apiToken: "",
  includeCookiesForPrivate: true,
  autoDownloadToDevice: false,
});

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

export function isHttpUrl(url) {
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

export function normalizeServerUrl(raw) {
  if (typeof raw !== "string" || !raw.trim()) {
    throw new Error("Server URL không được để trống.");
  }
  let parsed;
  try {
    parsed = new URL(raw.trim());
  } catch {
    throw new Error("Server URL không hợp lệ.");
  }
  if (parsed.username || parsed.password) {
    throw new Error("Server URL không được chứa thông tin đăng nhập.");
  }
  if (parsed.protocol !== "https:" || !parsed.hostname) {
    throw new Error("Chỉ chấp nhận VPS Server URL dùng giao thức https://.");
  }
  return parsed.origin.replace(/\/+$/, "");
}

function matchesDomain(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

export function detectPlatform(url) {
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

export function cookieDomainsForUrl(url) {
  switch (detectPlatform(url)) {
    case "facebook":
      return ["facebook.com"];
    case "instagram":
      return ["instagram.com"];
    case "tiktok":
      return ["tiktok.com", "tiktokcdn.com"];
    default:
      return [];
  }
}

export function toBackendCookieItems(browserCookies) {
  if (!Array.isArray(browserCookies)) {
    return [];
  }
  const deduped = new Map();
  for (const c of browserCookies) {
    if (!c || typeof c !== "object") {
      continue;
    }
    const domain = typeof c.domain === "string" ? c.domain.trim() : "";
    const name = typeof c.name === "string" ? c.name.trim() : "";
    if (!domain || !name) {
      continue;
    }
    const path = typeof c.path === "string" && c.path.length > 0 ? c.path : "/";
    const value = typeof c.value === "string" ? c.value : String(c.value ?? "");
    const secure = Boolean(c.secure);
    const expires = Number.isFinite(c.expirationDate)
      ? Math.max(0, Math.floor(c.expirationDate))
      : 0;
    const http_only = Boolean(c.httpOnly);

    const key = `${domain}\0${path}\0${name}`;
    deduped.set(key, {
      domain,
      name,
      value,
      path,
      secure,
      expires,
      http_only,
    });
  }
  return Array.from(deduped.values());
}

export function buildDirectImagePayload(sourceUrl, mediaUrl, mediaKind, title) {
  if (!isHttpUrl(sourceUrl)) {
    throw new Error("sourceUrl phải là URL http:// hoặc https:// hợp lệ.");
  }
  if (!isHttpUrl(mediaUrl)) {
    throw new Error("mediaUrl phải là URL http:// hoặc https:// hợp lệ.");
  }
  const normalizedKind = typeof mediaKind === "string" && mediaKind.trim()
    ? mediaKind.trim()
    : "image";
  const normalizedTitle =
    typeof title === "string" && title.trim().length > 0 ? title.trim() : null;

  return {
    source_url: sourceUrl,
    title: normalizedTitle,
    direct_items: [
      {
        url: mediaUrl,
        audio_url: null,
        filename_hint: null,
        media_kind: normalizedKind,
        headers: {
          Referer: sourceUrl,
        },
      },
    ],
  };
}

export function sanitizeDownloadFilename(raw, fallback = "media") {
  if (typeof raw !== "string") {
    return fallback;
  }
  const parts = raw.split(/[\\/]/);
  let name = parts[parts.length - 1] || "";
  // eslint-disable-next-line no-control-regex
  name = name.replace(/[\u0000-\u001f\u007f<>:"/\\|?*]/g, "");
  name = name.trim().replace(/^\.+/, "").trim();
  name = name.replace(/\s+/g, "_").replace(/^\.+/, "").slice(0, 120);
  return name || fallback;
}

export function buildServerDownloadTarget(serverUrl, job) {
  try {
    normalizeServerUrl(serverUrl);
  } catch {
    return null;
  }
  const jobId =
    job && job.id !== undefined && job.id !== null ? String(job.id).trim() : "";
  const outputFiles = Array.isArray(job?.output_files) ? job.output_files : [];
  if (!jobId || outputFiles.length === 0) {
    return null;
  }
  if (Number.isFinite(job?.expires_at_ms) && Date.now() >= job.expires_at_ms) {
    return null;
  }

  const encodedId = encodeURIComponent(jobId);

  if (outputFiles.length === 1) {
    return {
      linkPath: `/api/jobs/${encodedId}/files/0/link`,
      filename: sanitizeDownloadFilename(outputFiles[0]?.filename || "media", "media"),
    };
  }

  const stem = sanitizeDownloadFilename(job.title || "album", "album");
  const filename = stem.toLowerCase().endsWith(".zip") ? stem : `${stem}.zip`;
  return {
    linkPath: `/api/jobs/${encodedId}/archive/link`,
    filename,
  };
}

export function resolveDownloadUrl(serverUrl, rawUrl) {
  let normalizedServerUrl;
  try {
    normalizedServerUrl = normalizeServerUrl(serverUrl);
  } catch {
    return null;
  }
  if (typeof rawUrl !== "string" || !rawUrl.trim()) {
    return null;
  }
  try {
    const parsed = new URL(rawUrl.trim(), `${normalizedServerUrl}/`);
    if (parsed.protocol !== "https:") {
      return null;
    }
    return parsed.toString();
  } catch {
    return null;
  }
}

export function statusLabel(status) {
  return STATUS_LABELS[status] || String(status || "Không rõ");
}
