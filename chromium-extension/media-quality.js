import {
  computeAudioBitrateKbps,
  computeVideoQualityP,
  isHttpUrl,
  isOwnAppUrl,
} from "./shared.js";

const MAX_MANIFEST_BYTES = 512 * 1024;
const MAX_INIT_SEG_BYTES = 32 * 1024;
const MAX_DIRECT_PROBE_BYTES = 64 * 1024;
const MAX_TS_PROBE_BYTES = 128 * 1024;
const MAX_MOOV_PROBE_BYTES = 128 * 1024;
const MAX_MP3_PROBE_BYTES = 16 * 1024;
const MAX_OGG_TAIL_BYTES = 16 * 1024;
const MAX_BOX_ITERATIONS = 512;
const MAX_EBML_ITERATIONS = 512;

const RANGE_REJECT_STATUSES = new Set([400, 403, 405, 416, 501]);
const HLS_RES_WXH_RE = /(?:^|[^0-9])(\d{3,4})x(\d{3,4})(?:[^0-9]|$)/i;
const HLS_RES_P_RE = /(?:^|[^0-9])(4320|2160|1440|1080|720|576|540|480|360|240|144)p(?:\d{2,3})?(?:[^a-z0-9]|$)/i;
const AUDIO_BITRATE_HINT_KBPS_RE = /(?:^|[^0-9])(\d{2,4})\s*kbps(?:[^a-z0-9]|$)/i;
const AUDIO_BITRATE_HINT_K_RE = /(?:^|[^0-9])(\d{2,4})k(?:[^a-z0-9]|$)/i;

const VIDEO_CODEC_RE = /^(?:avc1|avc3|hvc1|hev1|dvh1|dvhe|vp0?8|vp0?9|av01|mp4v)/i;
const AUDIO_CODEC_RE = /^(?:mp4a|mp3|opus|vorbis|flac|ac-3|ec-3|ac-4|alac|dtsc|dtse)/i;
const AUDIO_SEGMENT_EXTS = new Set(["mp3", "aac", "m4a", "ogg", "opus", "flac", "wav"]);

const HLS_MIME_SET = new Set([
  "application/vnd.apple.mpegurl",
  "application/x-mpegurl",
  "application/mpegurl",
  "audio/mpegurl",
  "audio/x-mpegurl",
]);

const ISOBMFF_TOP_BOXES = new Set([
  "ftyp",
  "moov",
  "mdat",
  "free",
  "skip",
  "wide",
  "styp",
  "sidx",
  "pdin",
  "meta",
  "uuid",
  "moof",
]);

const VIDEO_SAMPLE_ENTRIES = new Set([
  "avc1",
  "avc3",
  "hvc1",
  "hev1",
  "vp09",
  "vp08",
  "av01",
  "mp4v",
  "dvh1",
  "dvhe",
]);

const AUDIO_SAMPLE_ENTRIES = new Set([
  "mp4a",
  "Opus",
  "fLaC",
  "ac-3",
  "ec-3",
  ".mp3",
  "alac",
]);

const MP3_BITRATE_MPEG1_L1 = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0];
const MP3_BITRATE_MPEG1_L2 = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0];
const MP3_BITRATE_MPEG1_L3 = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
const MP3_BITRATE_MPEG2_L1 = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0];
const MP3_BITRATE_MPEG2_L23 = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];

const MP3_SAMPLE_RATES = {
  3: [44100, 48000, 32000], // MPEG 1
  2: [22050, 24000, 16000], // MPEG 2
  0: [11025, 12000, 8000], // MPEG 2.5
};

const ADTS_SAMPLE_RATES = [
  96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

const HIGH_PROFILE_IDCS = new Set([100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135]);

const XML_ENTITY_MAP = {
  amp: "&",
  quot: '"',
  lt: "<",
  gt: ">",
  apos: "'",
};

function makeView(bytes) {
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}

function readAscii(bytes, offset, length) {
  if (offset < 0 || length < 0 || offset + length > bytes.length) {
    return "";
  }
  let out = "";
  for (let i = 0; i < length; i += 1) {
    out += String.fromCharCode(bytes[offset + i]);
  }
  return out;
}

function readUint64BE(view, offset) {
  if (offset < 0 || offset + 8 > view.byteLength) {
    return 0;
  }
  const hi = view.getUint32(offset, false);
  const lo = view.getUint32(offset + 4, false);
  return hi * 0x100000000 + lo;
}

function readUint64LE(view, offset) {
  if (offset < 0 || offset + 8 > view.byteLength) {
    return { hi: 0, lo: 0, value: 0 };
  }
  const lo = view.getUint32(offset, true);
  const hi = view.getUint32(offset + 4, true);
  return { hi, lo, value: hi * 0x100000000 + lo };
}

function decodeXmlEntities(text) {
  if (typeof text !== "string" || !text) {
    return "";
  }
  return text.replace(/&(amp|quot|lt|gt|apos);/g, (_m, ent) => XML_ENTITY_MAP[ent] || _m);
}

function getXmlAttr(attrsText, name) {
  if (!attrsText) {
    return "";
  }
  const re = new RegExp(`(?:^|\\s)${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)')`, "i");
  const match = re.exec(attrsText);
  if (!match) {
    return "";
  }
  return decodeXmlEntities(match[1] ?? match[2] ?? "").trim();
}

function toPositiveInt(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : 0;
}

function toPositiveNumber(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? num : 0;
}

function resolveRelativeUrl(uri, baseUrl) {
  if (typeof uri !== "string" || !uri.trim()) {
    return "";
  }
  const trimmed = uri.trim();
  if (isHttpUrl(trimmed)) {
    return trimmed;
  }
  if (!isHttpUrl(baseUrl)) {
    return "";
  }
  try {
    const resolved = new URL(trimmed, baseUrl).toString();
    return isHttpUrl(resolved) ? resolved : "";
  } catch {
    return "";
  }
}

function getUrlExtension(url) {
  if (typeof url !== "string" || !url) {
    return "";
  }
  try {
    const pathname = new URL(url).pathname;
    const last = pathname.split("/").pop() || "";
    const dot = last.lastIndexOf(".");
    if (dot <= 0 || dot === last.length - 1) {
      return "";
    }
    return last.slice(dot + 1).toLowerCase();
  } catch {
    return "";
  }
}

function isGooglevideoHost(url) {
  try {
    const host = new URL(url).hostname.toLowerCase();
    return host === "googlevideo.com" || host.endsWith(".googlevideo.com");
  } catch {
    return false;
  }
}

function parseContentRangeTotalLocal(raw) {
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

function parseAttrList(rawAttrs) {
  const attrs = {};
  if (typeof rawAttrs !== "string" || !rawAttrs) {
    return attrs;
  }
  const re = /([A-Z0-9-]+)\s*=\s*(?:"([^"]*)"|([^,\s]*))/gi;
  let match;
  while ((match = re.exec(rawAttrs)) !== null) {
    const key = match[1].toUpperCase();
    const val = (match[2] ?? match[3] ?? "").trim();
    attrs[key] = val;
  }
  return attrs;
}

function parseByteRangeAttr(raw, prevEnd = 0) {
  if (typeof raw !== "string" || !raw.trim()) {
    return null;
  }
  const m = /^\s*(\d+)(?:@(\d+))?\s*$/.exec(raw);
  if (!m) {
    return null;
  }
  const length = Number(m[1]);
  const offset = m[2] !== undefined ? Number(m[2]) : prevEnd;
  if (!Number.isFinite(length) || length <= 0 || !Number.isFinite(offset) || offset < 0) {
    return null;
  }
  return { length, offset, end: offset + length - 1 };
}

function classifyCodecs(codecsStr) {
  if (typeof codecsStr !== "string" || !codecsStr.trim()) {
    return { hasVideo: false, hasAudio: false };
  }
  const parts = codecsStr
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  let hasVideo = false;
  let hasAudio = false;
  for (let i = 0; i < parts.length; i += 1) {
    const c = parts[i];
    if (VIDEO_CODEC_RE.test(c)) {
      hasVideo = true;
    } else if (AUDIO_CODEC_RE.test(c)) {
      hasAudio = true;
    }
  }
  return { hasVideo, hasAudio };
}

function extractResolutionHintFromText(str) {
  if (typeof str !== "string" || !str) {
    return { width: 0, height: 0 };
  }
  const wxh = HLS_RES_WXH_RE.exec(str);
  if (wxh) {
    const w = toPositiveInt(wxh[1]);
    const h = toPositiveInt(wxh[2]);
    if (w >= 144 && w <= 7680 && h >= 144 && h <= 7680 && Math.min(w, h) >= 144 && Math.min(w, h) <= 4320) {
      return { width: w, height: h };
    }
  }
  const pm = HLS_RES_P_RE.exec(str);
  if (pm) {
    return { width: 0, height: Number(pm[1]) };
  }
  return { width: 0, height: 0 };
}

function extractAudioHintFromText(str) {
  if (typeof str !== "string" || !str) {
    return 0;
  }
  const kbps = AUDIO_BITRATE_HINT_KBPS_RE.exec(str);
  if (kbps) {
    const n = Number(kbps[1]);
    if (n >= 24 && n <= 1536) {
      return Math.round(n);
    }
  }
  const k = AUDIO_BITRATE_HINT_K_RE.exec(str);
  if (k) {
    const n = Number(k[1]);
    if ((n >= 32 && n <= 512) || n === 1411) {
      return Math.round(n);
    }
  }
  return 0;
}

function parseHlsPlaylistInternal(text, manifestUrl = "") {
  if (typeof text !== "string" || !text.trim()) {
    return null;
  }
  if (
    !text.includes("#EXTM3U") &&
    !text.includes("#EXT-X-STREAM-INF") &&
    !text.includes("#EXTINF")
  ) {
    return null;
  }

  const lines = text.split(/\r?\n/);
  const variants = [];
  const audioMediaEntries = [];
  let pendingStreamAttrs = null;

  let initSegmentUrl = "";
  let initByteRange = null;
  let firstSegmentUrl = "";
  let firstSegmentByteRange = null;
  let pendingExtInfDur = 0;
  let pendingByteRange = null;
  const lastSegEndByUrl = new Map();
  let sumRangeBytes = 0;
  let sumRangeDur = 0;
  let hasSegments = false;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i].trim();
    if (!line) {
      continue;
    }

    if (line.startsWith("#EXT-X-STREAM-INF:")) {
      pendingStreamAttrs = parseAttrList(line.slice("#EXT-X-STREAM-INF:".length));
      continue;
    }

    if (line.startsWith("#EXT-X-MEDIA:")) {
      const attrs = parseAttrList(line.slice("#EXT-X-MEDIA:".length));
      if (String(attrs.TYPE || "").toUpperCase() === "AUDIO" && attrs.URI) {
        const uri = resolveRelativeUrl(attrs.URI, manifestUrl);
        if (uri) {
          const bps = toPositiveNumber(attrs["AVERAGE-BANDWIDTH"]) || toPositiveNumber(attrs.BANDWIDTH);
          const br = bps > 0
            ? computeAudioBitrateKbps({ bitrateKbps: bps / 1000 })
            : extractAudioHintFromText(attrs.NAME || "") || extractAudioHintFromText(uri);
          if (br > 0) {
            audioMediaEntries.push({
              url: uri,
              kind: "audio",
              width: 0,
              height: 0,
              bitrateKbps: br,
            });
          }
        }
      }
      continue;
    }

    if (line.startsWith("#EXT-X-MAP:")) {
      const attrs = parseAttrList(line.slice("#EXT-X-MAP:".length));
      if (!initSegmentUrl && attrs.URI) {
        initSegmentUrl = resolveRelativeUrl(attrs.URI, manifestUrl);
        if (attrs.BYTERANGE) {
          initByteRange = parseByteRangeAttr(attrs.BYTERANGE, 0);
        }
      }
      continue;
    }

    if (line.startsWith("#EXTINF:")) {
      hasSegments = true;
      const durMatch = /^#EXTINF:\s*([0-9]+(?:\.[0-9]+)?)/.exec(line);
      pendingExtInfDur = durMatch ? Number(durMatch[1]) : 0;
      continue;
    }

    if (line.startsWith("#EXT-X-BYTERANGE:")) {
      pendingByteRange = line.slice("#EXT-X-BYTERANGE:".length).trim();
      continue;
    }

    if (line.startsWith("#")) {
      continue;
    }

    const resolvedUri = resolveRelativeUrl(line, manifestUrl);

    if (pendingStreamAttrs) {
      const attrs = pendingStreamAttrs;
      pendingStreamAttrs = null;

      let width = 0;
      let height = 0;
      if (attrs.RESOLUTION) {
        const resMatch = /^(\d+)x(\d+)$/i.exec(attrs.RESOLUTION);
        if (resMatch) {
          width = toPositiveInt(resMatch[1]);
          height = toPositiveInt(resMatch[2]);
        }
      }
      if (computeVideoQualityP(width, height) === 0) {
        const fromAttrs =
          extractResolutionHintFromText(attrs.NAME || "") ;
        const fromVideo = extractResolutionHintFromText(attrs.VIDEO || "");
        let pathPart = line;
        try {
          pathPart = resolvedUri ? new URL(resolvedUri).pathname : line;
        } catch {
          pathPart = line;
        }
        const fromUrl = extractResolutionHintFromText(pathPart);
        const picked =
          computeVideoQualityP(fromAttrs.width, fromAttrs.height) > 0
            ? fromAttrs
            : computeVideoQualityP(fromVideo.width, fromVideo.height) > 0
              ? fromVideo
              : fromUrl;
        width = picked.width;
        height = picked.height;
      }

      const avgBandwidth = toPositiveNumber(attrs["AVERAGE-BANDWIDTH"]);
      const bandwidth = toPositiveNumber(attrs.BANDWIDTH);
      const { hasVideo, hasAudio } = classifyCodecs(attrs.CODECS || "");

      variants.push({
        url: resolvedUri,
        width,
        height,
        avgBandwidth,
        bandwidth,
        hasVideo,
        hasAudio,
      });
      continue;
    }

    if (pendingExtInfDur > 0 || hasSegments) {
      let rangeObj = null;
      if (pendingByteRange) {
        const prevEnd = lastSegEndByUrl.has(line) ? lastSegEndByUrl.get(line) : 0;
        rangeObj = parseByteRangeAttr(pendingByteRange, prevEnd);
        if (rangeObj) {
          lastSegEndByUrl.set(line, rangeObj.end + 1);
          if (pendingExtInfDur > 0) {
            sumRangeBytes += rangeObj.length;
            sumRangeDur += pendingExtInfDur;
          }
        }
      }
      if (!firstSegmentUrl && resolvedUri) {
        firstSegmentUrl = resolvedUri;
        firstSegmentByteRange = rangeObj;
      }
      pendingExtInfDur = 0;
      pendingByteRange = null;
    }
  }

  return {
    variants,
    audioMediaEntries,
    hasSegments,
    initSegmentUrl,
    initByteRange,
    firstSegmentUrl,
    firstSegmentByteRange,
    sumRangeBytes,
    sumRangeDur,
  };
}

