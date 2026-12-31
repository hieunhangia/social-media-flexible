export const WEB_APP_ORIGIN = "https://social-media-flexible.hieunhangia.dpdns.org";
export const CAPTURE_ROUTE_PATH = "/capture";
export const CAPTURE_BASE_URL = `${WEB_APP_ORIGIN}${CAPTURE_ROUTE_PATH}`;
export const DESKTOP_CODE_PREFIX = "smf1:";
export const MAX_REDIRECT_ITEMS = 50;

const MAX_TITLE_CHARS = 300;
const ALLOWED_MEDIA_KINDS = new Set(["video", "audio", "image"]);
const ALLOWED_DELIVERIES = new Set(["direct_http", "manifest_ffmpeg"]);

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

export function isOwnAppUrl(url) {
  if (typeof url !== "string" || !url.trim()) {
    return false;
  }
  try {
    return new URL(url.trim()).origin === WEB_APP_ORIGIN;
  } catch {
    return false;
  }
}

export function isAllowedRedirectUrl(url) {
  return isOwnAppUrl(url);
}

function extractNormalizedHost(url) {
  if (typeof url !== "string") {
    return "";
  }
  const trimmed = url.trim();
  if (!trimmed) {
    return "";
  }
  const schemeIdx = trimmed.indexOf("://");
  const withoutScheme = schemeIdx >= 0 ? trimmed.slice(schemeIdx + 3) : trimmed;
  const authority = withoutScheme.split(/[/?#\\]/, 1)[0] || "";
  const atIdx = authority.lastIndexOf("@");
  const hostPort = atIdx >= 0 ? authority.slice(atIdx + 1) : authority;
  const host = hostPort.startsWith("[") ? hostPort : hostPort.split(":", 1)[0] || "";
  return host.replace(/\.+$/, "").toLowerCase();
}

function matchesDomain(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

export function detectPlatform(url) {
  const normalized = extractNormalizedHost(url);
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
  return "unknown";
}

export function isYoutubeUrl(url) {
  const normalized = extractNormalizedHost(url);
  if (!normalized) {
    return false;
  }
  return matchesDomain(normalized, "youtube.com") || matchesDomain(normalized, "youtu.be");
}

export function computeRouteKey(url) {
  try {
    const parsed = new URL(url);
    const idParts = [];
    for (const key of ["v", "fbid", "story_fbid", "list"]) {
      const val = parsed.searchParams.get(key);
      if (val) {
        idParts.push(`${key}=${val}`);
      }
    }
    return `${parsed.origin}${parsed.pathname}${idParts.length ? `?${idParts.join("&")}` : ""}`;
  } catch {
    return String(url || "");
  }
}

export function formatBytesCompact(bytes) {
  const num = Number(bytes);
  if (!Number.isFinite(num) || num <= 0) {
    return "";
  }
  const units = ["B", "KB", "MB", "GB"];
  let value = num;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const decimals = idx === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${value.toFixed(decimals)} ${units[idx]}`;
}

export function encodeBase64Url(text) {
  const encoder = new TextEncoder();
  const bytes = encoder.encode(String(text ?? ""));
  let binary = "";
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

export function decodeBase64Url(encoded) {
  if (typeof encoded !== "string" || !encoded) {
    throw new Error("Base64URL payload rỗng.");
  }
  if (!/^[A-Za-z0-9\-_]+$/.test(encoded)) {
    throw new Error("Base64URL payload chứa ký tự không hợp lệ.");
  }
  const padded = encoded.replace(/-/g, "+").replace(/_/g, "/");
  const mod = padded.length % 4;
  if (mod === 1) {
    throw new Error("Base64URL payload có độ dài không hợp lệ.");
  }
  const base64 = mod === 0 ? padded : padded + "=".repeat(4 - mod);
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

function toNonNegInt(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : 0;
}

function normalizeOptionalString(value, maxLen = 200) {
  if (typeof value !== "string") {
    return null;
  }
  const trimmed = value.trim();
  if (!trimmed) {
    return null;
  }
  return trimmed.slice(0, maxLen);
}

function inferDeliveryFromItem(item) {
  if (typeof item.delivery === "string" && ALLOWED_DELIVERIES.has(item.delivery)) {
    return item.delivery;
  }
  const clean = item.url.split(/[?#]/, 1)[0].toLowerCase();
  if (clean.endsWith(".m3u8") || clean.endsWith(".mpd")) {
    return "manifest_ffmpeg";
  }
  return "direct_http";
}

export function buildCapturePayload({ sourceUrl, title = null, items = [] } = {}) {
  if (!isHttpUrl(sourceUrl)) {
    throw new Error("sourceUrl phải là URL http:// hoặc https:// hợp lệ.");
  }
  const normalizedSource = sourceUrl.trim();
  const normalizedTitle = normalizeOptionalString(title, MAX_TITLE_CHARS);
  const platform = detectPlatform(normalizedSource);

  const normalizedItems = [];
  if (Array.isArray(items)) {
    for (const raw of items) {
      if (normalizedItems.length >= MAX_REDIRECT_ITEMS) {
        break;
      }
      if (!raw || typeof raw !== "object" || !isHttpUrl(raw.url)) {
        continue;
      }
      const mediaKind =
        typeof raw.media_kind === "string" && ALLOWED_MEDIA_KINDS.has(raw.media_kind)
          ? raw.media_kind
          : "video";
      const audioUrl = raw.audio_url && isHttpUrl(raw.audio_url) ? raw.audio_url.trim() : null;
      const delivery = inferDeliveryFromItem({ ...raw, url: raw.url.trim() });
      const mimeType = normalizeOptionalString(raw.mime_type, 100);
      const sizeBytes = toNonNegInt(raw.size_bytes);
      const width = toNonNegInt(raw.width);
      const height = toNonNegInt(raw.height);
      const filenameHint = normalizeOptionalString(raw.filename_hint, 180);
      const referer = raw.referer && isHttpUrl(raw.referer) ? raw.referer.trim() : null;
      const origin = raw.origin && isHttpUrl(raw.origin) ? raw.origin.trim() : null;
      const label =
        normalizeOptionalString(raw.label, 100) ||
        (mediaKind === "video"
          ? `${height > 0 ? `${height}p` : delivery === "manifest_ffmpeg" ? "Stream" : "Video"}${audioUrl ? " HD+AUDIO" : ""}`
          : mediaKind === "audio"
            ? "Audio"
            : width > 0 && height > 0
              ? `${width}×${height}`
              : "Image");

      normalizedItems.push({
        url: raw.url.trim(),
        audio_url: audioUrl,
        media_kind: mediaKind,
        delivery,
        mime_type: mimeType,
        size_bytes: sizeBytes,
        width,
        height,
        label,
        filename_hint: filenameHint,
        referer,
        origin,
      });
    }
  }

  return {
    source_url: normalizedSource,
    title: normalizedTitle,
    platform,
    items: normalizedItems,
  };
}

export function buildCaptureRedirectUrl({ sourceUrl, title = null, items = [] } = {}) {
  const payload = buildCapturePayload({ sourceUrl, title, items });
  const encoded = encodeBase64Url(JSON.stringify(payload));
  return `${CAPTURE_BASE_URL}#payload=${encoded}`;
}

export function buildDesktopCaptureCode({ sourceUrl, title = null, items = [] } = {}) {
  const payload = buildCapturePayload({ sourceUrl, title, items });
  const encoded = encodeBase64Url(JSON.stringify(payload));
  return `${DESKTOP_CODE_PREFIX}${encoded}`;
}

export async function copyTextToClipboard(text) {
  const value = String(text ?? "");
  if (!value) {
    return false;
  }
  if (globalThis.navigator?.clipboard?.writeText) {
    try {
      await globalThis.navigator.clipboard.writeText(value);
      return true;
    } catch {
      // Fallback for non-secure contexts or blocked Permissions-Policy.
    }
  }
  if (typeof document === "undefined" || !document.createElement || !document.execCommand) {
    return false;
  }
  const textarea = document.createElement("textarea");
  textarea.value = value;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.top = "-9999px";
  textarea.style.left = "-9999px";
  textarea.style.opacity = "0";
  const parent = document.body || document.documentElement;
  parent.appendChild(textarea);
  textarea.select();
  textarea.setSelectionRange(0, value.length);
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  } finally {
    textarea.remove();
  }
  return ok;
}
