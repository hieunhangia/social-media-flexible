import {
  computeAudioBitrateKbps,
  computeVideoQualityP,
  isHttpUrl,
  isOwnAppUrl,
  isSupportedPlatformDomain,
} from "./shared.js";

export const MIN_VIDEO_BYTES = 100 * 1024;
export const MIN_AUDIO_BYTES = 64 * 1024;
export const MAX_TAB_MEDIA_ITEMS = 60;

const HLS_MIME_TYPES = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "application/mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

const VIDEO_EXTS = new Set(["mp4", "webm", "mkv", "mov", "m4v", "flv"]);
const AUDIO_EXTS = new Set(["mp3", "m4a", "aac", "ogg", "opus", "flac", "wav"]);

const IGNORED_EXTS = new Set([
  "ts",
  "m4s",
  "m4f",
  "cmfv",
  "cmfa",
  "cmf",
  "vtt",
  "srt",
  "ass",
  "ssa",
  "key",
  "jpg",
  "jpeg",
  "png",
  "webp",
  "gif",
  "svg",
  "ico",
  "css",
  "js",
  "mjs",
  "woff",
  "woff2",
  "ttf",
  "otf",
  "json",
  "html",
  "htm",
]);

const IGNORED_MIME_PREFIXES = [
  "text/html",
  "text/css",
  "text/plain",
  "text/vtt",
  "application/javascript",
  "text/javascript",
  "application/json",
  "image/",
  "font/",
];

const MASTER_MANIFEST_TOKENS = ["master", "index", "playlist", "chunklist"];

function hashCandidateId(mediaKind, url, audioUrl) {
  const input = `${mediaKind}|${url}|${audioUrl || ""}`;
  let hash = 0x811c9dc5;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return `${mediaKind}-${(hash >>> 0).toString(16)}`;
}

export function getHeader(headers, name) {
  if (!Array.isArray(headers) || typeof name !== "string") {
    return "";
  }
  const target = name.toLowerCase();
  for (let i = 0; i < headers.length; i += 1) {
    const h = headers[i];
    if (h && typeof h.name === "string" && h.name.toLowerCase() === target) {
      return typeof h.value === "string" ? h.value : "";
    }
  }
  return "";
}

export function parseContentType(raw) {
  if (typeof raw !== "string" || !raw.trim()) {
    return "";
  }
  return raw.split(";", 1)[0].trim().toLowerCase();
}

export function parseContentRangeTotal(raw) {
  if (typeof raw !== "string") {
    return 0;
  }
  const match = /^\s*bytes\s+(?:\d+-\d+|\*)\/(\d+)\s*$/i.exec(raw);
  if (!match) {
    return 0;
  }
  const total = Number(match[1]);
  return Number.isFinite(total) && total > 0 ? Math.floor(total) : 0;
}

export function parseContentLength(raw) {
  if (typeof raw !== "string" || !raw.trim()) {
    return 0;
  }
  const num = Number(raw.trim());
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : 0;
}

