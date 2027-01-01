export const WEB_APP_ORIGIN = "https://social-media-flexible.hieunhangia.dpdns.org";
export const COOKIE_CODE_PREFIX = "smfc1:";
export const TAB_STORE_PREFIX = "smf_tab_";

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

const INSTAGRAM_RESERVED_ROUTES = new Set([
  "p",
  "reel",
  "reels",
  "tv",
  "stories",
  "explore",
  "accounts",
  "direct",
  "about",
  "legal",
  "privacy",
  "terms",
  "developer",
  "developers",
  "directory",
  "lite",
  "web",
  "api",
  "static",
  "challenge",
  "consent",
  "session",
  "emails",
  "download",
  "settings",
  "your_activity",
  "create",
  "graphql",
  "oauth",
  "audio",
  "nametag",
  "ar",
  "call",
  "channel",
  "tags",
  "locations",
  "popular",
  "public",
]);

function isValidInstagramUsername(raw) {
  if (typeof raw !== "string") {
    return false;
  }
  const username = raw.toLowerCase();
  return (
    username.length >= 1 &&
    username.length <= 30 &&
    /^[a-z0-9._]+$/.test(username) &&
    !username.startsWith(".") &&
    !username.endsWith(".") &&
    !username.includes("..") &&
    !INSTAGRAM_RESERVED_ROUTES.has(username)
  );
}

const TRACKING_COOKIE_RE =
  /^(?:_ga(?:_|$)|_gid$|_gat(?:_|$)|_gcl_|__utm|_fbp$|_fbc$|_ttp$|_tt_enable_cookie$|_clck$|_clsk$|_hjid|_hjsession|_hjfirstseen|_hjincludedin|_uetsid$|_uetvid$|_pin_unauth$|_rdt_uuid$|_scid|ajs_|mp_|amp_|optimizely|intercom-)/i;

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