export function extractHlsVariantQualities(text, manifestUrl = "") {
  const parsed = parseHlsPlaylistInternal(text, manifestUrl);
  if (!parsed) {
    return [];
  }
  const results = [];
  for (let i = 0; i < parsed.variants.length; i += 1) {
    const v = parsed.variants[i];
    if (!v.url) {
      continue;
    }
    if (computeVideoQualityP(v.width, v.height) > 0) {
      results.push({
        url: v.url,
        kind: "video",
        width: v.width,
        height: v.height,
        bitrateKbps: 0,
      });
    } else if (!v.hasVideo && v.hasAudio) {
      const bps = v.avgBandwidth || v.bandwidth;
      const bitrateKbps = computeAudioBitrateKbps({ bitrateKbps: bps / 1000 });
      if (bitrateKbps > 0) {
        results.push({
          url: v.url,
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps,
        });
      }
    }
  }
  for (let i = 0; i < parsed.audioMediaEntries.length; i += 1) {
    results.push(parsed.audioMediaEntries[i]);
  }
  return results;
}

export function parseHlsManifestQuality(text, manifestUrl = "") {
  const parsed = parseHlsPlaylistInternal(text, manifestUrl);
  if (!parsed) {
    return null;
  }

  const {
    variants,
    hasSegments,
    initSegmentUrl,
    initByteRange,
    firstSegmentUrl,
    firstSegmentByteRange,
    sumRangeBytes,
    sumRangeDur,
  } = parsed;

  // Master playlist handling
  if (variants.length > 0) {
    const withRes = variants.filter((v) => computeVideoQualityP(v.width, v.height) > 0);
    if (withRes.length > 0) {
      withRes.sort((a, b) => {
        const pDiff = computeVideoQualityP(b.width, b.height) - computeVideoQualityP(a.width, a.height);
        if (pDiff !== 0) {
          return pDiff;
        }
        if (b.height !== a.height) {
          return b.height - a.height;
        }
        return (b.bandwidth || b.avgBandwidth) - (a.bandwidth || a.avgBandwidth);
      });
      const best = withRes[0];
      return {
        kind: "video",
        width: best.width,
        height: best.height,
        bitrateKbps: 0,
      };
    }

    const allAudioOnly =
      variants.every((v) => !v.hasVideo && v.hasAudio) && variants.length > 0;
    if (allAudioOnly) {
      variants.sort(
        (a, b) => (b.avgBandwidth || b.bandwidth) - (a.avgBandwidth || a.bandwidth),
      );
      const best = variants[0];
      const bps = best.avgBandwidth || best.bandwidth;
      const bitrateKbps = computeAudioBitrateKbps({ bitrateKbps: bps / 1000 });
      return {
        kind: "audio",
        width: 0,
        height: 0,
        bitrateKbps,
      };
    }

    const withUrls = variants.filter((v) => v.url);
    if (withUrls.length > 0) {
      withUrls.sort((a, b) => (b.bandwidth || b.avgBandwidth) - (a.bandwidth || a.avgBandwidth));
      return {
        kind: "video",
        width: 0,
        height: 0,
        bitrateKbps: 0,
        followVariantUrl: withUrls[0].url,
      };
    }

    return null;
  }

  // Media playlist handling
  if (hasSegments || initSegmentUrl || firstSegmentUrl) {
    const ext = getUrlExtension(firstSegmentUrl || initSegmentUrl);
    const isAudioSegmentExt = AUDIO_SEGMENT_EXTS.has(ext);
    const estimatedBitrateKbps =
      sumRangeBytes > 0 && sumRangeDur > 0
        ? computeAudioBitrateKbps({ sizeBytes: sumRangeBytes, durationSec: sumRangeDur })
        : 0;

    return {
      kind: isAudioSegmentExt ? "audio" : "unknown",
      width: 0,
      height: 0,
      bitrateKbps: isAudioSegmentExt ? estimatedBitrateKbps : 0,
      initSegmentUrl,
      initByteRange,
      firstSegmentUrl,
      firstSegmentByteRange,
      estimatedBitrateKbps,
    };
  }

  return null;
}

function parseDashRepresentations(blockText, inheritedAttrs, videoReps, audioReps) {
  const repRe = /<Representation\b([^>]*?)(?:\/>|>([\s\S]*?)<\/Representation>)/gi;
  let match;
  while ((match = repRe.exec(blockText)) !== null) {
    const repAttrs = match[1] || "";
    const mimeType = (
      getXmlAttr(repAttrs, "mimeType") || getXmlAttr(inheritedAttrs, "mimeType")
    ).toLowerCase();
    const contentType = (
      getXmlAttr(repAttrs, "contentType") || getXmlAttr(inheritedAttrs, "contentType")
    ).toLowerCase();
    const codecs = getXmlAttr(repAttrs, "codecs") || getXmlAttr(inheritedAttrs, "codecs");
    const width = toPositiveInt(
      getXmlAttr(repAttrs, "width") || getXmlAttr(inheritedAttrs, "width"),
    );
    const height = toPositiveInt(
      getXmlAttr(repAttrs, "height") || getXmlAttr(inheritedAttrs, "height"),
    );
    const bandwidth = toPositiveNumber(getXmlAttr(repAttrs, "bandwidth"));
    const { hasVideo: codecVideo, hasAudio: codecAudio } = classifyCodecs(codecs);

    const entry = { width, height, bandwidth };
    const isVideo =
      mimeType.startsWith("video/") ||
      contentType === "video" ||
      (width > 0 && height > 0) ||
      codecVideo;
    const isAudio =
      !isVideo &&
      (mimeType.startsWith("audio/") || contentType === "audio" || (codecAudio && !codecVideo));

    if (isVideo) {
      videoReps.push(entry);
    } else if (isAudio) {
      audioReps.push(entry);
    }
  }
}

export function parseDashManifestQuality(xmlText) {
  if (typeof xmlText !== "string" || !xmlText.includes("<")) {
    return null;
  }

  const videoReps = [];
  const audioReps = [];
  const adaptationRe = /<AdaptationSet\b([^>]*)>([\s\S]*?)<\/AdaptationSet>/gi;
  let hasAdaptationSets = false;
  let setMatch;

  while ((setMatch = adaptationRe.exec(xmlText)) !== null) {
    hasAdaptationSets = true;
    parseDashRepresentations(setMatch[2] || "", setMatch[1] || "", videoReps, audioReps);
  }

  if (!hasAdaptationSets) {
    parseDashRepresentations(xmlText, "", videoReps, audioReps);
  }

  if (videoReps.length > 0) {
    const withRes = videoReps.filter((r) => computeVideoQualityP(r.width, r.height) > 0);
    if (withRes.length > 0) {
      withRes.sort((a, b) => {
        const pDiff = computeVideoQualityP(b.width, b.height) - computeVideoQualityP(a.width, a.height);
        if (pDiff !== 0) {
          return pDiff;
        }
        if (b.height !== a.height) {
          return b.height - a.height;
        }
        return b.bandwidth - a.bandwidth;
      });
      const best = withRes[0];
      return {
        kind: "video",
        width: best.width,
        height: best.height,
        bitrateKbps: 0,
      };
    }
  }

  if (audioReps.length > 0) {
    audioReps.sort((a, b) => b.bandwidth - a.bandwidth);
    const best = audioReps[0];
    const bitrateKbps = computeAudioBitrateKbps({ bitrateKbps: best.bandwidth / 1000 });
    return {
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps,
    };
  }

  return null;
}

function readMp4DescriptorLength(bytes, pos, end) {
  let len = 0;
  let cur = pos;
  for (let i = 0; i < 4 && cur < end; i += 1) {
    const b = bytes[cur];
    cur += 1;
    len = (len << 7) | (b & 0x7f);
    if ((b & 0x80) === 0) {
      return { length: len, nextPos: cur };
    }
  }
  return { length: len, nextPos: cur };
}

function parseEsdsBox(bytes, view, payloadStart, payloadEnd) {
  let pos = payloadStart + 4; // skip FullBox version/flags
  let maxBitrate = 0;
  let avgBitrate = 0;
  let iters = 0;

  while (pos + 2 <= payloadEnd && iters < 64) {
    iters += 1;
    const tag = bytes[pos];
    const lenInfo = readMp4DescriptorLength(bytes, pos + 1, payloadEnd);
    const bodyStart = lenInfo.nextPos;
    const bodyEnd = Math.min(payloadEnd, bodyStart + lenInfo.length);
    if (bodyEnd <= bodyStart) {
      break;
    }

    if (tag === 0x03) {
      // ES_Descriptor
      let inner = bodyStart + 2; // ES_ID
      if (inner >= bodyEnd) {
        break;
      }
      const flags = bytes[inner];
      inner += 1;
      if (flags & 0x80) inner += 2; // streamDependenceFlag
      if (flags & 0x40) {
        if (inner >= bodyEnd) break;
        const urlLen = bytes[inner];
        inner += 1 + urlLen;
      }
      if (flags & 0x20) inner += 2; // OCRstreamFlag
      pos = inner;
      continue;
    }

    if (tag === 0x04) {
      // DecoderConfigDescriptor
      if (bodyStart + 13 <= bodyEnd) {
        maxBitrate = view.getUint32(bodyStart + 5, false);
        avgBitrate = view.getUint32(bodyStart + 9, false);
      }
      break;
    }

    if (bodyEnd <= pos) {
      break;
    }
    pos = bodyEnd;
  }

  return { maxBitrate, avgBitrate };
}