export function parseContentDispositionFilename(raw) {
  if (typeof raw !== "string" || !raw) {
    return null;
  }
  const utf8Match = /filename\*\s*=\s*UTF-8''([^;\r\n]+)/i.exec(raw);
  if (utf8Match && utf8Match[1]) {
    try {
      const decoded = decodeURIComponent(utf8Match[1].trim().replace(/^["']|["']$/g, ""));
      if (decoded) {
        return decoded.slice(0, 180);
      }
    } catch {
      // Fall through to plain filename.
    }
  }
  const plainMatch = /filename\s*=\s*(?:"([^"]+)"|([^;\r\n]+))/i.exec(raw);
  if (plainMatch) {
    const name = (plainMatch[1] ?? plainMatch[2] ?? "").trim();
    if (name) {
      return name.slice(0, 180);
    }
  }
  return null;
}

function extractExtension(url) {
  try {
    const path = new URL(url).pathname;
    const last = path.split("/").pop() || "";
    const dot = last.lastIndexOf(".");
    if (dot <= 0 || dot === last.length - 1) {
      return "";
    }
    return last.slice(dot + 1).toLowerCase();
  } catch {
    return "";
  }
}

export function normalizeSniffedMediaUrl(rawUrl) {
  if (!isHttpUrl(rawUrl)) {
    return "";
  }
  try {
    const parsed = new URL(rawUrl.trim());
    parsed.searchParams.delete("bytestart");
    parsed.searchParams.delete("byteend");
    parsed.hash = "";
    return parsed.toString();
  } catch {
    return "";
  }
}

export function isGooglevideoUrl(url) {
  if (!isHttpUrl(url)) {
    return false;
  }
  try {
    const host = new URL(url).hostname.toLowerCase();
    return host === "googlevideo.com" || host.endsWith(".googlevideo.com");
  } catch {
    return false;
  }
}

const STD_RES_RE_PATH = /(?:^|[^0-9])(4320|2160|1440|1080|720|576|540|480|360|240|144)p(?:[^a-z0-9]|$)/i;
const STD_RES_RE_PARAM = /^(4320|2160|1440|1080|720|576|540|480|360|240|144)p?$/i;
const WXH_RE_PATH = /(?:^|[^0-9])(\d{3,4})x(\d{3,4})(?:[^0-9]|$)/i;
const WXH_RE_PARAM = /^(\d{3,4})x(\d{3,4})$/i;
const EFG_RES_RE = /(?:^|[^0-9])(4320|2160|1440|1080|720|576|540|480|360|240|144)p(?:[^a-z0-9]|$)/i;
const RES_QUERY_KEYS = ["res", "resolution", "height", "quality", "q"];

const AUDIO_KBPS_RE_PATH = /(?:^|[^0-9])(\d{2,4})\s*kbps(?:[^a-z0-9]|$)/i;
const AUDIO_K_RE_PATH = /(?:^|[^0-9])(\d{2,4})k(?:[^a-z0-9]|$)/i;
const AUDIO_PARAM_RE = /^(\d{2,7})\s*(kbps|k)?$/i;
const AUDIO_QUERY_KEYS = ["abr", "bitrate", "br", "kbps", "quality", "q"];

function tryDecodeEfgVideoHeight(efgRaw) {
  if (typeof efgRaw !== "string" || !efgRaw.trim()) {
    return 0;
  }
  try {
    const normalized = efgRaw.trim().replace(/-/g, "+").replace(/_/g, "/");
    const mod = normalized.length % 4;
    if (mod === 1) {
      return 0;
    }
    const padded = mod === 0 ? normalized : normalized + "=".repeat(4 - mod);
    const jsonText = atob(padded);
    const parsed = JSON.parse(jsonText);
    const tag = typeof parsed?.vencode_tag === "string" ? parsed.vencode_tag : "";
    if (!tag) {
      return 0;
    }
    const m = EFG_RES_RE.exec(tag);
    return m ? Number(m[1]) : 0;
  } catch {
    return 0;
  }
}

export function extractVideoResolutionHint(url) {
  if (!isHttpUrl(url)) {
    return { width: 0, height: 0 };
  }
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return { width: 0, height: 0 };
  }

  // 1. Facebook efg parameter (vencode_tag)
  const efg = parsed.searchParams.get("efg");
  if (efg) {
    const efgH = tryDecodeEfgVideoHeight(efg);
    if (efgH > 0) {
      return { width: 0, height: efgH };
    }
  }

  // 2. Explicit WxH in pathname
  const wxhPath = WXH_RE_PATH.exec(parsed.pathname);
  if (wxhPath) {
    const w = Number(wxhPath[1]);
    const h = Number(wxhPath[2]);
    const minSide = Math.min(w, h);
    if (w >= 144 && w <= 7680 && h >= 144 && h <= 7680 && minSide >= 144 && minSide <= 4320) {
      return { width: w, height: h };
    }
  }

  // 3. Explicit xxxp in pathname
  const pPath = STD_RES_RE_PATH.exec(parsed.pathname);
  if (pPath) {
    return { width: 0, height: Number(pPath[1]) };
  }

  // 4. Named query parameters
  for (let i = 0; i < RES_QUERY_KEYS.length; i += 1) {
    const val = parsed.searchParams.get(RES_QUERY_KEYS[i]);
    if (!val) {
      continue;
    }
    const trimmed = val.trim();
    const wxhParam = WXH_RE_PARAM.exec(trimmed);
    if (wxhParam) {
      const w = Number(wxhParam[1]);
      const h = Number(wxhParam[2]);
      const minSide = Math.min(w, h);
      if (w >= 144 && w <= 7680 && h >= 144 && h <= 7680 && minSide >= 144 && minSide <= 4320) {
        return { width: w, height: h };
      }
    }
    const pParam = STD_RES_RE_PARAM.exec(trimmed);
    if (pParam) {
      return { width: 0, height: Number(pParam[1]) };
    }
  }

  return { width: 0, height: 0 };
}

export function extractAudioBitrateHint(url) {
  if (!isHttpUrl(url)) {
    return 0;
  }
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return 0;
  }

  // 1. Explicit xxxkbps in pathname
  const kbpsMatch = AUDIO_KBPS_RE_PATH.exec(parsed.pathname);
  if (kbpsMatch) {
    const n = Number(kbpsMatch[1]);
    if (n >= 24 && n <= 1536) {
      return Math.round(n);
    }
  }

  // 2. Explicit xxxk in pathname
  const kMatch = AUDIO_K_RE_PATH.exec(parsed.pathname);
  if (kMatch) {
    const n = Number(kMatch[1]);
    if ((n >= 32 && n <= 512) || n === 1411) {
      return Math.round(n);
    }
  }

  // 3. Named query parameters
  for (let i = 0; i < AUDIO_QUERY_KEYS.length; i += 1) {
    const val = parsed.searchParams.get(AUDIO_QUERY_KEYS[i]);
    if (!val) {
      continue;
    }
    const m = AUDIO_PARAM_RE.exec(val.trim());
    if (!m) {
      continue;
    }
    const n = Number(m[1]);
    const unit = (m[2] || "").toLowerCase();
    if (!Number.isFinite(n) || n <= 0) {
      continue;
    }
    if (unit === "kbps" || unit === "k") {
      if (n >= 24 && n <= 1536) {
        return Math.round(n);
      }
    } else if (n >= 24000 && n <= 1536000) {
      return Math.round(n / 1000);
    } else if (n >= 24 && n <= 1536) {
      return Math.round(n);
    }
  }

  return 0;
}