export function detectPlatformDomain(url) {
  const normalized = extractNormalizedHost(url);
  if (!normalized) {
    return "unknown";
  }
  if (
    matchesDomain(normalized, "youtube.com") ||
    matchesDomain(normalized, "youtu.be") ||
    matchesDomain(normalized, "youtube-nocookie.com")
  ) {
    return "youtube";
  }
  if (
    matchesDomain(normalized, "facebook.com") ||
    matchesDomain(normalized, "fb.watch") ||
    matchesDomain(normalized, "fb.com") ||
    matchesDomain(normalized, "fb.me")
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

export function isSupportedPlatformDomain(url) {
  return detectPlatformDomain(url) !== "unknown";
}

export function matchPlatformMediaUrl(url) {
  if (!isHttpUrl(url)) {
    return null;
  }
  let parsed;
  try {
    parsed = new URL(url.trim());
  } catch {
    return null;
  }
  const host = parsed.hostname.replace(/\.+$/, "").toLowerCase();
  const segs = parsed.pathname.split("/").filter(Boolean);

  // YouTube (single videos ONLY)
  if (host === "youtu.be") {
    if (segs.length === 1 && /^[A-Za-z0-9_-]+$/.test(segs[0])) {
      return { platform: "youtube", cleanUrl: `https://youtu.be/${segs[0]}` };
    }
    return null;
  }
  if (matchesDomain(host, "youtube-nocookie.com")) {
    if (segs.length === 2 && segs[0] === "embed" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "youtube", cleanUrl: `https://www.youtube.com/watch?v=${segs[1]}` };
    }
    return null;
  }
  if (matchesDomain(host, "youtube.com")) {
    if (segs.length === 1 && segs[0] === "watch") {
      const v = (parsed.searchParams.get("v") || "").trim();
      if (v && /^[A-Za-z0-9_-]+$/.test(v)) {
        return { platform: "youtube", cleanUrl: `https://www.youtube.com/watch?v=${v}` };
      }
      return null;
    }
    if (segs.length === 2 && segs[0] === "shorts" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "youtube", cleanUrl: `https://www.youtube.com/shorts/${segs[1]}` };
    }
    if (segs.length === 2 && segs[0] === "live" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "youtube", cleanUrl: `https://www.youtube.com/live/${segs[1]}` };
    }
    if (segs.length === 2 && segs[0] === "clip" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "youtube", cleanUrl: `https://www.youtube.com/clip/${segs[1]}` };
    }
    if (segs.length === 2 && segs[0] === "embed" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "youtube", cleanUrl: `https://www.youtube.com/watch?v=${segs[1]}` };
    }
    return null;
  }

  // Facebook
  if (matchesDomain(host, "fb.watch")) {
    if (segs.length >= 1 && /^[A-Za-z0-9._-]+$/.test(segs[0])) {
      return { platform: "facebook", cleanUrl: `https://fb.watch/${segs[0]}/` };
    }
    return null;
  }
  if (matchesDomain(host, "fb.me")) {
    if (segs.length >= 1 && segs.every((s) => /^[A-Za-z0-9._-]+$/.test(s))) {
      return { platform: "facebook", cleanUrl: `https://fb.me/${segs.join("/")}` };
    }
    return null;
  }
  if (matchesDomain(host, "facebook.com") || matchesDomain(host, "fb.com")) {
    if (segs.length === 1 && segs[0] === "watch") {
      const v = (parsed.searchParams.get("v") || "").trim();
      if (v && /^[A-Za-z0-9_-]+$/.test(v)) {
        return { platform: "facebook", cleanUrl: `https://www.facebook.com/watch/?v=${v}` };
      }
      return null;
    }
    if (
      segs.length >= 2 &&
      (segs[0] === "reel" || segs[0] === "reels") &&
      /^[A-Za-z0-9._-]+$/.test(segs[1]) &&
      segs[1] !== "create" &&
      segs[1] !== "feed"
    ) {
      return { platform: "facebook", cleanUrl: `https://www.facebook.com/reel/${segs[1]}` };
    }
    if (
      segs.length >= 3 &&
      segs[0] === "share" &&
      (segs[1] === "v" || segs[1] === "r" || segs[1] === "p") &&
      /^[A-Za-z0-9._-]+$/.test(segs[2])
    ) {
      return {
        platform: "facebook",
        cleanUrl: `https://www.facebook.com/share/${segs[1]}/${segs[2]}`,
      };
    }
    if (segs.length >= 2 && segs[0] === "videos" && /^\d+$/.test(segs[1])) {
      return { platform: "facebook", cleanUrl: `https://www.facebook.com/videos/${segs[1]}` };
    }
    if (segs.length >= 3 && segs[1] === "videos" && /^\d+$/.test(segs[segs.length - 1])) {
      return {
        platform: "facebook",
        cleanUrl: `https://www.facebook.com/${segs[0]}/videos/${segs[segs.length - 1]}`,
      };
    }
    if (segs.length >= 3 && segs[1] === "posts") {
      if (
        segs.length >= 4 &&
        /^[A-Za-z0-9._-]+$/.test(segs[2]) &&
        /^[A-Za-z0-9._-]+$/.test(segs[3])
      ) {
        return {
          platform: "facebook",
          cleanUrl: `https://www.facebook.com/${segs[0]}/posts/${segs[2]}/${segs[3]}`,
        };
      }
      if (/^[A-Za-z0-9._-]+$/.test(segs[2])) {
        return {
          platform: "facebook",
          cleanUrl: `https://www.facebook.com/${segs[0]}/posts/${segs[2]}`,
        };
      }
    }
    if (
      segs.length >= 4 &&
      segs[0] === "groups" &&
      (segs[2] === "posts" || segs[2] === "permalink" || segs[2] === "videos") &&
      /^[A-Za-z0-9._-]+$/.test(segs[3])
    ) {
      return {
        platform: "facebook",
        cleanUrl: `https://www.facebook.com/groups/${segs[1]}/${segs[2]}/${segs[3]}`,
      };
    }
    if (
      segs.length >= 2 &&
      segs[0] === "stories" &&
      /^[A-Za-z0-9._-]+$/.test(segs[1]) &&
      !["create", "archive"].includes(segs[1].toLowerCase())
    ) {
      const cleanUrl =
        segs.length >= 3 && /^[A-Za-z0-9._-]+$/.test(segs[2])
          ? `https://www.facebook.com/stories/${segs[1]}/${segs[2]}/`
          : `https://www.facebook.com/stories/${segs[1]}/`;
      return { platform: "facebook", cleanUrl };
    }
    if (segs.length === 2 && segs[0] === "media" && segs[1] === "set") {
      const set = (parsed.searchParams.get("set") || "").trim();
      if (set) {
        return {
          platform: "facebook",
          cleanUrl: `https://www.facebook.com/media/set/?set=${encodeURIComponent(set)}`,
        };
      }
      return null;
    }
    if (segs.length === 1 && (segs[0] === "photo" || segs[0] === "photo.php")) {
      const fbid = (parsed.searchParams.get("fbid") || "").trim();
      if (fbid) {
        const set = (parsed.searchParams.get("set") || "").trim();
        const cleanUrl = set
          ? `https://www.facebook.com/photo/?fbid=${encodeURIComponent(fbid)}&set=${encodeURIComponent(set)}`
          : `https://www.facebook.com/photo/?fbid=${encodeURIComponent(fbid)}`;
        return { platform: "facebook", cleanUrl };
      }
      return null;
    }
    if (segs.length === 1 && (segs[0] === "story.php" || segs[0] === "permalink.php")) {
      const storyFbid = (parsed.searchParams.get("story_fbid") || "").trim();
      if (storyFbid) {
        const id = (parsed.searchParams.get("id") || "").trim();
        const cleanUrl = id
          ? `https://www.facebook.com/${segs[0]}?story_fbid=${encodeURIComponent(storyFbid)}&id=${encodeURIComponent(id)}`
          : `https://www.facebook.com/${segs[0]}?story_fbid=${encodeURIComponent(storyFbid)}`;
        return { platform: "facebook", cleanUrl };
      }
      return null;
    }
    return null;
  }

  // Instagram
  if (matchesDomain(host, "instagram.com") || matchesDomain(host, "instagr.am")) {
    if (
      segs.length >= 2 &&
      ["p", "reel", "reels", "tv"].includes(segs[0]) &&
      /^[A-Za-z0-9_-]+$/.test(segs[1])
    ) {
      const kind = segs[0] === "reels" ? "reel" : segs[0];
      return { platform: "instagram", cleanUrl: `https://www.instagram.com/${kind}/${segs[1]}/` };
    }
    if (
      segs.length >= 3 &&
      !["explore", "accounts", "direct", "stories"].includes(segs[0]) &&
      ["p", "reel", "reels", "tv"].includes(segs[1]) &&
      /^[A-Za-z0-9_-]+$/.test(segs[2])
    ) {
      const kind = segs[1] === "reels" ? "reel" : segs[1];
      return { platform: "instagram", cleanUrl: `https://www.instagram.com/${kind}/${segs[2]}/` };
    }
    if (segs.length >= 3 && segs[0] === "stories" && segs[1].length > 0 && /^\d+$/.test(segs[2])) {
      return {
        platform: "instagram",
        cleanUrl: `https://www.instagram.com/stories/${segs[1]}/${segs[2]}/`,
      };
    }
    if (
      segs.length === 2 &&
      segs[0] === "stories" &&
      segs[1].toLowerCase() !== "highlights" &&
      isValidInstagramUsername(segs[1])
    ) {
      return {
        platform: "instagram",
        cleanUrl: `https://www.instagram.com/stories/${segs[1]}/`,
      };
    }
    if (
      segs.length === 2 &&
      segs[1].toLowerCase() === "highlights" &&
      isValidInstagramUsername(segs[0])
    ) {
      return {
        platform: "instagram",
        cleanUrl: `https://www.instagram.com/${segs[0].toLowerCase()}/highlights/`,
      };
    }
    if (
      (segs.length === 1 || (segs.length === 2 && segs[1].toLowerCase() === "avatar")) &&
      isValidInstagramUsername(segs[0])
    ) {
      return {
        platform: "instagram",
        cleanUrl: `https://www.instagram.com/${segs[0].toLowerCase()}/avatar/`,
      };
    }
    return null;
  }

  // TikTok
  if (host === "vm.tiktok.com" || host === "vt.tiktok.com") {
    if (segs.length >= 1 && /^[A-Za-z0-9_-]+$/.test(segs[0])) {
      return { platform: "tiktok", cleanUrl: `https://${host}/${segs[0]}/` };
    }
    return null;
  }
  if (matchesDomain(host, "tiktok.com") || matchesDomain(host, "tiktokv.com")) {
    if (
      segs.length >= 3 &&
      segs[0].startsWith("@") &&
      segs[0].length > 1 &&
      (segs[1] === "video" || segs[1] === "photo") &&
      /^\d+$/.test(segs[2])
    ) {
      return {
        platform: "tiktok",
        cleanUrl: `https://www.tiktok.com/${segs[0]}/${segs[1]}/${segs[2]}`,
      };
    }
    if (segs.length >= 2 && segs[0] === "t" && /^[A-Za-z0-9_-]+$/.test(segs[1])) {
      return { platform: "tiktok", cleanUrl: `https://www.tiktok.com/t/${segs[1]}/` };
    }
    if (segs.length >= 2 && segs[0] === "v" && /^\d+(?:\.html)?$/.test(segs[1])) {
      return { platform: "tiktok", cleanUrl: `https://www.tiktok.com/v/${segs[1]}` };
    }
    if (segs.length >= 3 && segs[0] === "embed" && segs[1] === "v2" && /^\d+$/.test(segs[2])) {
      return { platform: "tiktok", cleanUrl: `https://www.tiktok.com/embed/v2/${segs[2]}` };
    }
    if (segs.length >= 2 && segs[0] === "embed" && /^\d+$/.test(segs[1])) {
      return { platform: "tiktok", cleanUrl: `https://www.tiktok.com/embed/v2/${segs[1]}` };
    }
    return null;
  }

  return null;
}