function walkMp4Boxes(bytes, view, start, end, onBox) {
  let pos = start;
  let iters = 0;
  while (pos + 8 <= end && iters < MAX_BOX_ITERATIONS) {
    iters += 1;
    let size = view.getUint32(pos, false);
    const type = readAscii(bytes, pos + 4, 4);
    let headerSize = 8;

    if (size === 1) {
      if (pos + 16 > end) {
        break;
      }
      size = readUint64BE(view, pos + 8);
      headerSize = 16;
    } else if (size === 0) {
      size = end - pos;
    }

    if (!Number.isFinite(size) || size < headerSize) {
      break;
    }

    const boxEnd = pos + size;
    const payloadStart = pos + headerSize;
    onBox(type, payloadStart, boxEnd, pos, size);

    if (boxEnd <= pos || boxEnd > end) {
      break;
    }
    pos = boxEnd;
  }
}

function parseMp4AudioSampleEntryChildren(bytes, view, start, end, out) {
  walkMp4Boxes(bytes, view, start, end, (type, pStart, bEnd) => {
    const clampedEnd = Math.min(bEnd, end);
    if (type === "esds") {
      const esds = parseEsdsBox(bytes, view, pStart, clampedEnd);
      if (esds.avgBitrate > 0) {
        out.avgBitrate = Math.max(out.avgBitrate, esds.avgBitrate);
      }
      if (esds.maxBitrate > 0) {
        out.maxBitrate = Math.max(out.maxBitrate, esds.maxBitrate);
      }
    } else if (type === "btrt" && pStart + 12 <= clampedEnd) {
      const maxBr = view.getUint32(pStart + 4, false);
      const avgBr = view.getUint32(pStart + 8, false);
      if (avgBr > 0) {
        out.avgBitrate = Math.max(out.avgBitrate, avgBr);
      }
      if (maxBr > 0) {
        out.maxBitrate = Math.max(out.maxBitrate, maxBr);
      }
    } else if (type === "wave") {
      parseMp4AudioSampleEntryChildren(bytes, view, pStart, clampedEnd, out);
    }
  });
}

function parseMp4Stsd(bytes, view, payloadStart, payloadEnd, handlerType, track) {
  if (payloadStart + 8 > payloadEnd) {
    return;
  }
  const entryCount = view.getUint32(payloadStart + 4, false);
  let pos = payloadStart + 8;
  for (let i = 0; i < Math.min(entryCount, 16) && pos + 8 <= payloadEnd; i += 1) {
    const size = view.getUint32(pos, false);
    const type = readAscii(bytes, pos + 4, 4);
    if (size < 8) {
      break;
    }
    const entryStart = pos + 8;
    const entryEnd = Math.min(payloadEnd, pos + size);

    if (VIDEO_SAMPLE_ENTRIES.has(type) || handlerType === "vide") {
      track.isVideo = true;
      if (entryStart + 28 <= entryEnd) {
        const w = view.getUint16(entryStart + 24, false);
        const h = view.getUint16(entryStart + 26, false);
        if (w > 0 && h > 0) {
          track.stsdWidth = w;
          track.stsdHeight = h;
        }
      }
    } else if (AUDIO_SAMPLE_ENTRIES.has(type) || handlerType === "soun") {
      track.isAudio = true;
      if (entryStart + 10 <= entryEnd) {
        const qtVersion = view.getUint16(entryStart + 8, false);
        const fixedSize = qtVersion === 2 ? 64 : qtVersion === 1 ? 44 : 28;
        const childStart = entryStart + fixedSize;
        if (childStart + 8 <= entryEnd) {
          parseMp4AudioSampleEntryChildren(bytes, view, childStart, entryEnd, track);
        }
      }
    }

    if (pos + size <= pos) {
      break;
    }
    pos += size;
  }
}

function parseMp4MoovPayload(bytes, view, moovStart, moovEnd) {
  const clampedEnd = Math.min(moovEnd, bytes.length);
  let movieDurationSec = 0;
  const videoTracks = [];
  const audioTracks = [];

  walkMp4Boxes(bytes, view, moovStart, clampedEnd, (boxType, pStart, bEnd) => {
    const boxEnd = Math.min(bEnd, clampedEnd);
    if (boxType === "mvhd") {
      if (pStart + 20 <= boxEnd) {
        const version = bytes[pStart];
        if (version === 0 && pStart + 20 <= boxEnd) {
          const timescale = view.getUint32(pStart + 12, false);
          const duration = view.getUint32(pStart + 16, false);
          if (timescale > 0 && duration > 0 && duration < 0xffffffff) {
            movieDurationSec = duration / timescale;
          }
        } else if (version === 1 && pStart + 32 <= boxEnd) {
          const timescale = view.getUint32(pStart + 20, false);
          const duration = readUint64BE(view, pStart + 24);
          if (timescale > 0 && duration > 0) {
            movieDurationSec = duration / timescale;
          }
        }
      }
    } else if (boxType === "trak") {
      const track = {
        tkhdWidth: 0,
        tkhdHeight: 0,
        stsdWidth: 0,
        stsdHeight: 0,
        handlerType: "",
        isVideo: false,
        isAudio: false,
        durationSec: 0,
        avgBitrate: 0,
        maxBitrate: 0,
      };

      walkMp4Boxes(bytes, view, pStart, boxEnd, (tType, tpStart, tbEnd) => {
        const tEnd = Math.min(tbEnd, boxEnd);
        if (tType === "tkhd" && tpStart + 84 <= tEnd) {
          const version = bytes[tpStart];
          const wOff = version === 1 ? tpStart + 88 : tpStart + 76;
          const hOff = wOff + 4;
          if (hOff + 4 <= tEnd) {
            const w = Math.round(view.getUint32(wOff, false) / 65536);
            const h = Math.round(view.getUint32(hOff, false) / 65536);
            if (w > 0 && h > 0) {
              track.tkhdWidth = w;
              track.tkhdHeight = h;
            }
          }
        } else if (tType === "mdia") {
          walkMp4Boxes(bytes, view, tpStart, tEnd, (mType, mpStart, mbEnd) => {
            const mEnd = Math.min(mbEnd, tEnd);
            if (mType === "mdhd") {
              if (mpStart + 20 <= mEnd) {
                const version = bytes[mpStart];
                if (version === 0 && mpStart + 20 <= mEnd) {
                  const timescale = view.getUint32(mpStart + 12, false);
                  const duration = view.getUint32(mpStart + 16, false);
                  if (timescale > 0 && duration > 0 && duration < 0xffffffff) {
                    track.durationSec = duration / timescale;
                  }
                } else if (version === 1 && mpStart + 32 <= mEnd) {
                  const timescale = view.getUint32(mpStart + 20, false);
                  const duration = readUint64BE(view, mpStart + 24);
                  if (timescale > 0 && duration > 0) {
                    track.durationSec = duration / timescale;
                  }
                }
              }
            } else if (mType === "hdlr" && mpStart + 12 <= mEnd) {
              track.handlerType = readAscii(bytes, mpStart + 8, 4);
              if (track.handlerType === "vide") track.isVideo = true;
              if (track.handlerType === "soun") track.isAudio = true;
            } else if (mType === "minf") {
              walkMp4Boxes(bytes, view, mpStart, mEnd, (minfType, minfStart, minfBoxEnd) => {
                if (minfType === "stbl") {
                  walkMp4Boxes(
                    bytes,
                    view,
                    minfStart,
                    Math.min(minfBoxEnd, mEnd),
                    (sType, spStart, sbEnd) => {
                      if (sType === "stsd") {
                        parseMp4Stsd(
                          bytes,
                          view,
                          spStart,
                          Math.min(sbEnd, mEnd),
                          track.handlerType,
                          track,
                        );
                      }
                    },
                  );
                }
              });
            }
          });
        }
      });

      if (track.isVideo || track.handlerType === "vide") {
        videoTracks.push(track);
      } else if (track.isAudio || track.handlerType === "soun") {
        audioTracks.push(track);
      }
    }
  });

  return { movieDurationSec, videoTracks, audioTracks };
}

function finalizeMp4Info(info, totalBytes) {
  let bestVideo = null;
  for (let i = 0; i < info.videoTracks.length; i += 1) {
    const t = info.videoTracks[i];
    const width = t.tkhdWidth > 0 && t.tkhdHeight > 0 ? t.tkhdWidth : t.stsdWidth;
    const height = t.tkhdWidth > 0 && t.tkhdHeight > 0 ? t.tkhdHeight : t.stsdHeight;
    const p = computeVideoQualityP(width, height);
    if (p > 0) {
      if (!bestVideo || p > computeVideoQualityP(bestVideo.width, bestVideo.height)) {
        bestVideo = { width, height, durationSec: t.durationSec || info.movieDurationSec || 0 };
      }
    }
  }

  if (bestVideo) {
    return {
      kind: "video",
      width: bestVideo.width,
      height: bestVideo.height,
      bitrateKbps: 0,
      durationSec: bestVideo.durationSec,
    };
  }

  if (info.audioTracks.length > 0 && info.videoTracks.length === 0) {
    const audio = info.audioTracks[0];
    const durationSec = audio.durationSec || info.movieDurationSec || 0;
    const bitrateBps = audio.avgBitrate || audio.maxBitrate;
    const bitrateKbps = computeAudioBitrateKbps({
      bitrateKbps: bitrateBps > 0 ? bitrateBps / 1000 : 0,
      sizeBytes: totalBytes,
      durationSec,
    });
    return {
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps,
      durationSec,
    };
  }

  return null;
}

export function parseMp4Header(bytes, totalBytes = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 8) {
    return null;
  }
  const view = makeView(bytes);
  let recognizedTop = false;
  let foundMoov = false;
  let nextMoovOffset = 0;
  let result = null;

  walkMp4Boxes(bytes, view, 0, bytes.length, (type, pStart, bEnd) => {
    if (ISOBMFF_TOP_BOXES.has(type)) {
      recognizedTop = true;
    }
    if (type === "moov" && !foundMoov) {
      foundMoov = true;
      const info = parseMp4MoovPayload(bytes, view, pStart, bEnd);
      result = finalizeMp4Info(info, totalBytes);
    } else if (type === "mdat" && !foundMoov && bEnd > bytes.length && nextMoovOffset === 0) {
      nextMoovOffset = bEnd;
    }
  });

  if (result) {
    return result;
  }
  if (recognizedTop && !foundMoov && nextMoovOffset > 0) {
    return {
      kind: "unknown",
      width: 0,
      height: 0,
      bitrateKbps: 0,
      durationSec: 0,
      needRangeAt: nextMoovOffset,
    };
  }
  return null;
}

function findAndParseMoovInTail(bytes, totalBytes = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 16) {
    return null;
  }
  const view = makeView(bytes);
  for (let i = 0; i + 8 <= bytes.length; i += 1) {
    if (
      bytes[i + 4] === 0x6d && // m
      bytes[i + 5] === 0x6f && // o
      bytes[i + 6] === 0x6f && // o
      bytes[i + 7] === 0x76 // v
    ) {
      const size = view.getUint32(i, false);
      if (size >= 8 && i + 8 <= bytes.length) {
        const info = parseMp4MoovPayload(bytes, view, i + 8, Math.min(bytes.length, i + size));
        const res = finalizeMp4Info(info, totalBytes);
        if (res) {
          return res;
        }
      }
    }
  }
  return null;
}

