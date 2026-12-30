import { isHttpUrl } from "./shared.js";

const MAX_WALK_DEPTH = 32;
const MIN_IMAGE_DIM = 200;

const XML_ENTITY_MAP = {
  amp: "&",
  quot: '"',
  lt: "<",
  gt: ">",
};

function decodeXmlEntities(text) {
  if (typeof text !== "string" || !text) {
    return "";
  }
  return text.replace(/&(amp|quot|lt|gt);/g, (_match, entity) => XML_ENTITY_MAP[entity] || _match);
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

function toFiniteNumber(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? num : 0;
}

function toPositiveInt(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : 0;
}

function makeCandidateId(mediaKind, url, audioUrl) {
  const input = `${mediaKind}|${url}|${audioUrl || ""}`;
  let hash = 0x811c9dc5;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193);
  }
  return `${mediaKind}-${(hash >>> 0).toString(16)}`;
}

function parseRepresentationsFromBlock(blockText, inheritedAttrs, videoReps, audioReps) {
  const repRe = /<Representation\b([^>]*)>([\s\S]*?)<\/Representation>/gi;
  let repMatch;
  while ((repMatch = repRe.exec(blockText)) !== null) {
    const repAttrs = repMatch[1] || "";
    const repBody = repMatch[2] || "";

    const baseUrlMatch = /<BaseURL\b[^>]*>([\s\S]*?)<\/BaseURL>/i.exec(repBody);
    if (!baseUrlMatch) {
      continue;
    }
    const baseUrl = decodeXmlEntities(baseUrlMatch[1]).trim();
    if (!isHttpUrl(baseUrl)) {
      continue;
    }

    const mimeType = (
      getXmlAttr(repAttrs, "mimeType") || getXmlAttr(inheritedAttrs, "mimeType")
    ).toLowerCase();
    const contentType = (
      getXmlAttr(repAttrs, "contentType") || getXmlAttr(inheritedAttrs, "contentType")
    ).toLowerCase();

    const bandwidth = toFiniteNumber(getXmlAttr(repAttrs, "bandwidth"));
    const width = toPositiveInt(
      getXmlAttr(repAttrs, "width") || getXmlAttr(inheritedAttrs, "width"),
    );
    const height = toPositiveInt(
      getXmlAttr(repAttrs, "height") || getXmlAttr(inheritedAttrs, "height"),
    );

    const entry = { url: baseUrl, width, height, bandwidth };
    if (mimeType.startsWith("video/") || (!mimeType && contentType === "video")) {
      videoReps.push(entry);
    } else if (mimeType.startsWith("audio/") || (!mimeType && contentType === "audio")) {
      audioReps.push(entry);
    }
  }
}

export function parseDashManifest(xmlText) {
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
    parseRepresentationsFromBlock(setMatch[2] || "", setMatch[1] || "", videoReps, audioReps);
  }

  if (!hasAdaptationSets) {
    parseRepresentationsFromBlock(xmlText, "", videoReps, audioReps);
  }

  if (videoReps.length === 0) {
    return null;
  }

  videoReps.sort((a, b) => {
    if (b.height !== a.height) {
      return b.height - a.height;
    }
    return b.bandwidth - a.bandwidth;
  });

  audioReps.sort((a, b) => b.bandwidth - a.bandwidth);

  const bestVideo = videoReps[0];
  const bestAudio = audioReps[0] || null;

  return {
    videoUrl: bestVideo.url,
    audioUrl: bestAudio ? bestAudio.url : null,
    width: bestVideo.width,
    height: bestVideo.height,
    bandwidth: bestVideo.bandwidth,
  };
}

function matchesHostSuffix(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

function isFacebookImageUrl(url) {
  if (!isHttpUrl(url)) {
    return false;
  }
  const lower = url.toLowerCase();
  if (
    lower.includes("rsrc.php") ||
    lower.includes("emoji.php") ||
    lower.includes("/images/emoji") ||
    lower.includes("/sprites/")
  ) {
    return false;
  }
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase();
    return (
      matchesHostSuffix(host, "fbcdn.net") ||
      matchesHostSuffix(host, "fbsbx.com") ||
      matchesHostSuffix(host, "facebook.com")
    );
  } catch {
    return false;
  }
}

function isSmallKnownImage(width, height) {
  return width > 0 && height > 0 && Math.max(width, height) < MIN_IMAGE_DIM;
}