function qualitySourceRank(source) {
  if (source === "probe") return 4;
  if (source === "metadata") return 3;
  if (source === "hint") return 2;
  if (source === "player") return 1;
  return 0;
}

function extractSafeRefererOrigin(requestHeaders, pageUrl) {
  const rawReferer = getHeader(requestHeaders, "referer").trim();
  const rawOrigin = getHeader(requestHeaders, "origin").trim();
  const referer = isHttpUrl(rawReferer)
    ? rawReferer
    : isHttpUrl(pageUrl)
      ? pageUrl.trim()
      : null;
  const origin = isHttpUrl(rawOrigin) ? rawOrigin : null;
  return { referer, origin };
}

function hasIgnoredMime(contentType) {
  if (!contentType) {
    return false;
  }
  if (contentType === "video/mp2t") {
    return true;
  }
  for (let i = 0; i < IGNORED_MIME_PREFIXES.length; i += 1) {
    if (contentType.startsWith(IGNORED_MIME_PREFIXES[i])) {
      return true;
    }
  }
  return false;
}

function inferLabelForMimeOrExt(mediaKind, contentType, ext, resHint = null) {
  const qualityP = computeVideoQualityP(resHint?.width, resHint?.height);
  const resPrefix = qualityP > 0 ? `${qualityP}p ` : "";
  const fromMime = contentType.includes("/") ? contentType.split("/", 2)[1] : "";
  let token = ext ? ext.toUpperCase() : "";
  if (!token && fromMime) {
    if (fromMime === "mpeg") {
      token = "MP3";
    } else if (fromMime === "quicktime") {
      token = "MOV";
    } else if (fromMime === "x-matroska") {
      token = "MKV";
    } else if (fromMime === "x-flv") {
      token = "FLV";
    } else {
      token = fromMime.replace(/^x-/, "").toUpperCase();
    }
  }
  if (mediaKind === "video") {
    return `${resPrefix}${token || "MP4"} Video`;
  }
  return `${token || "Audio"} Audio`;
}