function readEbmlVintId(bytes, pos, end) {
  if (pos >= end) {
    return null;
  }
  const first = bytes[pos];
  let len = 0;
  for (let i = 0; i < 4; i += 1) {
    if (first & (0x80 >> i)) {
      len = i + 1;
      break;
    }
  }
  if (len === 0 || pos + len > end) {
    return null;
  }
  let id = 0;
  for (let i = 0; i < len; i += 1) {
    id = id * 256 + bytes[pos + i];
  }
  return { id, nextPos: pos + len };
}

function readEbmlVintSize(bytes, pos, end) {
  if (pos >= end) {
    return null;
  }
  const first = bytes[pos];
  let len = 0;
  for (let i = 0; i < 8; i += 1) {
    if (first & (0x80 >> i)) {
      len = i + 1;
      break;
    }
  }
  if (len === 0 || pos + len > end) {
    return null;
  }
  const mask = len === 8 ? 0 : (1 << (8 - len)) - 1;
  let value = first & mask;
  let allOnes = value === mask;
  for (let i = 1; i < len; i += 1) {
    const b = bytes[pos + i];
    if (b !== 0xff) {
      allOnes = false;
    }
    value = value * 256 + b;
  }
  return { size: allOnes ? -1 : value, nextPos: pos + len };
}

function readEbmlUint(bytes, pos, size) {
  if (size <= 0 || size > 8 || pos + size > bytes.length) {
    return 0;
  }
  let value = 0;
  for (let i = 0; i < size; i += 1) {
    value = value * 256 + bytes[pos + i];
  }
  return value;
}

function readEbmlFloat(view, pos, size) {
  if (size === 4 && pos + 4 <= view.byteLength) {
    return view.getFloat32(pos, false);
  }
  if (size === 8 && pos + 8 <= view.byteLength) {
    return view.getFloat64(pos, false);
  }
  return 0;
}

export function parseEbmlHeader(bytes, totalBytes = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 16) {
    return null;
  }
  if (
    bytes[0] !== 0x1a ||
    bytes[1] !== 0x45 ||
    bytes[2] !== 0xdf ||
    bytes[3] !== 0xa3
  ) {
    return null;
  }

  const view = makeView(bytes);
  let timestampScale = 1_000_000;
  let durationRaw = 0;
  let hasVideo = false;
  let hasAudio = false;
  let pixelWidth = 0;
  let pixelHeight = 0;
  let displayWidth = 0;
  let displayHeight = 0;

  let pos = 0;
  let iters = 0;
  const end = bytes.length;

  const parseInfo = (start, infoEnd) => {
    let p = start;
    let c = 0;
    while (p < infoEnd && c < MAX_EBML_ITERATIONS) {
      c += 1;
      const idInfo = readEbmlVintId(bytes, p, infoEnd);
      if (!idInfo) break;
      const szInfo = readEbmlVintSize(bytes, idInfo.nextPos, infoEnd);
      if (!szInfo || szInfo.size < 0) break;
      const dataStart = szInfo.nextPos;
      const dataEnd = Math.min(infoEnd, dataStart + szInfo.size);
      if (idInfo.id === 0x2ad7b1) {
        const ts = readEbmlUint(bytes, dataStart, szInfo.size);
        if (ts > 0) timestampScale = ts;
      } else if (idInfo.id === 0x4489) {
        const d = readEbmlFloat(view, dataStart, szInfo.size);
        if (Number.isFinite(d) && d > 0) durationRaw = d;
      }
      if (dataEnd <= p) break;
      p = dataEnd;
    }
  };

  const parseVideoBlock = (start, vEnd) => {
    let p = start;
    let c = 0;
    while (p < vEnd && c < 64) {
      c += 1;
      const idInfo = readEbmlVintId(bytes, p, vEnd);
      if (!idInfo) break;
      const szInfo = readEbmlVintSize(bytes, idInfo.nextPos, vEnd);
      if (!szInfo || szInfo.size < 0) break;
      const dataStart = szInfo.nextPos;
      const dataEnd = Math.min(vEnd, dataStart + szInfo.size);
      if (idInfo.id === 0xb0) pixelWidth = readEbmlUint(bytes, dataStart, szInfo.size);
      else if (idInfo.id === 0xba) pixelHeight = readEbmlUint(bytes, dataStart, szInfo.size);
      else if (idInfo.id === 0x54b0) displayWidth = readEbmlUint(bytes, dataStart, szInfo.size);
      else if (idInfo.id === 0x54ba) displayHeight = readEbmlUint(bytes, dataStart, szInfo.size);
      if (dataEnd <= p) break;
      p = dataEnd;
    }
  };

  const parseTrackEntry = (start, tEnd) => {
    let p = start;
    let c = 0;
    let trackType = 0;
    while (p < tEnd && c < 128) {
      c += 1;
      const idInfo = readEbmlVintId(bytes, p, tEnd);
      if (!idInfo) break;
      const szInfo = readEbmlVintSize(bytes, idInfo.nextPos, tEnd);
      if (!szInfo || szInfo.size < 0) break;
      const dataStart = szInfo.nextPos;
      const dataEnd = Math.min(tEnd, dataStart + szInfo.size);
      if (idInfo.id === 0x83) {
        trackType = readEbmlUint(bytes, dataStart, szInfo.size);
        if (trackType === 1) hasVideo = true;
        else if (trackType === 2) hasAudio = true;
      } else if (idInfo.id === 0xe0) {
        hasVideo = true;
        parseVideoBlock(dataStart, dataEnd);
      }
      if (dataEnd <= p) break;
      p = dataEnd;
    }
  };

  const parseTracks = (start, tracksEnd) => {
    let p = start;
    let c = 0;
    while (p < tracksEnd && c < MAX_EBML_ITERATIONS) {
      c += 1;
      const idInfo = readEbmlVintId(bytes, p, tracksEnd);
      if (!idInfo) break;
      const szInfo = readEbmlVintSize(bytes, idInfo.nextPos, tracksEnd);
      if (!szInfo || szInfo.size < 0) break;
      const dataStart = szInfo.nextPos;
      const dataEnd = Math.min(tracksEnd, dataStart + szInfo.size);
      if (idInfo.id === 0xae) {
        parseTrackEntry(dataStart, dataEnd);
      }
      if (dataEnd <= p) break;
      p = dataEnd;
    }
  };

  while (pos < end && iters < MAX_EBML_ITERATIONS) {
    iters += 1;
    const idInfo = readEbmlVintId(bytes, pos, end);
    if (!idInfo) break;
    const szInfo = readEbmlVintSize(bytes, idInfo.nextPos, end);
    if (!szInfo) break;
    const dataStart = szInfo.nextPos;

    if (idInfo.id === 0x18538067) {
      // Segment: descend directly
      pos = dataStart;
      continue;
    }
    if (idInfo.id === 0x1f43b675) {
      // Cluster: stop scanning header
      break;
    }
    if (szInfo.size < 0) {
      break;
    }
    const dataEnd = Math.min(end, dataStart + szInfo.size);
    if (idInfo.id === 0x1549a966) {
      parseInfo(dataStart, dataEnd);
    } else if (idInfo.id === 0x1654ae6b) {
      parseTracks(dataStart, dataEnd);
    }
    if (dataEnd <= pos) break;
    pos = dataEnd;
  }

  const durationSec = durationRaw > 0 ? (durationRaw * timestampScale) / 1e9 : 0;
  const width = pixelWidth > 0 && pixelHeight > 0 ? pixelWidth : displayWidth;
  const height = pixelWidth > 0 && pixelHeight > 0 ? pixelHeight : displayHeight;

  if (hasVideo && computeVideoQualityP(width, height) > 0) {
    return {
      kind: "video",
      width,
      height,
      bitrateKbps: 0,
      durationSec,
    };
  }

  if (hasAudio && !hasVideo) {
    const bitrateKbps = computeAudioBitrateKbps({
      sizeBytes: totalBytes,
      durationSec,
    });
    return {
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps,
      durationSec,
    };
  }

  return null;
}

function parseMp3FrameHeader(bytes, offset) {
  if (offset + 4 > bytes.length) {
    return null;
  }
  const b0 = bytes[offset];
  const b1 = bytes[offset + 1];
  const b2 = bytes[offset + 2];
  const b3 = bytes[offset + 3];

  if (b0 !== 0xff || (b1 & 0xe0) !== 0xe0) {
    return null;
  }
  const version = (b1 >> 3) & 0x03; // 3=MPEG1, 2=MPEG2, 0=MPEG2.5
  const layer = (b1 >> 1) & 0x03; // 3=L1, 2=L2, 1=L3
  const bitrateIdx = (b2 >> 4) & 0x0f;
  const sampleRateIdx = (b2 >> 2) & 0x03;
  const padding = (b2 >> 1) & 0x01;
  const channelMode = (b3 >> 6) & 0x03; // 3=mono

  if (version === 1 || layer === 0 || bitrateIdx === 0 || bitrateIdx === 15 || sampleRateIdx === 3) {
    return null;
  }

  const srTable = MP3_SAMPLE_RATES[version];
  const sampleRate = srTable ? srTable[sampleRateIdx] : 0;
  if (!sampleRate) {
    return null;
  }

  let bitrate = 0;
  if (version === 3) {
    if (layer === 3) bitrate = MP3_BITRATE_MPEG1_L1[bitrateIdx];
    else if (layer === 2) bitrate = MP3_BITRATE_MPEG1_L2[bitrateIdx];
    else bitrate = MP3_BITRATE_MPEG1_L3[bitrateIdx];
  } else {
    if (layer === 3) bitrate = MP3_BITRATE_MPEG2_L1[bitrateIdx];
    else bitrate = MP3_BITRATE_MPEG2_L23[bitrateIdx];
  }
  if (!bitrate) {
    return null;
  }

  let frameLength = 0;
  let samplesPerFrame = 1152;
  if (layer === 3) {
    frameLength = Math.floor(((12 * bitrate * 1000) / sampleRate + padding) * 4);
    samplesPerFrame = 384;
  } else if (layer === 2) {
    frameLength = Math.floor((144 * bitrate * 1000) / sampleRate + padding);
    samplesPerFrame = 1152;
  } else {
    // Layer III
    const coeff = version === 3 ? 144 : 72;
    frameLength = Math.floor((coeff * bitrate * 1000) / sampleRate + padding);
    samplesPerFrame = version === 3 ? 1152 : 576;
  }

  if (frameLength < 24 || frameLength > 4096) {
    return null;
  }

  const sideInfoSize = version === 3 ? (channelMode === 3 ? 17 : 32) : channelMode === 3 ? 9 : 17;

  return {
    version,
    layer,
    bitrate,
    sampleRate,
    frameLength,
    samplesPerFrame,
    sideInfoSize,
  };
}

