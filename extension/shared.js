export const WEB_APP_ORIGIN = "https://social-media-flexible.hieunhangia.dpdns.org";
export const CAPTURE_ROUTE_PATH = "/capture";
export const CAPTURE_BASE_URL = `${WEB_APP_ORIGIN}${CAPTURE_ROUTE_PATH}`;
export const DESKTOP_CODE_PREFIX = "smf1:";
export const COOKIE_CODE_PREFIX = "smfc1:";
export const TAB_STORE_PREFIX = "smf_tab_";
export const MAX_REDIRECT_ITEMS = 50;

export const SUPPORTED_VIDEO_COOKIE_DOMAINS = Object.freeze([
  Object.freeze({ platform: "youtube", domain: "youtube.com" }),
  Object.freeze({ platform: "facebook", domain: "facebook.com" }),
  Object.freeze({ platform: "instagram", domain: "instagram.com" }),
  Object.freeze({ platform: "tiktok", domain: "tiktok.com" }),
]);

const VIDEO_COOKIE_ALLOWLISTS = Object.freeze({
  youtube: new Set([
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "LOGIN_INFO",
    "SIDCC",
    "VISITOR_INFO1_LIVE",
    "VISITOR_PRIVACY_METADATA",
    "YSC",
    "SOCS",
    "CONSENT",
    "PREF",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "__Secure-1PAPISID",
    "__Secure-3PAPISID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "__Secure-ROLLOUT_TOKEN",
    "__Secure-YEC",
  ]),
  facebook: new Set(["c_user", "xs", "datr", "sb", "fr", "i_user", "ps_l", "ps_n"]),
  instagram: new Set([
    "sessionid",
    "ds_user_id",
    "csrftoken",
    "mid",
    "ig_did",
    "rur",
    "datr",
    "shbid",
    "shbts",
  ]),
  tiktok: new Set([
    "sessionid",
    "sessionid_ss",
    "sid_tt",
    "uid_tt",
    "uid_tt_ss",
    "sid_guard",
    "ttwid",
    "tt_chain_token",
    "tt_csrf_token",
    "msToken",
    "odin_tt",
    "s_v_web_id",
    "passport_csrf_token",
    "passport_csrf_token_default",
    "store-idc",
    "store-country-code",
  ]),
});

const TRACKING_COOKIE_RE =
  /^(?:_ga(?:_|$)|_gid$|_gat(?:_|$)|_gcl_|__utm|_fbp$|_fbc$|_ttp$|_tt_enable_cookie$|_clck$|_clsk$|_hjid|_hjsession|_hjfirstseen|_hjincludedin|_uetsid$|_uetvid$|_pin_unauth$|_rdt_uuid$|_scid|ajs_|mp_|amp_|optimizely|intercom-)/i;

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

export function computeVideoQualityP(width, height) {
  const w = toNonNegInt(width);
  const h = toNonNegInt(height);
  const p = w > 0 && h > 0 ? Math.min(w, h) : h > 0 ? h : 0;
  return p >= 64 && p <= 8192 ? p : 0;
}

export function computeAudioBitrateKbps({ bitrateKbps = 0, sizeBytes = 0, durationSec = 0 } = {}) {
  const direct = Number(bitrateKbps);
  if (Number.isFinite(direct) && direct > 0) {
    const rounded = Math.round(direct);
    if (rounded >= 8 && rounded <= 10000) {
      return rounded;
    }
  }
  const size = Number(sizeBytes);
  const dur = Number(durationSec);
  if (Number.isFinite(size) && size > 0 && Number.isFinite(dur) && dur > 0) {
    const derived = Math.round((size * 8) / (dur * 1000));
    if (derived >= 8 && derived <= 10000) {
      return derived;
    }
  }
  return 0;
}

export function formatMediaQuality(item) {
  if (!item || typeof item !== "object") {
    return null;
  }
  if (item.media_kind === "video") {
    const p = computeVideoQualityP(item.width, item.height);
    return p > 0 ? { text: `${p}p`, kind: "video" } : null;
  }
  if (item.media_kind === "audio") {
    const kbps = computeAudioBitrateKbps({
      bitrateKbps: item.bitrate_kbps,
      sizeBytes: item.size_bytes,
      durationSec: item.duration_sec,
    });
    return kbps > 0 ? { text: `${kbps}Kbps`, kind: "audio" } : null;
  }
  return null;
}