export function classifyNetworkResponse({
  url,
  statusCode,
  responseHeaders = [],
  requestHeaders = [],
  pageUrl = "",
  frameId = -1,
} = {}) {
  const safeFrameId = Number.isInteger(frameId) ? frameId : -1;
  if (!isHttpUrl(url) || isOwnAppUrl(url)) {
    return { type: "ignore" };
  }
  if (isSupportedPlatformDomain(url) || isSupportedPlatformDomain(pageUrl) || isGooglevideoUrl(url)) {
    return { type: "ignore" };
  }
  if (statusCode !== 200 && statusCode !== 206) {
    return { type: "ignore" };
  }

  const normalizedUrl = normalizeSniffedMediaUrl(url);
  if (!normalizedUrl) {
    return { type: "ignore" };
  }

  const contentType = parseContentType(getHeader(responseHeaders, "content-type"));
  const ext = extractExtension(normalizedUrl);
  const contentRangeHeader = getHeader(responseHeaders, "content-range");
  const rangeTotal = parseContentRangeTotal(contentRangeHeader);
  const contentLength = parseContentLength(getHeader(responseHeaders, "content-length"));
  const totalBytes = rangeTotal > 0 ? rangeTotal : statusCode === 200 ? contentLength : 0;
  const filenameHint = parseContentDispositionFilename(
    getHeader(responseHeaders, "content-disposition"),
  );
  const { referer, origin } = extractSafeRefererOrigin(requestHeaders, pageUrl);
  const isOctetOrEmpty =
    !contentType ||
    contentType === "application/octet-stream" ||
    contentType === "binary/octet-stream";

  const isBogusManifestMime =
    contentType.startsWith("text/html") || contentType.startsWith("image/");

  // Rule A: HLS manifest (.m3u8)
  if (!isBogusManifestMime && (HLS_MIME_TYPES.has(contentType) || ext === "m3u8")) {
    const lowerUrl = normalizedUrl.toLowerCase();
    const isMaster = MASTER_MANIFEST_TOKENS.some((tok) => lowerUrl.includes(tok));
    const qualityScore = 900_000 + (isMaster ? 100_000 : 0);
    const resHint = extractVideoResolutionHint(normalizedUrl);
    const hasHint = computeVideoQualityP(resHint.width, resHint.height) > 0;
    return {
      type: "media",
      candidate: {
        id: hashCandidateId("video", normalizedUrl, null),
        media_kind: "video",
        delivery: "manifest_ffmpeg",
        stream_type: "hls",
        url: normalizedUrl,
        audio_url: null,
        mime_type: contentType || "application/vnd.apple.mpegurl",
        size_bytes: 0,
        width: resHint.width,
        height: resHint.height,
        bitrate_kbps: 0,
        duration_sec: 0,
        quality_source: hasHint ? "hint" : "",
        label: isMaster ? "HLS Master (.m3u8)" : "HLS Stream (.m3u8)",
        filename_hint: filenameHint,
        referer,
        origin,
        frame_id: safeFrameId,
        qualityScore,
        source: "network",
        detectedAt: Date.now(),
      },
    };
  }

  // Rule B: DASH manifest (.mpd)
  if (!isBogusManifestMime && (contentType === "application/dash+xml" || ext === "mpd")) {
    const resHint = extractVideoResolutionHint(normalizedUrl);
    const hasHint = computeVideoQualityP(resHint.width, resHint.height) > 0;
    return {
      type: "media",
      candidate: {
        id: hashCandidateId("video", normalizedUrl, null),
        media_kind: "video",
        delivery: "manifest_ffmpeg",
        stream_type: "dash",
        url: normalizedUrl,
        audio_url: null,
        mime_type: contentType || "application/dash+xml",
        size_bytes: 0,
        width: resHint.width,
        height: resHint.height,
        bitrate_kbps: 0,
        duration_sec: 0,
        quality_source: hasHint ? "hint" : "",
        label: "DASH Stream (.mpd)",
        filename_hint: filenameHint,
        referer,
        origin,
        frame_id: safeFrameId,
        qualityScore: 880_000,
        source: "network",
        detectedAt: Date.now(),
      },
    };
  }

  // Reject segments, subtitles, images, web assets
  if (IGNORED_EXTS.has(ext) || hasIgnoredMime(contentType)) {
    return { type: "ignore" };
  }

  // Rule C: Direct video
  const isVideo =
    contentType.startsWith("video/") || (VIDEO_EXTS.has(ext) && isOctetOrEmpty);
  if (isVideo) {
    if (totalBytes > 0 && totalBytes < MIN_VIDEO_BYTES) {
      return { type: "ignore" };
    }
    const resHint = extractVideoResolutionHint(normalizedUrl);
    const qualityP = computeVideoQualityP(resHint.width, resHint.height);
    return {
      type: "media",
      candidate: {
        id: hashCandidateId("video", normalizedUrl, null),
        media_kind: "video",
        delivery: "direct_http",
        stream_type: "direct",
        url: normalizedUrl,
        audio_url: null,
        mime_type: contentType || (ext ? `video/${ext}` : "video/mp4"),
        size_bytes: totalBytes,
        width: resHint.width,
        height: resHint.height,
        bitrate_kbps: 0,
        duration_sec: 0,
        quality_source: qualityP > 0 ? "hint" : "",
        label: inferLabelForMimeOrExt("video", contentType, ext, resHint),
        filename_hint: filenameHint,
        referer,
        origin,
        frame_id: safeFrameId,
        qualityScore:
          700_000 + Math.min(200_000, Math.floor(totalBytes / 100_000)) + (qualityP > 0 ? qualityP : 0),
        source: "network",
        detectedAt: Date.now(),
      },
    };
  }

  // Rule D: Direct audio
  const isAudio =
    contentType.startsWith("audio/") || (AUDIO_EXTS.has(ext) && isOctetOrEmpty);
  if (isAudio) {
    if (totalBytes > 0 && totalBytes < MIN_AUDIO_BYTES) {
      return { type: "ignore" };
    }
    const bitrateKbps = extractAudioBitrateHint(normalizedUrl);
    return {
      type: "media",
      candidate: {
        id: hashCandidateId("audio", normalizedUrl, null),
        media_kind: "audio",
        delivery: "direct_http",
        stream_type: "direct",
        url: normalizedUrl,
        audio_url: null,
        mime_type: contentType || (ext ? `audio/${ext}` : "audio/mpeg"),
        size_bytes: totalBytes,
        width: 0,
        height: 0,
        bitrate_kbps: bitrateKbps,
        duration_sec: 0,
        quality_source: bitrateKbps > 0 ? "hint" : "",
        label: inferLabelForMimeOrExt("audio", contentType, ext),
        filename_hint: filenameHint,
        referer,
        origin,
        frame_id: safeFrameId,
        qualityScore: 500_000 + Math.min(100_000, Math.floor(totalBytes / 50_000)),
        source: "network",
        detectedAt: Date.now(),
      },
    };
  }

  return { type: "ignore" };
}