function buildCandidate({
  mediaKind,
  url,
  audioUrl = null,
  width = 0,
  height = 0,
  qualityScore = 0,
  filenameHint = null,
  label = "",
  referer = "",
}) {
  if (!isHttpUrl(url)) {
    return null;
  }
  const validAudio = audioUrl && isHttpUrl(audioUrl) ? audioUrl : null;
  const w = toPositiveInt(width);
  const h = toPositiveInt(height);
  const computedLabel =
    label ||
    (mediaKind === "video"
      ? `${h > 0 ? `${h}p` : "Video"}${validAudio ? " HD+AUDIO" : ""}`
      : w > 0 && h > 0
        ? `${w}×${h}`
        : "Image");

  return {
    id: makeCandidateId(mediaKind, url, validAudio),
    media_kind: mediaKind,
    url,
    audio_url: validAudio,
    width: w,
    height: h,
    qualityScore: Number.isFinite(qualityScore) ? qualityScore : 0,
    filename_hint: typeof filenameHint === "string" && filenameHint.trim() ? filenameHint.trim() : null,
    label: computedLabel,
    headers: { Referer: referer },
  };
}

function firstValidUrlFromList(list) {
  if (!Array.isArray(list)) {
    return null;
  }
  for (const item of list) {
    if (isHttpUrl(item)) {
      return item;
    }
  }
  return null;
}

function extractUrlFromAddr(addr) {
  if (typeof addr === "string") {
    return isHttpUrl(addr) ? addr : null;
  }
  if (addr && typeof addr === "object") {
    return firstValidUrlFromList(addr.urlList || addr.UrlList);
  }
  return null;
}

function parseJsonDocuments(rawText) {
  if (typeof rawText !== "string") {
    return [];
  }
  const trimmed = rawText.trim();
  if (!trimmed) {
    return [];
  }

  const stripped = trimmed.replace(/^for\s*\(\s*;\s*;\s*\)\s*;\s*/, "");
  try {
    return [JSON.parse(stripped)];
  } catch {
    // Fall through to NDJSON / line-by-line parsing.
  }

  const docs = [];
  const lines = rawText.split(/\r?\n/);
  for (const rawLine of lines) {
    const line = rawLine.trim().replace(/^for\s*\(\s*;\s*;\s*\)\s*;\s*/, "");
    if (!line.startsWith("{")) {
      continue;
    }
    try {
      docs.push(JSON.parse(line));
    } catch {
      // Skip malformed line safely.
    }
  }
  return docs;
}

function pushCandidate(out, candidate) {
  if (candidate) {
    out.push(candidate);
  }
}