export function buildWebInspectUrl({ url, referer = null, origin = null } = {}) {
  if (!isHttpUrl(url)) {
    throw new Error("URL media không hợp lệ.");
  }
  const target = new URL("/", WEB_APP_ORIGIN);
  target.searchParams.set("url", url.trim());
  if (isHttpUrl(referer)) {
    target.searchParams.set("referer", referer.trim());
  }
  if (isHttpUrl(origin)) {
    target.searchParams.set("origin", origin.trim());
  }
  return target.toString();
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

function toNonNegInt(value) {
  const num = Number(value);
  return Number.isFinite(num) && num > 0 ? Math.floor(num) : 0;
}

export function getCookieQueryTarget(sourceUrl) {
  if (!isHttpUrl(sourceUrl)) {
    throw new Error("URL trang hiện tại không hợp lệ.");
  }
  const trimmed = sourceUrl.trim();
  const platform = detectPlatformDomain(trimmed);
  if (platform === "youtube") {
    return { platform, domain: "youtube.com", url: trimmed };
  }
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
  const domains = [];

  const appendItems = (label, items) => {
    let hasItem = false;
    for (const item of items) {
      const key = `${item.domain.toLowerCase()}\0${item.path}\0${item.name}`;
      const existing = deduped.get(key);
      if (!existing) {
        deduped.set(key, item);
        hasItem = true;
      } else if ((item.expires ?? 0) > (existing.expires ?? 0)) {
        deduped.set(key, item);
      }
    }
    if (hasItem) {
      domains.push(label);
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

  const payload = {
    v: 1,
    domains,
    cookies: allCookies,
  };
  const encoded = encodeBase64Url(JSON.stringify(payload));
  return {
    code: `${COOKIE_CODE_PREFIX}${encoded}`,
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