function upgradeManifestAudioLabel(label) {
  if (label === "HLS Stream (.m3u8)") {
    return "HLS Audio (.m3u8)";
  }
  if (label === "DASH Stream (.mpd)") {
    return "DASH Audio (.mpd)";
  }
  return label;
}

function mergeQualityFields(existing, incoming, sizeBytes, durationSec, mediaKind) {
  const exW = Number(existing.width) || 0;
  const exH = Number(existing.height) || 0;
  const inW = Number(incoming.width) || 0;
  const inH = Number(incoming.height) || 0;
  const exRank = qualitySourceRank(existing.quality_source);
  const inRank = qualitySourceRank(incoming.quality_source);

  const exHasVideo = computeVideoQualityP(exW, exH) > 0;
  const inHasVideo = computeVideoQualityP(inW, inH) > 0;

  let width = 0;
  let height = 0;
  let dimsSource = "";

  if (exHasVideo && inHasVideo) {
    let pickIncoming = false;
    if (inRank !== exRank) {
      pickIncoming = inRank > exRank;
    } else {
      const exBoth = exW > 0 && exH > 0;
      const inBoth = inW > 0 && inH > 0;
      if (inBoth !== exBoth) {
        pickIncoming = inBoth;
      } else {
        pickIncoming = computeVideoQualityP(inW, inH) > computeVideoQualityP(exW, exH);
      }
    }
    width = pickIncoming ? inW : exW;
    height = pickIncoming ? inH : exH;
    dimsSource = (pickIncoming ? incoming.quality_source : existing.quality_source) || "";
  } else if (inHasVideo) {
    width = inW;
    height = inH;
    dimsSource = incoming.quality_source || "";
  } else if (exHasVideo) {
    width = exW;
    height = exH;
    dimsSource = existing.quality_source || "";
  } else {
    width = Math.max(exW, inW);
    height = Math.max(exH, inH);
  }

  const exBr = Number(existing.bitrate_kbps) || 0;
  const inBr = Number(incoming.bitrate_kbps) || 0;
  let bitrateKbps = 0;
  let brSource = "";

  if (exBr > 0 && inBr > 0) {
    const pickIncoming = inRank > exRank;
    bitrateKbps = Math.round(pickIncoming ? inBr : exBr);
    brSource = (pickIncoming ? incoming.quality_source : existing.quality_source) || "";
  } else if (inBr > 0) {
    bitrateKbps = Math.round(inBr);
    brSource = incoming.quality_source || "";
  } else if (exBr > 0) {
    bitrateKbps = Math.round(exBr);
    brSource = existing.quality_source || "";
  }

  if (mediaKind === "audio" && bitrateKbps === 0 && sizeBytes > 0 && durationSec > 0) {
    const derived = computeAudioBitrateKbps({ sizeBytes, durationSec });
    if (derived > 0) {
      bitrateKbps = derived;
      if (qualitySourceRank(brSource) < 2) {
        brSource = "metadata";
      }
    }
  }

  let qualitySource = "";
  if (qualitySourceRank(brSource) > qualitySourceRank(dimsSource)) {
    qualitySource = brSource;
  } else if (qualitySourceRank(dimsSource) > 0) {
    qualitySource = dimsSource;
  } else if (qualitySourceRank(inRank > exRank ? incoming.quality_source : existing.quality_source) > 0) {
    // Preserve probe status only if a valid value exists
    qualitySource = "";
  }

  return { width, height, bitrateKbps, qualitySource };
}