function extractFacebookNode(node, referer, out) {
  for (const dashField of ["dash_manifest", "dash_manifest_xml_string"]) {
    if (typeof node[dashField] === "string" && node[dashField].includes("<")) {
      const parsed = parseDashManifest(node[dashField]);
      if (parsed) {
        const qualityScore = (parsed.height || 720) * 1000 + (parsed.audioUrl ? 500000 : 0);
        const label = `${parsed.height > 0 ? `${parsed.height}p` : "DASH"}${parsed.audioUrl ? " HD+AUDIO" : ""}`;
        pushCandidate(
          out,
          buildCandidate({
            mediaKind: "video",
            url: parsed.videoUrl,
            audioUrl: parsed.audioUrl,
            width: parsed.width,
            height: parsed.height,
            qualityScore,
            label,
            referer,
          }),
        );
      }
    }
  }

  if (Array.isArray(node.dash_manifests)) {
    for (const item of node.dash_manifests) {
      if (!item || typeof item.manifest_xml !== "string" || !item.manifest_xml.includes("<")) {
        continue;
      }
      const parsed = parseDashManifest(item.manifest_xml);
      if (parsed) {
        const qualityScore = (parsed.height || 720) * 1000 + (parsed.audioUrl ? 500000 : 0);
        const label = `${parsed.height > 0 ? `${parsed.height}p` : "DASH"}${parsed.audioUrl ? " HD+AUDIO" : ""}`;
        pushCandidate(
          out,
          buildCandidate({
            mediaKind: "video",
            url: parsed.videoUrl,
            audioUrl: parsed.audioUrl,
            width: parsed.width,
            height: parsed.height,
            qualityScore,
            label,
            referer,
          }),
        );
      }
    }
  }

  if (Array.isArray(node.progressive_urls)) {
    for (const item of node.progressive_urls) {
      if (!item || typeof item !== "object" || !isHttpUrl(item.progressive_url)) {
        continue;
      }
      const quality =
        typeof item.metadata?.quality === "string"
          ? item.metadata.quality.trim().toUpperCase()
          : "";
      const isHd = quality === "HD";
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: item.progressive_url,
          qualityScore: isHd ? 720 * 1000 + 150000 : 480 * 1000,
          label: isHd ? "HD Video" : "SD Video",
          referer,
        }),
      );
    }
  }

  for (const hdField of ["browser_native_hd_url", "playable_url_quality_hd"]) {
    if (isHttpUrl(node[hdField])) {
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: node[hdField],
          qualityScore: 720 * 1000 + 100000,
          label: "HD Video",
          referer,
        }),
      );
    }
  }

  for (const sdField of ["browser_native_sd_url", "playable_url"]) {
    if (isHttpUrl(node[sdField])) {
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: node[sdField],
          qualityScore: 480 * 1000,
          label: "SD Video",
          referer,
        }),
      );
    }
  }

  for (const imgField of ["photo_image", "viewer_image", "full_width_image", "image"]) {
    const imgObj = node[imgField];
    if (!imgObj || typeof imgObj !== "object" || typeof imgObj.uri !== "string") {
      continue;
    }
    const width = toPositiveInt(imgObj.width);
    const height = toPositiveInt(imgObj.height);
    if (isSmallKnownImage(width, height)) {
      continue;
    }
    if (!isFacebookImageUrl(imgObj.uri)) {
      continue;
    }
    const areaScore = width > 0 && height > 0 ? width * height : 1000;
    pushCandidate(
      out,
      buildCandidate({
        mediaKind: "image",
        url: imgObj.uri,
        width,
        height,
        qualityScore: areaScore,
        referer,
      }),
    );
  }
}

function extractInstagramNode(node, referer, out) {
  if (typeof node.video_dash_manifest === "string" && node.video_dash_manifest.includes("<")) {
    const parsed = parseDashManifest(node.video_dash_manifest);
    if (parsed) {
      const qualityScore = (parsed.height || 720) * 1000 + (parsed.audioUrl ? 500000 : 0);
      const label = `${parsed.height > 0 ? `${parsed.height}p` : "DASH"}${parsed.audioUrl ? " HD+AUDIO" : ""}`;
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: parsed.videoUrl,
          audioUrl: parsed.audioUrl,
          width: parsed.width,
          height: parsed.height,
          qualityScore,
          label,
          referer,
        }),
      );
    }
  }

  if (Array.isArray(node.video_versions) && node.video_versions.length > 0) {
    let best = null;
    for (const item of node.video_versions) {
      if (!item || typeof item !== "object" || !isHttpUrl(item.url)) {
        continue;
      }
      const width = toPositiveInt(item.width);
      const height = toPositiveInt(item.height);
      const area = width * height;
      const bandwidth = toFiniteNumber(item.bandwidth);
      if (
        !best ||
        area > best.area ||
        (area === best.area && bandwidth > best.bandwidth)
      ) {
        best = { url: item.url, width, height, area, bandwidth };
      }
    }
    if (best) {
      const qualityScore =
        (best.height || 720) * 1000 + Math.min(200000, Math.floor(best.bandwidth / 1000));
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: best.url,
          width: best.width,
          height: best.height,
          qualityScore,
          label: best.height > 0 ? `${best.height}p Video` : "Video",
          referer,
        }),
      );
    }
  }

  const imageCandidates = node.image_versions2?.candidates;
  if (Array.isArray(imageCandidates) && imageCandidates.length > 0) {
    let best = null;
    for (const item of imageCandidates) {
      if (!item || typeof item !== "object" || !isHttpUrl(item.url)) {
        continue;
      }
      const width = toPositiveInt(item.width);
      const height = toPositiveInt(item.height);
      if (isSmallKnownImage(width, height)) {
        continue;
      }
      const area = width * height;
      if (!best || area > best.area) {
        best = { url: item.url, width, height, area };
      }
    }
    if (best) {
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "image",
          url: best.url,
          width: best.width,
          height: best.height,
          qualityScore: best.area > 0 ? best.area : 1000,
          referer,
        }),
      );
    }
  }

  if (Array.isArray(node.display_resources) && !node.image_versions2?.candidates) {
    let best = null;
    for (const item of node.display_resources) {
      if (!item || typeof item !== "object" || !isHttpUrl(item.src)) {
        continue;
      }
      const width = toPositiveInt(item.config_width);
      const height = toPositiveInt(item.config_height);
      if (isSmallKnownImage(width, height)) {
        continue;
      }
      const area = width * height;
      if (!best || area > best.area) {
        best = { url: item.src, width, height, area };
      }
    }
    if (best) {
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "image",
          url: best.url,
          width: best.width,
          height: best.height,
          qualityScore: best.area > 0 ? best.area : 1000,
          referer,
        }),
      );
    }
  }

  if (
    isHttpUrl(node.display_url) &&
    !node.image_versions2?.candidates &&
    !Array.isArray(node.display_resources)
  ) {
    const width = toPositiveInt(node.dimensions?.width);
    const height = toPositiveInt(node.dimensions?.height);
    if (!isSmallKnownImage(width, height)) {
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "image",
          url: node.display_url,
          width,
          height,
          qualityScore: width > 0 && height > 0 ? width * height : 1000,
          referer,
        }),
      );
    }
  }

  if (isHttpUrl(node.video_url) && !Array.isArray(node.video_versions)) {
    const width = toPositiveInt(node.dimensions?.width);
    const height = toPositiveInt(node.dimensions?.height);
    pushCandidate(
      out,
      buildCandidate({
        mediaKind: "video",
        url: node.video_url,
        width,
        height,
        qualityScore: (height || 720) * 1000 + 100000,
        label: height > 0 ? `${height}p Video` : "Video",
        referer,
      }),
    );
  }
}

