import { detectPlatformClient, isSafeHttpUrl } from "./format.js";

const ALLOWED_MEDIA_KINDS = new Set(["video", "audio", "image"]);
const ALLOWED_DELIVERIES = new Set(["direct_http", "manifest_ffmpeg"]);
const MAX_PAYLOAD_ITEMS = 50;

export function decodeBase64Url(encoded) {
  if (typeof encoded !== "string" || !encoded) {
    throw new Error("Thiếu dữ liệu payload.");
  }
  if (!/^[A-Za-z0-9\-_]+$/.test(encoded)) {
    throw new Error("Dữ liệu payload chứa ký tự không hợp lệ.");
  }
  const padded = encoded.replace(/-/g, "+").replace(/_/g, "/");
  const mod = padded.length % 4;
  if (mod === 1) {
    throw new Error("Độ dài payload không hợp lệ.");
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
      ? `${height > 0 ? `${height}p` : delivery === "manifest_ffmpeg" ? "Stream" : "Video"}${audioUrl ? " HD+AUDIO" : ""}`
      : mediaKind === "audio"
        ? "Audio"
        : width > 0 && height > 0
          ? `${width}×${height}`
          : "Image");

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
    return { ok: false, error: "Không tìm thấy thông tin media trong đường dẫn (/capture#payload=...)." };
  }
  const stripped = rawHash.startsWith("#") ? rawHash.slice(1) : rawHash;
  const params = new URLSearchParams(stripped);
  const encoded = params.get("payload");
  if (!encoded) {
    return { ok: false, error: "Đường dẫn thiếu tham số payload." };
  }

  let jsonText;
  try {
    jsonText = decodeBase64Url(encoded);
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : "Không thể giải mã payload." };
  }

  let raw;
  try {
    raw = JSON.parse(jsonText);
  } catch {
    return { ok: false, error: "Payload JSON không hợp lệ." };
  }

  if (!raw || typeof raw !== "object" || !isSafeHttpUrl(raw.source_url)) {
    return { ok: false, error: "source_url trong payload không hợp lệ (chỉ hỗ trợ http/https)." };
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
    return "MEDIA";
  }
  const cleanUrl = (item.url || "").split(/[?#]/, 1)[0].toLowerCase();
  if (item.delivery === "manifest_ffmpeg") {
    if (cleanUrl.endsWith(".mpd") || item.mime_type === "application/dash+xml") {
      return "DASH (.mpd → MP4)";
    }
    return "HLS (.m3u8 → MP4)";
  }
  const primaryExt =
    (item.filename_hint && extFromUrl(`https://x/${item.filename_hint}`)) || extFromUrl(item.url);
  if (item.audio_url) {
    const audioExt = extFromUrl(item.audio_url) || "M4A";
    return `${primaryExt || "MP4"} + ${audioExt} (Remux)`;
  }
  if (primaryExt && primaryExt.length <= 5) {
    return primaryExt;
  }
  if (item.mime_type && item.mime_type.includes("/")) {
    const sub = item.mime_type.split("/", 2)[1].toLowerCase();
    if (sub === "mpeg") return "MP3";
    if (sub === "quicktime") return "MOV";
    if (sub === "x-matroska") return "MKV";
    return sub.replace(/^x-/, "").toUpperCase();
  }
  return item.media_kind === "audio" ? "AUDIO" : item.media_kind === "image" ? "IMAGE" : "VIDEO";
}

export function summarizeCaptureMedia(payload) {
  const items = Array.isArray(payload?.items) ? payload.items : [];
  const sourceHost = extractHostname(payload?.source_url || "");
  if (items.length === 0) {
    return {
      lane: "server",
      laneLabel: "Server (yt-dlp / gallery-dl)",
      kindLabel: "Tự động phân tích từ URL",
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

  const laneLabel = hasManifest
    ? "HLS / DASH (FFmpeg)"
    : hasDashAudio
      ? "Direct + Remux (FFmpeg)"
      : "Direct (Đa luồng 8 kết nối)";

  let kindLabel;
  if (items.length > 1) {
    if (imageCount === items.length) kindLabel = `Album ảnh (${items.length} ảnh)`;
    else kindLabel = `Nhiều tệp (${items.length} mục)`;
  } else if (videoCount === 1) {
    kindLabel = hasManifest
      ? "Video Stream"
      : hasDashAudio
        ? "Video HD+AUDIO"
        : "Video";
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
    throw new Error("Payload không hợp lệ.");
  }

  const titleCandidate =
    titleOverride !== undefined ? titleOverride : payload.title;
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
    throw new Error("Vui lòng chọn ít nhất 1 media để tải.");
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