export function parseMp3Header(bytes, totalBytes = 0, baseOffset = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 4) {
    return null;
  }
  const view = makeView(bytes);
  let start = 0;

  if (baseOffset === 0 && bytes.length >= 10 && readAscii(bytes, 0, 3) === "ID3") {
    const id3Size =
      ((bytes[6] & 0x7f) << 21) |
      ((bytes[7] & 0x7f) << 14) |
      ((bytes[8] & 0x7f) << 7) |
      (bytes[9] & 0x7f);
    const hasFooter = (bytes[5] & 0x10) !== 0;
    const audioOffset = 10 + id3Size + (hasFooter ? 10 : 0);
    if (audioOffset >= bytes.length) {
      return {
        kind: "audio",
        width: 0,
        height: 0,
        bitrateKbps: 0,
        durationSec: 0,
        needRangeAt: audioOffset,
      };
    }
    start = audioOffset;
  }

  const scanLimit = Math.min(bytes.length - 4, start + 16384);
  for (let pos = start; pos <= scanLimit; pos += 1) {
    const frame = parseMp3FrameHeader(bytes, pos);
    if (!frame) {
      continue;
    }

    // Reject false sync if next frame fits inside buffer and isn't valid
    const nextPos = pos + frame.frameLength;
    if (nextPos + 4 <= bytes.length) {
      const nextFrame = parseMp3FrameHeader(bytes, nextPos);
      if (!nextFrame) {
        continue;
      }
    }

    // Check Xing / Info VBR header
    const xingOff = pos + 4 + frame.sideInfoSize;
    if (xingOff + 8 <= bytes.length) {
      const tag = readAscii(bytes, xingOff, 4);
      if (tag === "Xing" || tag === "Info") {
        const flags = view.getUint32(xingOff + 4, false);
        let cursor = xingOff + 8;
        let frames = 0;
        let headerBytes = 0;
        if (flags & 0x01) {
          if (cursor + 4 <= bytes.length) {
            frames = view.getUint32(cursor, false);
          }
          cursor += 4;
        }
        if (flags & 0x02) {
          if (cursor + 4 <= bytes.length) {
            headerBytes = view.getUint32(cursor, false);
          }
        }
        if (frames > 0) {
          const durationSec = (frames * frame.samplesPerFrame) / frame.sampleRate;
          const absPos = baseOffset + pos;
          const audioBytes = headerBytes || (totalBytes > absPos ? totalBytes - absPos : 0);
          const kbps = computeAudioBitrateKbps({ sizeBytes: audioBytes, durationSec });
          if (kbps > 0) {
            return {
              kind: "audio",
              width: 0,
              height: 0,
              bitrateKbps: kbps,
              durationSec,
            };
          }
        }
      }
    }

    // Check VBRI header
    const vbriOff = pos + 36;
    if (vbriOff + 18 <= bytes.length && readAscii(bytes, vbriOff, 4) === "VBRI") {
      const headerBytes = view.getUint32(vbriOff + 10, false);
      const frames = view.getUint32(vbriOff + 14, false);
      if (frames > 0) {
        const durationSec = (frames * frame.samplesPerFrame) / frame.sampleRate;
        const absPos = baseOffset + pos;
        const audioBytes = headerBytes || (totalBytes > absPos ? totalBytes - absPos : 0);
        const kbps = computeAudioBitrateKbps({ sizeBytes: audioBytes, durationSec });
        if (kbps > 0) {
          return {
            kind: "audio",
            width: 0,
            height: 0,
            bitrateKbps: kbps,
            durationSec,
          };
        }
      }
    }

    // Sample up to 20 consecutive valid frames
    let sampled = 1;
    let totalBitrate = frame.bitrate;
    let allSame = true;
    let cur = nextPos;
    while (sampled < 20 && cur + 4 <= bytes.length) {
      const f = parseMp3FrameHeader(bytes, cur);
      if (!f) {
        break;
      }
      sampled += 1;
      totalBitrate += f.bitrate;
      if (f.bitrate !== frame.bitrate) {
        allSame = false;
      }
      cur += f.frameLength;
    }

    if (sampled >= 2) {
      const kbps = allSame ? frame.bitrate : Math.round(totalBitrate / sampled);
      const validKbps = computeAudioBitrateKbps({ bitrateKbps: kbps });
      if (validKbps > 0) {
        return {
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps: validKbps,
          durationSec: 0,
        };
      }
    }
  }

  return null;
}

export function parseAdtsHeader(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 14) {
    return null;
  }
  const scanLimit = Math.min(bytes.length - 7, 1024);
  for (let start = 0; start <= scanLimit; start += 1) {
    let pos = start;
    let frameCount = 0;
    let totalFrameBytes = 0;
    let sampleRate = 0;

    while (frameCount < 64 && pos + 7 <= bytes.length) {
      const b0 = bytes[pos];
      const b1 = bytes[pos + 1];
      const b2 = bytes[pos + 2];
      const b3 = bytes[pos + 3];
      const b4 = bytes[pos + 4];
      const b5 = bytes[pos + 5];

      if (b0 !== 0xff || (b1 & 0xf6) !== 0xf0) {
        break;
      }
      const srIdx = (b2 >> 2) & 0x0f;
      if (srIdx >= ADTS_SAMPLE_RATES.length) {
        break;
      }
      const sr = ADTS_SAMPLE_RATES[srIdx];
      const frameLen = ((b3 & 0x03) << 11) | (b4 << 3) | ((b5 >> 5) & 0x07);
      if (frameLen < 7) {
        break;
      }
      if (frameCount === 0) {
        sampleRate = sr;
      } else if (sr !== sampleRate) {
        break;
      }
      frameCount += 1;
      totalFrameBytes += frameLen;
      pos += frameLen;
    }

    if (frameCount >= 2 && sampleRate > 0) {
      const durationSec = (frameCount * 1024) / sampleRate;
      const kbps = computeAudioBitrateKbps({ sizeBytes: totalFrameBytes, durationSec });
      if (kbps > 0) {
        return {
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps: kbps,
          durationSec: 0,
        };
      }
    }
  }
  return null;
}

export function parseWavHeader(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 28) {
    return null;
  }
  if (readAscii(bytes, 0, 4) !== "RIFF" || readAscii(bytes, 8, 4) !== "WAVE") {
    return null;
  }
  const view = makeView(bytes);
  let pos = 12;
  let iters = 0;
  while (pos + 8 <= bytes.length && iters < 64) {
    iters += 1;
    const chunkId = readAscii(bytes, pos, 4);
    const chunkSize = view.getUint32(pos + 4, true);
    const dataOff = pos + 8;
    if (chunkId === "fmt " && chunkSize >= 16 && dataOff + 12 <= bytes.length) {
      const byteRate = view.getUint32(dataOff + 8, true);
      const kbps = computeAudioBitrateKbps({ bitrateKbps: (byteRate * 8) / 1000 });
      if (kbps > 0) {
        return {
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps: kbps,
          durationSec: 0,
        };
      }
      return null;
    }
    const step = chunkSize + (chunkSize & 1);
    if (step < 0 || dataOff + step <= pos) {
      break;
    }
    pos = dataOff + step;
  }
  return null;
}

export function parseFlacHeader(bytes, totalBytes = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 42) {
    return null;
  }
  if (readAscii(bytes, 0, 4) !== "fLaC") {
    return null;
  }
  const blockType = bytes[4] & 0x7f;
  const blockLen = (bytes[5] << 16) | (bytes[6] << 8) | bytes[7];
  if (blockType !== 0 || blockLen < 34) {
    return null;
  }
  const view = makeView(bytes);
  const s = 8;
  const sampleRate = (bytes[s + 10] << 12) | (bytes[s + 11] << 4) | (bytes[s + 12] >> 4);
  const totalSamples =
    (bytes[s + 13] & 0x0f) * 0x100000000 + view.getUint32(s + 14, false);

  if (sampleRate <= 0 || totalSamples <= 0) {
    return null;
  }
  const durationSec = totalSamples / sampleRate;
  const bitrateKbps = computeAudioBitrateKbps({ sizeBytes: totalBytes, durationSec });
  return {
    kind: "audio",
    width: 0,
    height: 0,
    bitrateKbps,
    durationSec,
  };
}

export function parseOggHeader(bytes, totalBytes = 0) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 28) {
    return null;
  }
  if (readAscii(bytes, 0, 4) !== "OggS") {
    return null;
  }
  const pageSegments = bytes[26];
  const payloadOff = 27 + pageSegments;
  if (payloadOff + 8 > bytes.length) {
    return null;
  }
  const view = makeView(bytes);

  if (
    payloadOff + 24 <= bytes.length &&
    bytes[payloadOff] === 0x01 &&
    readAscii(bytes, payloadOff + 1, 6) === "vorbis"
  ) {
    const sampleRate = view.getUint32(payloadOff + 12, true);
    const bitrateNominal = view.getInt32(payloadOff + 20, true);
    if (bitrateNominal > 0) {
      const bitrateKbps = computeAudioBitrateKbps({ bitrateKbps: bitrateNominal / 1000 });
      if (bitrateKbps > 0) {
        return {
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps,
          durationSec: 0,
        };
      }
    }
    if (sampleRate > 0) {
      return {
        kind: "audio",
        width: 0,
        height: 0,
        bitrateKbps: 0,
        durationSec: 0,
        needTailForOgg: true,
        sampleRate,
        preSkip: 0,
      };
    }
  }

  if (payloadOff + 12 <= bytes.length && readAscii(bytes, payloadOff, 8) === "OpusHead") {
    const preSkip = view.getUint16(payloadOff + 10, true);
    if (totalBytes > 0 && totalBytes <= bytes.length) {
      const lastGranule = parseOggLastGranule(bytes);
      if (lastGranule > preSkip) {
        const durationSec = (lastGranule - preSkip) / 48000;
        const bitrateKbps = computeAudioBitrateKbps({ sizeBytes: totalBytes, durationSec });
        return {
          kind: "audio",
          width: 0,
          height: 0,
          bitrateKbps,
          durationSec,
        };
      }
    }
    return {
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps: 0,
      durationSec: 0,
      needTailForOgg: true,
      sampleRate: 48000,
      preSkip,
    };
  }

  return null;
}

export function parseOggLastGranule(tailBytes) {
  if (!(tailBytes instanceof Uint8Array) || tailBytes.length < 27) {
    return -1;
  }
  const view = makeView(tailBytes);
  for (let i = tailBytes.length - 27; i >= 0; i -= 1) {
    if (
      tailBytes[i] === 0x4f && // O
      tailBytes[i + 1] === 0x67 && // g
      tailBytes[i + 2] === 0x67 && // g
      tailBytes[i + 3] === 0x53 && // S
      tailBytes[i + 4] === 0
    ) {
      const g = readUint64LE(view, i + 6);
      if (g.hi === 0xffffffff && g.lo === 0xffffffff) {
        continue;
      }
      return g.value;
    }
  }
  return -1;
}

function findAmf0NumberProperty(bytes, view, limit, propName) {
  const nameLen = propName.length;
  const maxPos = Math.min(bytes.length, limit) - (2 + nameLen + 9);
  for (let i = 0; i <= maxPos; i += 1) {
    if (bytes[i] !== 0 || bytes[i + 1] !== nameLen) {
      continue;
    }
    let matched = true;
    for (let j = 0; j < nameLen; j += 1) {
      if (bytes[i + 2 + j] !== propName.charCodeAt(j)) {
        matched = false;
        break;
      }
    }
    if (matched && bytes[i + 2 + nameLen] === 0x00) {
      const val = view.getFloat64(i + 3 + nameLen, false);
      if (Number.isFinite(val) && val > 0) {
        return val;
      }
    }
  }
  return 0;
}

export function parseFlvHeader(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 32) {
    return null;
  }
  if (readAscii(bytes, 0, 3) !== "FLV") {
    return null;
  }
  const view = makeView(bytes);
  const limit = Math.min(bytes.length, 4096);
  const width = Math.round(findAmf0NumberProperty(bytes, view, limit, "width"));
  const height = Math.round(findAmf0NumberProperty(bytes, view, limit, "height"));
  if (computeVideoQualityP(width, height) > 0) {
    return {
      kind: "video",
      width,
      height,
      bitrateKbps: 0,
      durationSec: 0,
    };
  }
  const audioDataRate = findAmf0NumberProperty(bytes, view, limit, "audiodatarate");
  const bitrateKbps = computeAudioBitrateKbps({ bitrateKbps: audioDataRate });
  if (bitrateKbps > 0) {
    return {
      kind: "audio",
      width: 0,
      height: 0,
      bitrateKbps,
      durationSec: 0,
    };
  }
  return null;
}

class BitReader {
  constructor(bytes, startOffset = 0) {
    this.bytes = bytes;
    this.bitPos = startOffset * 8;
    this.totalBits = bytes.length * 8;
  }

  hasBits(n) {
    return this.bitPos + n <= this.totalBits;
  }

  u(n) {
    let val = 0;
    for (let i = 0; i < n; i += 1) {
      if (this.bitPos >= this.totalBits) {
        return val;
      }
      const byteIdx = this.bitPos >> 3;
      const shift = 7 - (this.bitPos & 7);
      val = val * 2 + ((this.bytes[byteIdx] >> shift) & 1);
      this.bitPos += 1;
    }
    return val;
  }