function extractTiktokNode(node, referer, out) {
  if (Array.isArray(node.bitrateInfo) && node.bitrateInfo.length > 0) {
    let best = null;
    for (const item of node.bitrateInfo) {
      if (!item || typeof item !== "object") {
        continue;
      }
      const playAddr = item.PlayAddr || item.playAddr;
      const url = firstValidUrlFromList(playAddr?.UrlList || playAddr?.urlList);
      if (!url) {
        continue;
      }
      const bitrate = toFiniteNumber(item.Bitrate ?? item.bitrate);
      const width = toPositiveInt(playAddr?.Width ?? playAddr?.width);
      const height = toPositiveInt(playAddr?.Height ?? playAddr?.height);
      if (!best || bitrate > best.bitrate) {
        best = { url, bitrate, width, height };
      }
    }
    if (best) {
      const qualityScore =
        (best.height || 720) * 1000 + Math.min(450000, Math.floor(best.bitrate / 10000));
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "video",
          url: best.url,
          width: best.width,
          height: best.height,
          qualityScore,
          label: best.height > 0 ? `${best.height}p Video` : "HD Video",
          referer,
        }),
      );
    }
  }

  const playUrl = extractUrlFromAddr(node.playAddr);
  const downloadUrl = extractUrlFromAddr(node.downloadAddr);
  const chosenUrl = playUrl || downloadUrl;
  if (chosenUrl) {
    const width = toPositiveInt(node.width);
    const height = toPositiveInt(node.height);
    pushCandidate(
      out,
      buildCandidate({
        mediaKind: "video",
        url: chosenUrl,
        width,
        height,
        qualityScore: (height || 720) * 1000 + (playUrl ? 100000 : 50000),
        label: playUrl
          ? height > 0
            ? `${height}p Play`
            : "Video"
          : height > 0
            ? `${height}p Download`
            : "Video (DL)",
        referer,
      }),
    );
  }

  const imagePostImages = node.imagePost?.images;
  if (Array.isArray(imagePostImages)) {
    for (const imgEntry of imagePostImages) {
      const urlList = imgEntry?.imageURL?.urlList || imgEntry?.imageURL?.UrlList;
      const url = Array.isArray(urlList) && isHttpUrl(urlList[0]) ? urlList[0] : null;
      if (!url) {
        continue;
      }
      const width = toPositiveInt(imgEntry?.imageWidth);
      const height = toPositiveInt(imgEntry?.imageHeight);
      pushCandidate(
        out,
        buildCandidate({
          mediaKind: "image",
          url,
          width,
          height,
          qualityScore: width > 0 && height > 0 ? width * height : 1000,
          referer,
        }),
      );
    }
  }
}

