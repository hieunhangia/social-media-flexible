import { detectPlatformClient, isSafeHttpUrl } from "./format.js";

const ALLOWED_MEDIA_KINDS = new Set(["video", "audio", "image"]);
const ALLOWED_DELIVERIES = new Set(["direct_http", "manifest_ffmpeg"]);
const MAX_PAYLOAD_ITEMS = 50;

export function decodeBase64Url(encoded) {
  if (typeof encoded !== "string" || !encoded) {
    throw new Error("Thiếu thông tin nội dung cần tải.");
  }
  if (!/^[A-Za-z0-9\-_]+$/.test(encoded)) {
    throw new Error("Liên kết không hợp lệ. Vui lòng mở lại từ trình duyệt.");
  }
  const padded = encoded.replace(/-/g, "+").replace(/_/g, "/");
  const mod = padded.length % 4;
  if (mod === 1) {
    throw new Error("Liên kết không hợp lệ. Vui lòng mở lại từ trình duyệt.");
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

export function extractHostname(url) {
  if (!isSafeHttpUrl(url)) {
    return "";
  }
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return "";
  }
}

function inferDelivery(url, rawDelivery) {
  const clean = url.split(/[?#]/, 1)[0].toLowerCase();
  if (clean.endsWith(".m3u8") || clean.endsWith(".mpd")) {
    return "manifest_ffmpeg";
  }
  if (typeof rawDelivery === "string" && ALLOWED_DELIVERIES.has(rawDelivery)) {
    return rawDelivery;
  }
  return "direct_http";
}

function sanitizeItem(raw) {
  if (!raw || typeof raw !== "object" || !isSafeHttpUrl(raw.url)) {
    return null;
  }
  const url = raw.url.trim();
  const audioUrl = raw.audio_url && isSafeHttpUrl(raw.audio_url) ? raw.audio_url.trim() : null;
  const mediaKind =
    typeof raw.media_kind === "string" && ALLOWED_MEDIA_KINDS.has(raw.media_kind)
      ? raw.media_kind
      : "video";
  const delivery = inferDelivery(url, raw.delivery);
  const mimeType = normalizeOptionalString(raw.mime_type, 100);
  const sizeBytes = toNonNegInt(raw.size_bytes);
  const width = toNonNegInt(raw.width);
  const height = toNonNegInt(raw.height);
  const filenameHint = normalizeOptionalString(raw.filename_hint, 180);
  const referer = raw.referer && isSafeHttpUrl(raw.referer) ? raw.referer.trim() : null;
  const origin = raw.origin && isSafeHttpUrl(raw.origin) ? raw.origin.trim() : null;
  const label =
    normalizeOptionalString(raw.label, 100) ||
    (mediaKind === "video"
      ? height > 0
        ? `Video ${height}p`
        : "Video"
      : mediaKind === "audio"
        ? "Âm thanh"
        : "Hình ảnh");

  return {
    url,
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
  };
}

export function decodeCaptureHash(hash) {
  const rawHash = typeof hash === "string" ? hash.trim() : "";
  if (!rawHash || rawHash === "#") {
    return {
      ok: false,
      error: "Không tìm thấy nội dung cần tải. Vui lòng mở lại từ trình duyệt của bạn.",
    };
  }
  const stripped = rawHash.startsWith("#") ? rawHash.slice(1) : rawHash;
  const params = new URLSearchParams(stripped);
  const encoded = params.get("payload");
  if (!encoded) {
    return {
      ok: false,
      error: "Liên kết không có thông tin nội dung. Vui lòng mở lại từ trình duyệt.",
    };
  }

  let jsonText;
  try {
    jsonText = decodeBase64Url(encoded);
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : "Không thể đọc thông tin nội dung.",
    };
  }

  let raw;
  try {
    raw = JSON.parse(jsonText);
  } catch {
    return {
      ok: false,
      error: "Liên kết không hợp lệ hoặc đã bị hỏng. Vui lòng thử lại.",
    };
  }

  if (!raw || typeof raw !== "object" || !isSafeHttpUrl(raw.source_url)) {
    return {
      ok: false,
      error: "Đường dẫn trang nguồn không hợp lệ. Vui lòng thử lại.",
    };
  }

  const sourceUrl = raw.source_url.trim();
  const title = normalizeOptionalString(raw.title, 300);
  // Always recompute platform from source_url (never trust raw platform string for CSS classes).
  const platform = detectPlatformClient(sourceUrl);

  const items = [];
  if (Array.isArray(raw.items)) {
    for (let i = 0; i < raw.items.length && items.length < MAX_PAYLOAD_ITEMS; i += 1) {
      const sanitized = sanitizeItem(raw.items[i]);
      if (sanitized) {
        items.push(sanitized);
      }
    }
  }

  return {
    ok: true,
    payload: {
      source_url: sourceUrl,
      title,
      platform,
      items,
    },
  };
}

function extFromUrl(url) {
  try {
    const path = new URL(url).pathname;
    const last = path.split("/").pop() || "";
    const dot = last.lastIndexOf(".");
    if (dot <= 0 || dot === last.length - 1) {
      return "";
    }
    return last.slice(dot + 1).toUpperCase();
  } catch {
    return "";
  }
}

export function inferMediaFormat(item) {
  if (!item || typeof item !== "object") {
    return "Tệp tin";
  }
  if (item.delivery === "manifest_ffmpeg" || item.audio_url) {
    return "Video MP4";
  }
  const primaryExt =
    (item.filename_hint && extFromUrl(`https://x/${item.filename_hint}`)) || extFromUrl(item.url);
  if (item.media_kind === "image") {
    return primaryExt && primaryExt.length <= 5 ? `Hình ảnh ${primaryExt}` : "Hình ảnh";
  }
  if (item.media_kind === "audio") {
    return primaryExt && primaryExt.length <= 5 ? `Âm thanh ${primaryExt}` : "Âm thanh";
  }
  if (primaryExt && primaryExt.length <= 5) {
    return `Video ${primaryExt}`;
  }
  if (item.mime_type && item.mime_type.includes("/")) {
    const sub = item.mime_type.split("/", 2)[1].toLowerCase();
    if (sub === "mpeg") return "Âm thanh MP3";
    if (sub === "quicktime") return "Video MOV";
    if (sub === "x-matroska") return "Video MKV";
    const clean = sub.replace(/^x-/, "").toUpperCase();
    return clean.length <= 5 ? `Video ${clean}` : "Video";
  }
  return "Video";
}

export function summarizeCaptureMedia(payload) {
  const items = Array.isArray(payload?.items) ? payload.items : [];
  const sourceHost = extractHostname(payload?.source_url || "");
  if (items.length === 0) {
    return {
      lane: "server",
      laneLabel: "Tự động lấy từ đường dẫn",
      kindLabel: "Tự động nhận diện",
      itemCount: 0,
      totalKnownBytes: 0,
      hasManifest: false,
      hasDashAudio: false,
      sourceHost,
    };
  }

  let hasManifest = false;
  let hasDashAudio = false;
  let totalKnownBytes = 0;
  let imageCount = 0;
  let videoCount = 0;
  let audioCount = 0;

  for (const item of items) {
    if (item.delivery === "manifest_ffmpeg") hasManifest = true;
    if (item.audio_url) hasDashAudio = true;
    if (Number(item.size_bytes) > 0) totalKnownBytes += Number(item.size_bytes);
    if (item.media_kind === "image") imageCount += 1;
    else if (item.media_kind === "audio") audioCount += 1;
    else videoCount += 1;
  }

  const laneLabel = "Sẵn sàng tải về";

  let kindLabel;
  if (items.length > 1) {
    if (imageCount === items.length) kindLabel = `Album ${items.length} ảnh`;
    else kindLabel = `${items.length} mục`;
  } else if (videoCount === 1) {
    kindLabel = "Video";
  } else if (audioCount === 1) {
    kindLabel = "Âm thanh";
  } else {
    kindLabel = "Hình ảnh";
  }

  return {
    lane: "direct",
    laneLabel,
    kindLabel,
    itemCount: items.length,
    totalKnownBytes,
    hasManifest,
    hasDashAudio,
    sourceHost,
  };
}

export function buildCreateJobBody(payload, { titleOverride, selectedIndices } = {}) {
  if (!payload || !isSafeHttpUrl(payload.source_url)) {
    throw new Error("Thông tin đường dẫn không hợp lệ.");
  }

  const titleCandidate = titleOverride !== undefined ? titleOverride : payload.title;
  const title = normalizeOptionalString(titleCandidate, 300);

  const items = Array.isArray(payload.items) ? payload.items : [];
  if (items.length === 0) {
    return {
      source_url: payload.source_url,
      ...(title ? { title } : {}),
    };
  }

  const indices = Array.isArray(selectedIndices)
    ? selectedIndices.filter((i) => Number.isInteger(i) && i >= 0 && i < items.length)
    : items.map((_, idx) => idx);

  if (indices.length === 0) {
    throw new Error("Vui lòng chọn ít nhất một mục để tải.");
  }

  const direct_items = indices.map((idx) => {
    const item = items[idx];
    const headers = {};
    const referer = item.referer && isSafeHttpUrl(item.referer) ? item.referer : payload.source_url;
    headers.Referer = referer;
    if (item.origin && isSafeHttpUrl(item.origin)) {
      headers.Origin = item.origin;
    }

    return {
      url: item.url,
      audio_url: item.audio_url || null,
      filename_hint: item.filename_hint || null,
      media_kind: item.media_kind,
      delivery: item.delivery || "direct_http",
      headers,
    };
  });

  return {
    source_url: payload.source_url,
    ...(title ? { title } : {}),
    direct_items,
  };
}