  ue() {
    let zeros = 0;
    while (this.bitPos < this.totalBits && this.u(1) === 0) {
      zeros += 1;
      if (zeros > 31) {
        return 0;
      }
    }
    if (zeros === 0) {
      return 0;
    }
    return (1 << zeros) - 1 + this.u(zeros);
  }

  se() {
    const codeNum = this.ue();
    return (codeNum & 1) ? (codeNum + 1) >> 1 : -(codeNum >> 1);
  }
}

function stripEmulationPrevention(bytes, start = 0) {
  const out = [];
  for (let i = start; i < bytes.length; i += 1) {
    if (
      i + 2 < bytes.length &&
      bytes[i] === 0 &&
      bytes[i + 1] === 0 &&
      bytes[i + 2] === 3
    ) {
      out.push(0, 0);
      i += 2;
    } else {
      out.push(bytes[i]);
    }
  }
  return new Uint8Array(out);
}

function skipH264ScalingList(br, size) {
  let lastScale = 8;
  let nextScale = 8;
  for (let j = 0; j < size; j += 1) {
    if (nextScale !== 0) {
      const delta = br.se();
      nextScale = (lastScale + delta + 256) % 256;
    }
    lastScale = nextScale === 0 ? lastScale : nextScale;
  }
}

export function parseH264SpsDimensions(spsBytes) {
  if (!(spsBytes instanceof Uint8Array) || spsBytes.length < 4) {
    return null;
  }
  const hasNalHeader = (spsBytes[0] & 0x1f) === 7;
  const rbsp = stripEmulationPrevention(spsBytes, hasNalHeader ? 1 : 0);
  if (rbsp.length < 3) {
    return null;
  }

  const br = new BitReader(rbsp, 0);
  const profileIdc = br.u(8);
  br.u(8); // constraint_set flags + reserved
  br.u(8); // level_idc
  br.ue(); // seq_parameter_set_id

  let chromaFormatIdc = 1;
  let separateColourPlaneFlag = 0;

  if (HIGH_PROFILE_IDCS.has(profileIdc)) {
    chromaFormatIdc = br.ue();
    if (chromaFormatIdc === 3) {
      separateColourPlaneFlag = br.u(1);
    }
    br.ue(); // bit_depth_luma_minus8
    br.ue(); // bit_depth_chroma_minus8
    br.u(1); // qpprime_y_zero_transform_bypass_flag
    const seqScalingMatrixPresent = br.u(1);
    if (seqScalingMatrixPresent) {
      const count = chromaFormatIdc !== 3 ? 8 : 12;
      for (let i = 0; i < count; i += 1) {
        if (br.u(1)) {
          skipH264ScalingList(br, i < 6 ? 16 : 64);
        }
      }
    }
  }

  br.ue(); // log2_max_frame_num_minus4
  const picOrderCntType = br.ue();
  if (picOrderCntType === 0) {
    br.ue(); // log2_max_pic_order_cnt_lsb_minus4
  } else if (picOrderCntType === 1) {
    br.u(1); // delta_pic_order_always_zero_flag
    br.se(); // offset_for_non_ref_pic
    br.se(); // offset_for_top_to_bottom_field
    const numRef = br.ue();
    for (let i = 0; i < Math.min(numRef, 256); i += 1) {
      br.se();
    }
  }

  br.ue(); // max_num_ref_frames
  br.u(1); // gaps_in_frame_num_value_allowed_flag
  const picWidthInMbsMinus1 = br.ue();
  const picHeightInMapUnitsMinus1 = br.ue();
  const frameMbsOnlyFlag = br.u(1);
  if (!frameMbsOnlyFlag) {
    br.u(1); // mb_adaptive_frame_field_flag
  }
  br.u(1); // direct_8x8_inference_flag
  const frameCroppingFlag = br.u(1);

  let cropLeft = 0;
  let cropRight = 0;
  let cropTop = 0;
  let cropBottom = 0;
  if (frameCroppingFlag) {
    cropLeft = br.ue();
    cropRight = br.ue();
    cropTop = br.ue();
    cropBottom = br.ue();
  }

  const chromaArrayType = separateColourPlaneFlag === 1 ? 0 : chromaFormatIdc;
  let cropUnitX = 1;
  let cropUnitY = 2 - frameMbsOnlyFlag;
  if (chromaArrayType !== 0) {
    const subWidthC = chromaFormatIdc === 1 || chromaFormatIdc === 2 ? 2 : 1;
    const subHeightC = chromaFormatIdc === 1 ? 2 : 1;
    cropUnitX = subWidthC;
    cropUnitY = subHeightC * (2 - frameMbsOnlyFlag);
  }

  const width = (picWidthInMbsMinus1 + 1) * 16 - (cropLeft + cropRight) * cropUnitX;
  const height =
    (2 - frameMbsOnlyFlag) * (picHeightInMapUnitsMinus1 + 1) * 16 -
    (cropTop + cropBottom) * cropUnitY;

  if (width >= 64 && width <= 8192 && height >= 64 && height <= 8192) {
    return { width, height };
  }
  return null;
}

function getTsPacketPayload(bytes, pktStart) {
  const pusi = (bytes[pktStart + 1] & 0x40) !== 0;
  const pid = ((bytes[pktStart + 1] & 0x1f) << 8) | bytes[pktStart + 2];
  const afc = (bytes[pktStart + 3] >> 4) & 0x03;
  if (afc === 0 || afc === 2) {
    return { pid, pusi, payload: null };
  }
  let off = pktStart + 4;
  if (afc === 3) {
    const adaptLen = bytes[off];
    off += 1 + adaptLen;
  }
  const pktEnd = pktStart + 188;
  if (off >= pktEnd) {
    return { pid, pusi, payload: null };
  }
  return { pid, pusi, payload: bytes.subarray(off, pktEnd) };
}

function concatChunks(chunks) {
  let total = 0;
  for (let i = 0; i < chunks.length; i += 1) {
    total += chunks[i].length;
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (let i = 0; i < chunks.length; i += 1) {
    out.set(chunks[i], offset);
    offset += chunks[i].length;
  }
  return out;
}

function stripPesHeader(pes) {
  if (
    pes.length < 9 ||
    pes[0] !== 0x00 ||
    pes[1] !== 0x00 ||
    pes[2] !== 0x01
  ) {
    return null;
  }
  const headerDataLen = pes[8];
  const payloadStart = 9 + headerDataLen;
  if (payloadStart >= pes.length) {
    return null;
  }
  return pes.subarray(payloadStart);
}

function findH264SpsInAnnexB(annexB) {
  let i = 0;
  const len = annexB.length;
  while (i + 4 < len) {
    let scLen = 0;
    if (annexB[i] === 0 && annexB[i + 1] === 0 && annexB[i + 2] === 1) {
      scLen = 3;
    } else if (
      annexB[i] === 0 &&
      annexB[i + 1] === 0 &&
      annexB[i + 2] === 0 &&
      annexB[i + 3] === 1
    ) {
      scLen = 4;
    }
    if (scLen === 0) {
      i += 1;
      continue;
    }
    const nalStart = i + scLen;
    if (nalStart >= len) {
      break;
    }
    const nalType = annexB[nalStart] & 0x1f;
    if (nalType === 7) {
      let nalEnd = len;
      for (let j = nalStart + 1; j + 3 < len; j += 1) {
        if (
          annexB[j] === 0 &&
          annexB[j + 1] === 0 &&
          (annexB[j + 2] === 1 || (annexB[j + 2] === 0 && annexB[j + 3] === 1))
        ) {
          nalEnd = j;
          break;
        }
      }
      return annexB.subarray(nalStart, nalEnd);
    }
    i = nalStart + 1;
  }
  return null;
}

export function parseHevcSpsDimensions(spsBytes) {
  if (!(spsBytes instanceof Uint8Array) || spsBytes.length < 16) {
    return null;
  }
  const nalType = (spsBytes[0] >> 1) & 0x3f;
  if (nalType !== 33) {
    return null;
  }
  const rbsp = stripEmulationPrevention(spsBytes, 2);
  if (rbsp.length < 14) {
    return null;
  }

  const br = new BitReader(rbsp, 0);
  br.u(4); // sps_video_parameter_set_id
  const maxSubLayersMinus1 = br.u(3);
  br.u(1); // sps_temporal_id_nesting_flag

  // profile_tier_level(1, maxSubLayersMinus1)
  br.u(8); // general_profile_space(2), general_tier_flag(1), general_profile_idc(5)
  br.u(32); // general_profile_compatibility_flag[0..31]
  // 48 constraint/reserved bits
  br.u(32);
  br.u(16);
  br.u(8); // general_level_idc

  const subLayerProfilePresent = [];
  const subLayerLevelPresent = [];
  for (let i = 0; i < maxSubLayersMinus1; i += 1) {
    subLayerProfilePresent.push(br.u(1));
    subLayerLevelPresent.push(br.u(1));
  }
  if (maxSubLayersMinus1 > 0) {
    for (let i = maxSubLayersMinus1; i < 8; i += 1) {
      br.u(2);
    }
  }
  for (let i = 0; i < maxSubLayersMinus1; i += 1) {
    if (subLayerProfilePresent[i]) {
      br.u(32);
      br.u(32);
      br.u(24);
    }
    if (subLayerLevelPresent[i]) {
      br.u(8);
    }
  }

  br.ue(); // sps_seq_parameter_set_id
  const chromaFormatIdc = br.ue();
  if (chromaFormatIdc === 3) {
    br.u(1); // separate_colour_plane_flag
  }
  const picWidth = br.ue();
  const picHeight = br.ue();
  const conformanceWindowFlag = br.u(1);

  let cropLeft = 0;
  let cropRight = 0;
  let cropTop = 0;
  let cropBottom = 0;
  if (conformanceWindowFlag) {
    cropLeft = br.ue();
    cropRight = br.ue();
    cropTop = br.ue();
    cropBottom = br.ue();
  }

  const subWidthC = chromaFormatIdc === 1 || chromaFormatIdc === 2 ? 2 : 1;
  const subHeightC = chromaFormatIdc === 1 ? 2 : 1;
  const width = picWidth - (cropLeft + cropRight) * subWidthC;
  const height = picHeight - (cropTop + cropBottom) * subHeightC;

  if (width >= 64 && width <= 8192 && height >= 64 && height <= 8192) {
    return { width, height };
  }
  return null;
}

function findHevcSpsInAnnexB(annexB) {
  let i = 0;
  const len = annexB.length;
  while (i + 5 < len) {
    let scLen = 0;
    if (annexB[i] === 0 && annexB[i + 1] === 0 && annexB[i + 2] === 1) {
      scLen = 3;
    } else if (
      annexB[i] === 0 &&
      annexB[i + 1] === 0 &&
      annexB[i + 2] === 0 &&
      annexB[i + 3] === 1
    ) {
      scLen = 4;
    }
    if (scLen === 0) {
      i += 1;
      continue;
    }
    const nalStart = i + scLen;
    if (nalStart + 1 >= len) {
      break;
    }
    const nalType = (annexB[nalStart] >> 1) & 0x3f;
    if (nalType === 33) {
      let nalEnd = len;
      for (let j = nalStart + 2; j + 3 < len; j += 1) {
        if (
          annexB[j] === 0 &&
          annexB[j + 1] === 0 &&
          (annexB[j + 2] === 1 || (annexB[j + 2] === 0 && annexB[j + 3] === 1))
        ) {
          nalEnd = j;
          break;
        }
      }
      return annexB.subarray(nalStart, nalEnd);
    }
    i = nalStart + 1;
  }
  return null;
}

function findMpegTsSyncOffset(bytes, maxScan = 4096) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 377) {
    return -1;
  }
  const limit = Math.min(maxScan, bytes.length - 377);
  for (let off = 0; off <= limit; off += 1) {
    if (bytes[off] === 0x47 && bytes[off + 188] === 0x47 && bytes[off + 376] === 0x47) {
      return off;
    }
  }
  return -1;
}