export function extractMediaFromJsonText(platform, rawText, pageUrl) {
  if (
    platform !== "facebook" &&
    platform !== "instagram" &&
    platform !== "tiktok"
  ) {
    return [];
  }
  const docs = parseJsonDocuments(rawText);
  if (docs.length === 0) {
    return [];
  }

  const referer = typeof pageUrl === "string" ? pageUrl : "";
  const visited = new WeakSet();
  const extracted = [];

  function walk(value, depth) {
    if (depth > MAX_WALK_DEPTH || value === null || typeof value !== "object") {
      return;
    }
    if (visited.has(value)) {
      return;
    }
    visited.add(value);

    if (Array.isArray(value)) {
      for (const item of value) {
        walk(item, depth + 1);
      }
      return;
    }

    if (platform === "facebook") {
      extractFacebookNode(value, referer, extracted);
    } else if (platform === "instagram") {
      extractInstagramNode(value, referer, extracted);
    } else if (platform === "tiktok") {
      extractTiktokNode(value, referer, extracted);
    }

    for (const key of Object.keys(value)) {
      walk(value[key], depth + 1);
    }
  }

  for (const doc of docs) {
    walk(doc, 0);
  }

  return mergeCandidates([], extracted);
}

function candidateArea(item) {
  return toPositiveInt(item?.width) * toPositiveInt(item?.height);
}

export function mergeCandidates(existing, incoming, maxItems = 120) {
  const limit = Number.isFinite(maxItems) ? Math.floor(maxItems) : 120;
  if (limit <= 0) {
    return [];
  }

  const byKey = new Map();
  const addItem = (item) => {
    if (!item || typeof item !== "object" || !isHttpUrl(item.url)) {
      return;
    }
    const audioKey = item.audio_url && isHttpUrl(item.audio_url) ? item.audio_url : "";
    const key = `${item.url}\0${audioKey}`;
    const prev = byKey.get(key);
    if (!prev) {
      byKey.set(key, item);
      return;
    }
    const prevScore = Number.isFinite(prev.qualityScore) ? prev.qualityScore : 0;
    const nextScore = Number.isFinite(item.qualityScore) ? item.qualityScore : 0;
    if (nextScore > prevScore || (nextScore === prevScore && candidateArea(item) > candidateArea(prev))) {
      byKey.set(key, item);
    }
  };

  if (Array.isArray(existing)) {
    for (const item of existing) {
      addItem(item);
    }
  }
  if (Array.isArray(incoming)) {
    for (const item of incoming) {
      addItem(item);
    }
  }

  const result = Array.from(byKey.values());
  if (result.length > limit) {
    return result.slice(result.length - limit);
  }
  return result;
}

export function toDirectMediaItems(candidates, sourceUrl) {
  if (!Array.isArray(candidates)) {
    return [];
  }
  const safeSourceUrl = typeof sourceUrl === "string" ? sourceUrl : "";
  const items = [];
  for (const c of candidates) {
    if (!c || typeof c !== "object" || !isHttpUrl(c.url)) {
      continue;
    }
    const audioUrl = c.audio_url && isHttpUrl(c.audio_url) ? c.audio_url : null;
    const filenameHint =
      typeof c.filename_hint === "string" && c.filename_hint.trim().length > 0
        ? c.filename_hint.trim()
        : null;
    const mediaKind = c.media_kind === "video" ? "video" : "image";
    const extraHeaders = c.headers && typeof c.headers === "object" ? c.headers : {};
    const headers = { Referer: safeSourceUrl, ...extraHeaders };
    if (!headers.Referer && safeSourceUrl) {
      headers.Referer = safeSourceUrl;
    }
    items.push({
      url: c.url,
      audio_url: audioUrl,
      filename_hint: filenameHint,
      media_kind: mediaKind,
      headers,
    });
  }
  return items;
}

export function isCapturableImgCandidate({ src, naturalWidth, naturalHeight } = {}) {
  if (!isHttpUrl(src)) {
    return false;
  }
  const lower = src.toLowerCase();
  if (lower.includes("rsrc.php") || lower.includes("emoji") || lower.includes("/static/")) {
    return false;
  }
  return Math.max(naturalWidth || 0, naturalHeight || 0) >= MIN_IMAGE_DIM;
}