export function formatMediaDisplayName(item, qualityText = "") {
  if (typeof item?.filename_hint === "string" && item.filename_hint.trim()) {
    return item.filename_hint.trim();
  }
  const raw = String(item?.label || item?.media_kind || "").trim();
  const qt = typeof qualityText === "string" ? qualityText.trim() : "";
  if (qt && raw.toLowerCase().startsWith(qt.toLowerCase())) {
    if (raw.length === qt.length) {
      return item?.media_kind === "audio" ? "Audio" : "Video";
    }
    if (/^\s/.test(raw.slice(qt.length))) {
      const stripped = raw.slice(qt.length).trim();
      if (stripped) {
        return stripped;
      }
    }
  }
  return raw || item?.media_kind || "Media";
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
      const qualityP = computeVideoQualityP(width, height);
      const label =
        normalizeOptionalString(raw.label, 100) ||
        (mediaKind === "video"
          ? `${qualityP > 0 ? `${qualityP}p` : delivery === "manifest_ffmpeg" ? "Stream" : "Video"}${audioUrl ? " HD+AUDIO" : ""}`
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

export function getCookieQueryTarget(sourceUrl) {
  if (!isHttpUrl(sourceUrl)) {
    throw new Error("URL trang hiện tại không hợp lệ.");
  }
  const trimmed = sourceUrl.trim();
  if (isYoutubeUrl(trimmed)) {
    return { platform: "youtube", domain: "youtube.com", url: trimmed };
  }
  const platform = detectPlatform(trimmed);
  if (platform === "facebook") {
    return { platform, domain: "facebook.com", url: trimmed };
  }
  if (platform === "instagram") {
    return { platform, domain: "instagram.com", url: trimmed };
  }
  if (platform === "tiktok") {
    return { platform, domain: "tiktok.com", url: trimmed };
  }
  return { platform: "unknown", domain: extractNormalizedHost(trimmed), url: trimmed };
}

function stripCookieControlChars(value) {
  return String(value ?? "").replace(/[\r\n\t]+/g, "");
}

function normalizeCookieDomain(cookie) {
  const raw = stripCookieControlChars(cookie?.domain).trim();
  if (!raw) {
    return "";
  }
  if (cookie.hostOnly === true) {
    return raw.replace(/^\.+/, "");
  }
  if (cookie.hostOnly === false && !raw.startsWith(".")) {
    return `.${raw}`;
  }
  return raw;
}

export function filterCookiesForPlatform(
  cookies,
  platform = "unknown",
  nowSec = Math.floor(Date.now() / 1000),
) {
  const allowlist = VIDEO_COOKIE_ALLOWLISTS[platform] || null;
  const deduped = new Map();

  for (const raw of Array.isArray(cookies) ? cookies : []) {
    if (!raw || typeof raw !== "object") {
      continue;
    }
    const name = stripCookieControlChars(raw.name).trim();
    const domain = normalizeCookieDomain(raw);
    if (!name || !domain) {
      continue;
    }
    const rawExp = Number(raw.expirationDate ?? raw.expires);
    const expires = Number.isFinite(rawExp) && rawExp > 0 ? Math.floor(rawExp) : null;
    if (expires !== null && expires < nowSec) {
      continue;
    }
    if (allowlist) {
      if (!allowlist.has(name)) {
        continue;
      }
    } else if (TRACKING_COOKIE_RE.test(name)) {
      continue;
    }

    const rawPath = stripCookieControlChars(raw.path).trim();
    const path = rawPath && rawPath.startsWith("/") ? rawPath : "/";
    const value = stripCookieControlChars(raw.value);
    const item = {
      domain,
      name,
      value,
      path,
      secure: Boolean(raw.secure),
      expires,
      http_only: Boolean(raw.httpOnly ?? raw.http_only),
    };

    const key = `${domain.toLowerCase()}\0${path}\0${name}`;
    const existing = deduped.get(key);
    if (!existing || (item.expires ?? 0) > (existing.expires ?? 0)) {
      deduped.set(key, item);
    }
  }

  return Array.from(deduped.values());
}

export function buildAllVideoCookiesCode({
  platformCookies = {},
  activeTabUrl = "",
  activeTabCookies = [],
  nowSec = Math.floor(Date.now() / 1000),
} = {}) {
  const deduped = new Map();
  const summary = [];

  const appendItems = (label, items) => {
    let addedForLabel = 0;
    for (const item of items) {
      const key = `${item.domain.toLowerCase()}\0${item.path}\0${item.name}`;
      const existing = deduped.get(key);
      if (!existing) {
        deduped.set(key, item);
        addedForLabel += 1;
      } else if ((item.expires ?? 0) > (existing.expires ?? 0)) {
        deduped.set(key, item);
      }
    }
    if (addedForLabel > 0) {
      summary.push({ domain: label, count: addedForLabel });
    }
  };

  for (const entry of SUPPORTED_VIDEO_COOKIE_DOMAINS) {
    const rawList = platformCookies?.[entry.platform] ?? [];
    const filtered = filterCookiesForPlatform(rawList, entry.platform, nowSec);
    appendItems(entry.domain, filtered);
  }

  if (isHttpUrl(activeTabUrl) && !isOwnAppUrl(activeTabUrl)) {
    const target = getCookieQueryTarget(activeTabUrl);
    if (target.platform === "unknown" && target.domain) {
      const filtered = filterCookiesForPlatform(activeTabCookies, "unknown", nowSec);
      appendItems(target.domain, filtered);
    }
  }

  const allCookies = Array.from(deduped.values());
  if (allCookies.length === 0) {
    throw new Error(
      "Không tìm thấy cookie cần thiết (YouTube, Facebook, Instagram, TikTok hoặc trang hiện tại).",
    );
  }

  const domains = summary.map((s) => s.domain);
  const payload = {
    v: 1,
    domains,
    cookies: allCookies,
  };
  const encoded = encodeBase64Url(JSON.stringify(payload));
  return {
    code: `${COOKIE_CODE_PREFIX}${encoded}`,
    count: allCookies.length,
    domains,
    summary,
  };
}

export async function copyTextToClipboard(text) {
  const value = String(text ?? "");
  if (!value || !globalThis.navigator?.clipboard?.writeText) {
    return false;
  }
  try {
    await globalThis.navigator.clipboard.writeText(value);
    return true;
  } catch {
    return false;
  }
}