function mergeTwoCandidates(existing, incoming) {
  const existingScore = Number.isFinite(existing.qualityScore) ? existing.qualityScore : 0;
  const incomingScore = Number.isFinite(incoming.qualityScore) ? incoming.qualityScore : 0;
  const preferIncoming = incomingScore > existingScore;
  const primary = preferIncoming ? incoming : existing;
  const secondary = preferIncoming ? existing : incoming;

  const sizeBytes = Math.max(Number(existing.size_bytes) || 0, Number(incoming.size_bytes) || 0);
  const durationSec = Math.max(
    Number.isFinite(Number(existing.duration_sec)) && Number(existing.duration_sec) > 0
      ? Number(existing.duration_sec)
      : 0,
    Number.isFinite(Number(incoming.duration_sec)) && Number(incoming.duration_sec) > 0
      ? Number(incoming.duration_sec)
      : 0,
  );
  const audioUrl = existing.audio_url || incoming.audio_url || null;
  const delivery =
    existing.delivery === "manifest_ffmpeg" || incoming.delivery === "manifest_ffmpeg"
      ? "manifest_ffmpeg"
      : primary.delivery || "direct_http";

  let mediaKind = primary.media_kind || secondary.media_kind || "video";
  let label =
    existing.audio_url && !incoming.audio_url
      ? existing.label
      : incoming.audio_url && !existing.audio_url
        ? incoming.label
        : primary.label || secondary.label || "";

  const preliminaryHeight = Math.max(Number(existing.height) || 0, Number(incoming.height) || 0);
  if (
    !audioUrl &&
    preliminaryHeight === 0 &&
    ((incoming.quality_source === "probe" &&
      incoming.media_kind === "audio" &&
      (existing.delivery === "manifest_ffmpeg" || existing.media_kind === "video")) ||
      (existing.quality_source === "probe" &&
        existing.media_kind === "audio" &&
        (incoming.delivery === "manifest_ffmpeg" || incoming.media_kind === "video")))
  ) {
    mediaKind = "audio";
    label = upgradeManifestAudioLabel(label);
  }

  const quality = mergeQualityFields(existing, incoming, sizeBytes, durationSec, mediaKind);

  return {
    ...secondary,
    ...primary,
    id: hashCandidateId(mediaKind, primary.url, audioUrl),
    media_kind: mediaKind,
    audio_url: audioUrl,
    delivery,
    stream_type: primary.stream_type || secondary.stream_type || (delivery === "manifest_ffmpeg" ? "hls" : "direct"),
    mime_type: primary.mime_type || secondary.mime_type || null,
    size_bytes: sizeBytes,
    duration_sec: durationSec,
    width: quality.width,
    height: quality.height,
    bitrate_kbps: quality.bitrateKbps,
    quality_source: quality.qualitySource,
    label,
    filename_hint: primary.filename_hint || secondary.filename_hint || null,
    referer: existing.referer || incoming.referer || null,
    origin: existing.origin || incoming.origin || null,
    frame_id:
      Number.isInteger(existing.frame_id) && existing.frame_id >= 0
        ? existing.frame_id
        : Number.isInteger(incoming.frame_id)
          ? incoming.frame_id
          : -1,
    qualityScore: Math.max(existingScore, incomingScore),
    detectedAt: Math.max(Number(existing.detectedAt) || 0, Number(incoming.detectedAt) || 0),
  };
}