export function parseMpegTsHeader(rawBytes) {
  const syncOffset = findMpegTsSyncOffset(rawBytes);
  if (syncOffset < 0) {
    return null;
  }
  const bytes = syncOffset === 0 ? rawBytes : rawBytes.subarray(syncOffset);

  let pmtPid = -1;
  let videoPid = -1;
  let videoStreamType = 0;
  let audioPid = -1;
  let audioType = 0;

  const pktCount = Math.floor(bytes.length / 188);

  // Pass 1: Locate PAT -> PMT PID -> Video/Audio PIDs
  for (let i = 0; i < pktCount; i += 1) {
    const { pid, pusi, payload } = getTsPacketPayload(bytes, i * 188);
    if (!payload) continue;

    if (pid === 0 && pmtPid < 0 && pusi) {
      const pointer = payload[0];
      const sec = payload.subarray(1 + pointer);
      if (sec.length >= 12 && sec[0] === 0x00) {
        const sectionLen = ((sec[1] & 0x0f) << 8) | sec[2];
        const secEnd = Math.min(sec.length, 3 + sectionLen - 4);
        for (let j = 8; j + 4 <= secEnd; j += 4) {
          const progNum = (sec[j] << 8) | sec[j + 1];
          const pPid = ((sec[j + 2] & 0x1f) << 8) | sec[j + 3];
          if (progNum !== 0) {
            pmtPid = pPid;
            break;
          }
        }
      }
    } else if (pmtPid >= 0 && pid === pmtPid && pusi && videoPid < 0 && audioPid < 0) {
      const pointer = payload[0];
      const sec = payload.subarray(1 + pointer);
      if (sec.length >= 12 && sec[0] === 0x02) {
        const sectionLen = ((sec[1] & 0x0f) << 8) | sec[2];
        const progInfoLen = ((sec[10] & 0x0f) << 8) | sec[11];
        const secEnd = Math.min(sec.length, 3 + sectionLen - 4);
        let j = 12 + progInfoLen;
        while (j + 5 <= secEnd) {
          const streamType = sec[j];
          const esPid = ((sec[j + 1] & 0x1f) << 8) | sec[j + 2];
          const esInfoLen = ((sec[j + 3] & 0x0f) << 8) | sec[j + 4];
          if ((streamType === 0x1b || streamType === 0x24) && videoPid < 0) {
            videoPid = esPid;
            videoStreamType = streamType;
          } else if (
            (streamType === 0x0f || streamType === 0x03 || streamType === 0x04) &&
            audioPid < 0
          ) {
            audioPid = esPid;
            audioType = streamType;
          }
          j += 5 + esInfoLen;
        }
      }
    }
    if (videoPid >= 0 || (pmtPid >= 0 && audioPid >= 0 && i > 64)) {
      if (videoPid >= 0) break;
    }
  }

  const parseVideoEs = (es) => {
    if (!es) {
      return null;
    }
    if (videoStreamType === 0x24) {
      const sps = findHevcSpsInAnnexB(es);
      return sps ? parseHevcSpsDimensions(sps) : null;
    }
    const sps = findH264SpsInAnnexB(es);
    return sps ? parseH264SpsDimensions(sps) : null;
  };

  // Pass 2: Reassemble video PES and extract H.264 / HEVC SPS
  if (videoPid >= 0) {
    const chunks = [];
    let started = false;
    for (let i = 0; i < pktCount; i += 1) {
      const { pid, pusi, payload } = getTsPacketPayload(bytes, i * 188);
      if (pid !== videoPid || !payload) continue;
      if (pusi) {
        if (started && chunks.length > 0) {
          const dims = parseVideoEs(stripPesHeader(concatChunks(chunks)));
          if (dims) {
            return {
              kind: "video",
              width: dims.width,
              height: dims.height,
              bitrateKbps: 0,
              durationSec: 0,
            };
          }
          chunks.length = 0;
        }
        started = true;
      }
      if (started) {
        chunks.push(payload);
      }
    }
    if (chunks.length > 0) {
      const dims = parseVideoEs(stripPesHeader(concatChunks(chunks)));
      if (dims) {
        return {
          kind: "video",
          width: dims.width,
          height: dims.height,
          bitrateKbps: 0,
          durationSec: 0,
        };
      }
    }
  }

  // Pass 3: Audio-only TS stream fallback
  if (videoPid < 0 && audioPid >= 0) {
    const chunks = [];
    let started = false;
    for (let i = 0; i < pktCount; i += 1) {
      const { pid, pusi, payload } = getTsPacketPayload(bytes, i * 188);
      if (pid !== audioPid || !payload) continue;
      if (pusi) {
        const es = started && chunks.length > 0 ? stripPesHeader(concatChunks(chunks)) : null;
        if (es) {
          const parsed = audioType === 0x0f ? parseAdtsHeader(es) : parseMp3Header(es);
          if (parsed && parsed.bitrateKbps > 0) {
            return parsed;
          }
        }
        started = true;
      }
      if (started) {
        if (pusi) {
          const es = stripPesHeader(payload);
          if (es) chunks.push(es);
        } else {
          chunks.push(payload);
        }
      }
    }
    if (chunks.length > 0) {
      const combined = concatChunks(chunks);
      const parsed = audioType === 0x0f ? parseAdtsHeader(combined) : parseMp3Header(combined);
      if (parsed && parsed.bitrateKbps > 0) {
        return parsed;
      }
    }
  }

  return null;
}

export function parseBinaryMediaHeader(
  bytes,
  { mimeType = "", url = "", mediaKind = "", totalBytes = 0 } = {},
) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 4) {
    return null;
  }

  const head4 = readAscii(bytes, 0, 4);
  const head3 = readAscii(bytes, 0, 3);
  const boxType = bytes.length >= 8 ? readAscii(bytes, 4, 4) : "";

  if (ISOBMFF_TOP_BOXES.has(boxType)) {
    const mp4 = parseMp4Header(bytes, totalBytes);
    if (mp4) return mp4;
  }

  if (
    bytes[0] === 0x1a &&
    bytes[1] === 0x45 &&
    bytes[2] === 0xdf &&
    bytes[3] === 0xa3
  ) {
    const ebml = parseEbmlHeader(bytes, totalBytes);
    if (ebml) return ebml;
  }

  if (head3 === "ID3") {
    const mp3 = parseMp3Header(bytes, totalBytes, 0);
    if (mp3) return mp3;
  }

  if (head4 === "OggS") {
    const ogg = parseOggHeader(bytes, totalBytes);
    if (ogg) return ogg;
  }

  if (head4 === "fLaC") {
    const flac = parseFlacHeader(bytes, totalBytes);
    if (flac) return flac;
  }

  if (head4 === "RIFF" && bytes.length >= 12 && readAscii(bytes, 8, 4) === "WAVE") {
    const wav = parseWavHeader(bytes);
    if (wav) return wav;
  }

  if (head3 === "FLV") {
    const flv = parseFlvHeader(bytes);
    if (flv) return flv;
  }

  // Scan first 4 KB for MPEG-TS sync stride (handles fake PNG/JPG/GIF-prefixed segments).
  if (findMpegTsSyncOffset(bytes) >= 0) {
    const ts = parseMpegTsHeader(bytes);
    if (ts) return ts;
  }

  // Fallback by MIME / extension / mediaKind for headerless MP3 / ADTS AAC
  const lowerMime = String(mimeType || "").toLowerCase();
  const ext = getUrlExtension(url);
  if (lowerMime.includes("aac") || ext === "aac") {
    const adts = parseAdtsHeader(bytes);
    if (adts) return adts;
  }
  if (
    lowerMime.includes("mpeg") ||
    lowerMime.includes("mp3") ||
    ext === "mp3" ||
    mediaKind === "audio"
  ) {
    const mp3 = parseMp3Header(bytes, totalBytes, 0);
    if (mp3) return mp3;
    const adts = parseAdtsHeader(bytes);
    if (adts) return adts;
  }

  return null;
}

export function needsQualityProbe(item) {
  if (!item || typeof item !== "object") {
    return false;
  }
  if (item.media_kind !== "video" && item.media_kind !== "audio") {
    return false;
  }
  if (!isHttpUrl(item.url) || isOwnAppUrl(item.url) || isGooglevideoHost(item.url)) {
    return false;
  }
  if (item.quality_source === "probe" || item.quality_source === "metadata") {
    return false;
  }
  if (item.quality_source === "hint" || item.quality_source === "player") {
    return true;
  }
  const isManifest =
    item.delivery === "manifest_ffmpeg" ||
    item.stream_type === "hls" ||
    item.stream_type === "dash";
  if (isManifest) {
    if (item.width > 0 && item.height > 0) {
      return false;
    }
    if (item.media_kind === "audio" && item.bitrate_kbps > 0) {
      return false;
    }
    return true;
  }
  if (item.media_kind === "video") {
    return computeVideoQualityP(item.width, item.height) === 0;
  }
  if (item.media_kind === "audio") {
    return (
      computeAudioBitrateKbps({
        bitrateKbps: item.bitrate_kbps,
        sizeBytes: item.size_bytes,
        durationSec: item.duration_sec,
      }) === 0
    );
  }
  return false;
}

async function attemptFetchBounded(url, reqRange, credentials, maxBytes, timeoutMs, fetchImpl) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  let reader = null;
  try {
    const res = await fetchImpl(url, {
      method: "GET",
      credentials,
      signal: controller.signal,
      headers: reqRange ? { Range: reqRange } : undefined,
    });
    if (!res) {
      return { ok: false, networkError: true, status: 0 };
    }
    if (res.status !== 200 && res.status !== 206) {
      return { ok: false, networkError: false, status: res.status };
    }
    const contentType = res.headers?.get?.("content-type") || "";
    const contentRangeTotal = parseContentRangeTotalLocal(res.headers?.get?.("content-range") || "");
    const rawLen = res.headers?.get?.("content-length") || "";
    const contentLength =
      res.status === 200 && rawLen && Number.isFinite(Number(rawLen)) && Number(rawLen) > 0
        ? Math.floor(Number(rawLen))
        : 0;
    const finalUrl = typeof res.url === "string" && res.url ? res.url : url;

    let bytes;
    if (res.body && typeof res.body.getReader === "function") {
      reader = res.body.getReader();
      const chunks = [];
      let received = 0;
      while (received < maxBytes) {
        const { done, value } = await reader.read();
        if (done || !value) {
          break;
        }
        const chunk = value instanceof Uint8Array ? value : new Uint8Array(value);
        const remaining = maxBytes - received;
        if (chunk.length > remaining) {
          chunks.push(chunk.subarray(0, remaining));
          received += remaining;
          break;
        }
        chunks.push(chunk);
        received += chunk.length;
      }
      if (received >= maxBytes) {
        try {
          reader.cancel().catch(() => {});
        } catch {
          // Ignore cancel errors.
        }
        try {
          controller.abort();
        } catch {
          // Ignore abort errors.
        }
      }
      bytes = concatChunks(chunks);
    } else if (typeof res.arrayBuffer === "function") {
      const buf = await res.arrayBuffer();
      const view = new Uint8Array(buf);
      bytes = view.length > maxBytes ? view.slice(0, maxBytes) : view;
    } else {
      return { ok: false, networkError: false, status: res.status };
    }

    return {
      ok: true,
      data: {
        status: res.status,
        bytes,
        contentType,
        contentRangeTotal,
        contentLength,
        finalUrl,
      },
    };
  } catch {
    return { ok: false, networkError: true, status: 0 };
  } finally {
    clearTimeout(timer);
    if (reader) {
      try {
        reader.releaseLock?.();
      } catch {
        // Ignore lock release errors.
      }
    }
  }
}