export function mergeMediaCandidates(existing, incoming, maxItems = MAX_TAB_MEDIA_ITEMS) {
  const limit = Number.isFinite(maxItems) ? Math.floor(maxItems) : MAX_TAB_MEDIA_ITEMS;
  if (limit <= 0) {
    return [];
  }

  const byKey = new Map();
  const pairedVideoByUrl = new Map();

  const addItem = (raw) => {
    if (!raw || typeof raw !== "object" || !isHttpUrl(raw.url)) {
      return;
    }
    const normalizedUrl = normalizeSniffedMediaUrl(raw.url);
    if (!normalizedUrl) {
      return;
    }
    const normalizedAudio =
      raw.audio_url && isHttpUrl(raw.audio_url) ? normalizeSniffedMediaUrl(raw.audio_url) : null;

    const item = {
      ...raw,
      url: normalizedUrl,
      audio_url: normalizedAudio,
      id: hashCandidateId(raw.media_kind || "video", normalizedUrl, normalizedAudio),
    };

    // Smart collision enrichment: avoid adding silent video track when paired HD+AUDIO exists.
    if (!normalizedAudio && pairedVideoByUrl.has(normalizedUrl)) {
      const pairedKey = pairedVideoByUrl.get(normalizedUrl);
      const paired = byKey.get(pairedKey);
      if (paired) {
        const sizeBytes = Math.max(Number(paired.size_bytes) || 0, Number(item.size_bytes) || 0);
        const durationSec = Math.max(
          Number(paired.duration_sec) || 0,
          Number(item.duration_sec) || 0,
        );
        const quality = mergeQualityFields(
          paired,
          item,
          sizeBytes,
          durationSec,
          paired.media_kind || "video",
        );
        const enriched = {
          ...paired,
          size_bytes: sizeBytes,
          duration_sec: durationSec,
          width: quality.width,
          height: quality.height,
          bitrate_kbps: quality.bitrateKbps,
          quality_source: quality.qualitySource,
          mime_type: paired.mime_type || item.mime_type || null,
          referer: paired.referer || item.referer || null,
          origin: paired.origin || item.origin || null,
          frame_id:
            Number.isInteger(paired.frame_id) && paired.frame_id >= 0
              ? paired.frame_id
              : Number.isInteger(item.frame_id)
                ? item.frame_id
                : -1,
          filename_hint: paired.filename_hint || item.filename_hint || null,
          detectedAt: Math.max(Number(paired.detectedAt) || 0, Number(item.detectedAt) || 0),
        };
        byKey.set(pairedKey, enriched);
        return;
      }
    }

    // Reverse collision: incoming paired HD+AUDIO absorbs existing silent track with same video URL.
    if (normalizedAudio) {
      const silentKey = `${normalizedUrl}\0`;
      if (byKey.has(silentKey)) {
        const silent = byKey.get(silentKey);
        byKey.delete(silentKey);
        const merged = mergeTwoCandidates(silent, item);
        const pairedKey = `${normalizedUrl}\0${normalizedAudio}`;
        byKey.set(pairedKey, merged);
        pairedVideoByUrl.set(normalizedUrl, pairedKey);
        return;
      }
    }

    const key = `${normalizedUrl}\0${normalizedAudio || ""}`;
    const prev = byKey.get(key);
    const merged = prev ? mergeTwoCandidates(prev, item) : item;
    byKey.set(key, merged);
    if (normalizedAudio) {
      pairedVideoByUrl.set(normalizedUrl, key);
    }
  };

  if (Array.isArray(existing)) {
    for (let i = 0; i < existing.length; i += 1) {
      addItem(existing[i]);
    }
  }
  if (Array.isArray(incoming)) {
    for (let i = 0; i < incoming.length; i += 1) {
      addItem(incoming[i]);
    }
  }

  const list = Array.from(byKey.values());
  list.sort((a, b) => {
    const scoreDiff = (Number(b.qualityScore) || 0) - (Number(a.qualityScore) || 0);
    if (scoreDiff !== 0) {
      return scoreDiff;
    }
    const sizeDiff = (Number(b.size_bytes) || 0) - (Number(a.size_bytes) || 0);
    if (sizeDiff !== 0) {
      return sizeDiff;
    }
    return (Number(b.detectedAt) || 0) - (Number(a.detectedAt) || 0);
  });

  if (list.length > limit) {
    return list.slice(0, limit);
  }
  return list;
}