export async function fetchBoundedBytes(
  url,
  { range = "", maxBytes = MAX_DIRECT_PROBE_BYTES, timeoutMs = 5000, fetchImpl = globalThis.fetch } = {},
) {
  if (typeof fetchImpl !== "function" || !isHttpUrl(url)) {
    return null;
  }

  let res = await attemptFetchBounded(url, range, "include", maxBytes, timeoutMs, fetchImpl);
  if (res.ok) {
    return res.data;
  }

  if (!res.networkError && range && RANGE_REJECT_STATUSES.has(res.status)) {
    const retryNoRange = await attemptFetchBounded(url, "", "include", maxBytes, timeoutMs, fetchImpl);
    if (retryNoRange.ok) {
      return retryNoRange.data;
    }
    res = retryNoRange;
  }

  if (res.networkError) {
    const retryOmit = await attemptFetchBounded(url, range, "omit", maxBytes, timeoutMs, fetchImpl);
    if (retryOmit.ok) {
      return retryOmit.data;
    }
    if (!retryOmit.networkError && range && RANGE_REJECT_STATUSES.has(retryOmit.status)) {
      const retryOmitNoRange = await attemptFetchBounded(url, "", "omit", maxBytes, timeoutMs, fetchImpl);
      if (retryOmitNoRange.ok) {
        return retryOmitNoRange.data;
      }
    }
  }

  return null;
}

function normalizeProbeOutput(parsed, sizeBytes = 0) {
  if (!parsed || typeof parsed !== "object") {
    return null;
  }
  const width = toPositiveInt(parsed.width);
  const height = toPositiveInt(parsed.height);
  const durationSec = toPositiveNumber(parsed.durationSec);
  const safeSize = toPositiveInt(sizeBytes);

  if (parsed.kind === "video" && computeVideoQualityP(width, height) > 0) {
    return {
      kind: "video",
      width,
      height,
      bitrateKbps: 0,
      durationSec,
      sizeBytes: safeSize,
    };
  }

  if (parsed.kind === "audio") {
    const bitrateKbps = computeAudioBitrateKbps({
      bitrateKbps: parsed.bitrateKbps,
      sizeBytes: safeSize,
      durationSec,
    });
    if (bitrateKbps > 0) {
      return {
        kind: "audio",
        width: 0,
        height: 0,
        bitrateKbps,
        durationSec,
        sizeBytes: safeSize,
      };
    }
  }

  return null;
}

function formatByteRangeHeader(rangeObj, fallbackMaxBytes) {
  if (rangeObj && rangeObj.length > 0 && rangeObj.offset >= 0) {
    return `bytes=${rangeObj.offset}-${rangeObj.end}`;
  }
  return `bytes=0-${fallbackMaxBytes - 1}`;
}

export async function probeMediaQuality(
  candidate,
  { fetchImpl = globalThis.fetch, timeoutMs = 5000, preParsedHls = null, onVariantQualities = null } = {},
) {
  if (!candidate || typeof candidate !== "object" || !isHttpUrl(candidate.url)) {
    return null;
  }

  const lowerMime = String(candidate.mime_type || "").split(";", 1)[0].trim().toLowerCase();
  const ext = getUrlExtension(candidate.url);
  const isHls =
    candidate.stream_type === "hls" || ext === "m3u8" || HLS_MIME_SET.has(lowerMime);
  const isDash =
    candidate.stream_type === "dash" || ext === "mpd" || lowerMime === "application/dash+xml";

  if (isHls) {
    let hls = preParsedHls || null;
    if (!hls) {
      const resp = await fetchBoundedBytes(candidate.url, {
        maxBytes: MAX_MANIFEST_BYTES,
        timeoutMs,
        fetchImpl,
      });
      if (!resp || resp.bytes.length === 0) {
        return null;
      }
      const baseUrl = resp.finalUrl || candidate.url;
      const text = new TextDecoder("utf-8", { fatal: false }).decode(resp.bytes);
      hls = parseHlsManifestQuality(text, baseUrl);
      if (!hls) {
        return null;
      }
      if (typeof onVariantQualities === "function") {
        const variants = extractHlsVariantQualities(text, baseUrl);
        if (variants.length > 0) {
          onVariantQualities(variants);
        }
      }
    }

    if (hls.followVariantUrl) {
      const subResp = await fetchBoundedBytes(hls.followVariantUrl, {
        maxBytes: MAX_MANIFEST_BYTES,
        timeoutMs,
        fetchImpl,
      });
      if (subResp && subResp.bytes.length > 0) {
        const subBaseUrl = subResp.finalUrl || hls.followVariantUrl;
        const subText = new TextDecoder("utf-8", { fatal: false }).decode(subResp.bytes);
        const subHls = parseHlsManifestQuality(subText, subBaseUrl);
        if (subHls) {
          hls = subHls;
        }
        if (typeof onVariantQualities === "function") {
          const variants = extractHlsVariantQualities(subText, subBaseUrl);
          if (variants.length > 0) {
            onVariantQualities(variants);
          }
        }
      }
    }

    const directHls = normalizeProbeOutput(hls, 0);
    if (directHls) {
      return directHls;
    }

    if (hls.initSegmentUrl) {
      const initMax = hls.initByteRange
        ? Math.min(MAX_INIT_SEG_BYTES, hls.initByteRange.length)
        : MAX_INIT_SEG_BYTES;
      const initResp = await fetchBoundedBytes(hls.initSegmentUrl, {
        range: formatByteRangeHeader(hls.initByteRange, MAX_INIT_SEG_BYTES),
        maxBytes: initMax,
        timeoutMs,
        fetchImpl,
      });
      if (initResp && initResp.bytes.length > 0) {
        const initParsed = parseMp4Header(initResp.bytes, initResp.contentRangeTotal || 0);
        const out = normalizeProbeOutput(initParsed, 0);
        if (out) {
          return out;
        }
      }
    }

    if (hls.firstSegmentUrl) {
      const segMax = hls.firstSegmentByteRange
        ? Math.min(MAX_TS_PROBE_BYTES, hls.firstSegmentByteRange.length)
        : MAX_TS_PROBE_BYTES;
      const segResp = await fetchBoundedBytes(hls.firstSegmentUrl, {
        range: formatByteRangeHeader(hls.firstSegmentByteRange, MAX_TS_PROBE_BYTES),
        maxBytes: segMax,
        timeoutMs,
        fetchImpl,
      });
      if (segResp && segResp.bytes.length > 0) {
        const segParsed = parseBinaryMediaHeader(segResp.bytes, {
          mimeType: segResp.contentType,
          url: segResp.finalUrl || hls.firstSegmentUrl,
          mediaKind: hls.kind === "audio" ? "audio" : "",
          totalBytes: segResp.contentRangeTotal || segResp.contentLength || 0,
        });
        const out = normalizeProbeOutput(segParsed, 0);
        if (out) {
          return out;
        }
      }
    }

    return null;
  }

  if (isDash) {
    const resp = await fetchBoundedBytes(candidate.url, {
      maxBytes: MAX_MANIFEST_BYTES,
      timeoutMs,
      fetchImpl,
    });
    if (!resp || resp.bytes.length === 0) {
      return null;
    }
    const text = new TextDecoder("utf-8", { fatal: false }).decode(resp.bytes);
    const dash = parseDashManifestQuality(text);
    return normalizeProbeOutput(dash, 0);
  }

  // Direct video / audio binary header probe
  const resp = await fetchBoundedBytes(candidate.url, {
    range: `bytes=0-${MAX_DIRECT_PROBE_BYTES - 1}`,
    maxBytes: MAX_DIRECT_PROBE_BYTES,
    timeoutMs,
    fetchImpl,
  });
  if (!resp || resp.bytes.length === 0) {
    return null;
  }
  const totalBytes = resp.contentRangeTotal || resp.contentLength || toPositiveInt(candidate.size_bytes);
  const parsed = parseBinaryMediaHeader(resp.bytes, {
    mimeType: resp.contentType || candidate.mime_type || "",
    url: candidate.url,
    mediaKind: candidate.media_kind,
    totalBytes,
  });

  if (!parsed) {
    return null;
  }

  const direct = normalizeProbeOutput(parsed, totalBytes);
  if (direct) {
    return direct;
  }

  // At most one follow-up bounded Range fetch
  if (parsed.needRangeAt > 0) {
    if (ISOBMFF_TOP_BOXES.has(readAscii(resp.bytes, 4, 4))) {
      // Non-faststart MP4 moov
      if (totalBytes > 0 && parsed.needRangeAt < totalBytes) {
        const end = Math.min(totalBytes - 1, parsed.needRangeAt + MAX_MOOV_PROBE_BYTES - 1);
        const moovResp = await fetchBoundedBytes(candidate.url, {
          range: `bytes=${parsed.needRangeAt}-${end}`,
          maxBytes: MAX_MOOV_PROBE_BYTES,
          timeoutMs,
          fetchImpl,
        });
        if (moovResp && moovResp.bytes.length > 0) {
          const mp4 = parseMp4Header(moovResp.bytes, totalBytes);
          return normalizeProbeOutput(mp4, totalBytes);
        }
      } else if (totalBytes > MAX_DIRECT_PROBE_BYTES) {
        const tailStart = Math.max(0, totalBytes - MAX_MOOV_PROBE_BYTES);
        const tailResp = await fetchBoundedBytes(candidate.url, {
          range: `bytes=${tailStart}-${totalBytes - 1}`,
          maxBytes: MAX_MOOV_PROBE_BYTES,
          timeoutMs,
          fetchImpl,
        });
        if (tailResp && tailResp.bytes.length > 0) {
          const mp4 = findAndParseMoovInTail(tailResp.bytes, totalBytes);
          return normalizeProbeOutput(mp4, totalBytes);
        }
      }
    } else {
      // Large ID3v2 tag in MP3
      if (totalBytes === 0 || parsed.needRangeAt < totalBytes) {
        const end = parsed.needRangeAt + MAX_MP3_PROBE_BYTES - 1;
        const mp3Resp = await fetchBoundedBytes(candidate.url, {
          range: `bytes=${parsed.needRangeAt}-${end}`,
          maxBytes: MAX_MP3_PROBE_BYTES,
          timeoutMs,
          fetchImpl,
        });
        if (mp3Resp && mp3Resp.bytes.length > 0) {
          const mp3 = parseMp3Header(mp3Resp.bytes, totalBytes, parsed.needRangeAt);
          return normalizeProbeOutput(mp3, totalBytes);
        }
      }
    }
    return null;
  }

  if (parsed.needTailForOgg) {
    if (totalBytes > 0 && totalBytes <= resp.bytes.length) {
      const lastGranule = parseOggLastGranule(resp.bytes);
      if (lastGranule > (parsed.preSkip || 0) && parsed.sampleRate > 0) {
        const durationSec = (lastGranule - (parsed.preSkip || 0)) / parsed.sampleRate;
        const bitrateKbps = computeAudioBitrateKbps({ sizeBytes: totalBytes, durationSec });
        if (bitrateKbps > 0) {
          return {
            kind: "audio",
            width: 0,
            height: 0,
            bitrateKbps,
            durationSec,
            sizeBytes: totalBytes,
          };
        }
      }
    } else if (totalBytes > MAX_DIRECT_PROBE_BYTES) {
      const tailStart = Math.max(0, totalBytes - MAX_OGG_TAIL_BYTES);
      const tailResp = await fetchBoundedBytes(candidate.url, {
        range: `bytes=${tailStart}-${totalBytes - 1}`,
        maxBytes: MAX_OGG_TAIL_BYTES,
        timeoutMs,
        fetchImpl,
      });
      if (tailResp && tailResp.bytes.length > 0) {
        const lastGranule = parseOggLastGranule(tailResp.bytes);
        if (lastGranule > (parsed.preSkip || 0) && parsed.sampleRate > 0) {
          const durationSec = (lastGranule - (parsed.preSkip || 0)) / parsed.sampleRate;
          const bitrateKbps = computeAudioBitrateKbps({ sizeBytes: totalBytes, durationSec });
          if (bitrateKbps > 0) {
            return {
              kind: "audio",
              width: 0,
              height: 0,
              bitrateKbps,
              durationSec,
              sizeBytes: totalBytes,
            };
          }
        }
      }
    }
  }

  return null;
}
