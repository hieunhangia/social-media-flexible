import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";

import { buildExtension, buildManifestForTarget } from "../scripts/build-extension.mjs";
import {
  buildCreateJobBody,
  decodeCaptureHash,
  summarizeCaptureMedia,
} from "../web/capture-payload.js";
import {
  detectPlatformClient,
  formatClientError,
  formatJobError,
  isLoginRequiredErrorCode,
} from "../web/format.js";
import {
  CAPTURE_BASE_URL,
  COOKIE_CODE_PREFIX,
  DESKTOP_CODE_PREFIX,
  MAX_REDIRECT_ITEMS,
  WEB_APP_ORIGIN,
  buildAllVideoCookiesCode,
  buildCapturePayload,
  buildCaptureRedirectUrl,
  buildDesktopCaptureCode,
  computeRouteKey,
  decodeBase64Url,
  detectPlatform,
  encodeBase64Url,
  filterCookiesForPlatform,
  formatBytesCompact,
  getCookieQueryTarget,
  isAllowedRedirectUrl,
  isOwnAppUrl,
  isYoutubeUrl,
} from "./shared.js";

test("redirect constants and strict origin guards work properly", () => {
  assert.equal(WEB_APP_ORIGIN, "https://social-media-flexible.hieunhangia.dpdns.org");
  assert.equal(CAPTURE_BASE_URL, "https://social-media-flexible.hieunhangia.dpdns.org/capture");

  assert.equal(isOwnAppUrl("https://social-media-flexible.hieunhangia.dpdns.org/capture#x=1"), true);
  assert.equal(isAllowedRedirectUrl("https://social-media-flexible.hieunhangia.dpdns.org/"), true);

  assert.equal(
    isAllowedRedirectUrl("https://social-media-flexible.hieunhangia.dpdns.org.evil.com/capture"),
    false,
  );
  assert.equal(isAllowedRedirectUrl("http://social-media-flexible.hieunhangia.dpdns.org/capture"), false);
  assert.equal(isAllowedRedirectUrl("javascript:alert(1)"), false);
  assert.equal(isAllowedRedirectUrl(""), false);
});

test("detectPlatform, isYoutubeUrl, computeRouteKey, and formatBytesCompact", () => {
  assert.equal(detectPlatform("https://www.facebook.com/reel/123"), "facebook");
  assert.equal(detectPlatform("https://fb.watch/abc/"), "facebook");
  assert.equal(detectPlatform("https://www.instagram.com/p/xyz/"), "instagram");
  assert.equal(detectPlatform("https://www.tiktok.com/@u/video/1"), "tiktok");
  assert.equal(detectPlatform("https://evilfacebook.com/reel/123"), "unknown");

  assert.equal(isYoutubeUrl("https://www.youtube.com/watch?v=abc"), true);
  assert.equal(isYoutubeUrl("https://youtu.be/abc"), true);
  assert.equal(isYoutubeUrl("https://notyoutube.com/watch?v=abc"), false);

  assert.equal(
    computeRouteKey("https://www.youtube.com/watch?v=abc&t=10"),
    "https://www.youtube.com/watch?v=abc",
  );
  assert.equal(formatBytesCompact(0), "");
  assert.equal(formatBytesCompact(1536), "1.50 KB");
  assert.equal(formatBytesCompact(25 * 1024 * 1024), "25.0 MB");
});

test("Base64URL round-trip handles Vietnamese UTF-8, emoji, and large payloads", () => {
  const sample = JSON.stringify({
    title: "Video tiếng Việt 🎬🔥 — thử nghiệm #1",
    items: Array.from({ length: 40 }, (_, i) => ({
      url: `https://cdn.example.com/item_${i}.jpg?token=abc+def/ghi=123`,
    })),
  });
  const encoded = encodeBase64Url(sample);
  assert.ok(/^[A-Za-z0-9\-_]+$/.test(encoded));
  assert.equal(decodeBase64Url(encoded), sample);
});

test("buildCapturePayload validates URLs, sanitizes items, and caps at MAX_REDIRECT_ITEMS", () => {
  assert.throws(() => buildCapturePayload({ sourceUrl: "javascript:alert(1)" }));

  const manyItems = Array.from({ length: MAX_REDIRECT_ITEMS + 10 }, (_, i) => ({
    url: `https://cdn.example.com/img_${i}.jpg`,
    media_kind: "image",
    width: 1080,
    height: 1080,
  }));
  manyItems.unshift({ url: "blob:https://example.com/skip", media_kind: "video" });

  const payload = buildCapturePayload({
    sourceUrl: "https://example.com/gallery",
    title: "  My Gallery  ",
    items: manyItems,
  });
  assert.equal(payload.platform, "unknown");
  assert.equal(payload.title, "My Gallery");
  assert.equal(payload.items.length, MAX_REDIRECT_ITEMS);
  assert.equal(payload.items[0].url, "https://cdn.example.com/img_0.jpg");
});

test("end-to-end interop: buildCaptureRedirectUrl -> decodeCaptureHash -> summarize -> buildCreateJobBody", () => {
  // 1. Direct MP4 + DASH pair + HLS stream
  const redirectUrl = buildCaptureRedirectUrl({
    sourceUrl: "https://www.facebook.com/reel/999",
    title: "Reel Hay Nhất 2026",
    items: [
      {
        url: "https://video.fbcdn.net/v1080.mp4",
        audio_url: "https://video.fbcdn.net/a128.m4a",
        media_kind: "video",
        delivery: "direct_http",
        size_bytes: 12_500_000,
        width: 1080,
        height: 1920,
        label: "1080p HD+AUDIO",
        referer: "https://www.facebook.com/reel/999",
        origin: "https://www.facebook.com",
      },
      {
        url: "https://cdn.example.com/live/master.m3u8",
        media_kind: "video",
        label: "HLS Master (.m3u8)",
      },
    ],
  });

  assert.ok(redirectUrl.startsWith(`${CAPTURE_BASE_URL}#payload=`));
  const hash = new URL(redirectUrl).hash;
  const decoded = decodeCaptureHash(hash);
  assert.equal(decoded.ok, true);
  assert.equal(decoded.payload.platform, "facebook");
  assert.equal(decoded.payload.items[0].audio_url, "https://video.fbcdn.net/a128.m4a");
  assert.equal(decoded.payload.items[1].delivery, "manifest_ffmpeg");

  const summary = summarizeCaptureMedia(decoded.payload);
  assert.equal(summary.lane, "direct");
  assert.equal(summary.hasManifest, true);
  assert.equal(summary.hasDashAudio, true);
  assert.equal(summary.totalKnownBytes, 12_500_000);

  const jobBody = buildCreateJobBody(decoded.payload, {
    titleOverride: "Custom Title",
    selectedIndices: [0],
  });
  assert.deepEqual(jobBody, {
    source_url: "https://www.facebook.com/reel/999",
    title: "Custom Title",
    direct_items: [
      {
        url: "https://video.fbcdn.net/v1080.mp4",
        audio_url: "https://video.fbcdn.net/a128.m4a",
        filename_hint: null,
        media_kind: "video",
        delivery: "direct_http",
        headers: {
          Referer: "https://www.facebook.com/reel/999",
          Origin: "https://www.facebook.com",
        },
      },
    ],
  });

  // 2. Server-lane (YouTube / URL only)
  const ytRedirect = buildCaptureRedirectUrl({
    sourceUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    title: "YouTube Clip",
    items: [],
  });
  const ytDecoded = decodeCaptureHash(new URL(ytRedirect).hash);
  assert.equal(ytDecoded.ok, true);
  assert.equal(summarizeCaptureMedia(ytDecoded.payload).lane, "server");
  assert.deepEqual(buildCreateJobBody(ytDecoded.payload), {
    source_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    title: "YouTube Clip",
  });

  // 3. Tampered platform is recomputed safely & bad hashes rejected
  const tamperedHash = `#payload=${encodeBase64Url(
    JSON.stringify({
      source_url: "https://example.com/v",
      platform: 'evil" onclick="alert(1)',
      items: [],
    }),
  )}`;
  const tamperedRes = decodeCaptureHash(tamperedHash);
  assert.equal(tamperedRes.ok, true);
  assert.equal(tamperedRes.payload.platform, "unknown");
  assert.equal(decodeCaptureHash("").ok, false);
  assert.equal(decodeCaptureHash("#payload=!!!").ok, false);
});

test("buildDesktopCaptureCode outputs smf1:<base64url> payload for binary app", () => {
  const code = buildDesktopCaptureCode({
    sourceUrl: "https://www.facebook.com/reel/999",
    title: "Video tiếng Việt từ extension",
    items: [
      {
        url: "https://cdn.example.com/live/master.m3u8",
        media_kind: "video",
        referer: "https://www.facebook.com/reel/999",
        origin: "https://www.facebook.com",
      },
    ],
  });

  assert.equal(DESKTOP_CODE_PREFIX, "smf1:");
  assert.ok(code.startsWith(DESKTOP_CODE_PREFIX));
  const encoded = code.slice(DESKTOP_CODE_PREFIX.length);
  assert.ok(/^[A-Za-z0-9\-_]+$/.test(encoded));

  const parsed = JSON.parse(decodeBase64Url(encoded));
  assert.equal(parsed.source_url, "https://www.facebook.com/reel/999");
  assert.equal(parsed.title, "Video tiếng Việt từ extension");
  assert.equal(parsed.platform, "facebook");
  assert.equal(parsed.items.length, 1);
  assert.equal(parsed.items[0].url, "https://cdn.example.com/live/master.m3u8");
  assert.equal(parsed.items[0].delivery, "manifest_ffmpeg");
  assert.equal(parsed.items[0].referer, "https://www.facebook.com/reel/999");
  assert.equal(parsed.items[0].origin, "https://www.facebook.com");

  assert.throws(() => buildDesktopCaptureCode({ sourceUrl: "javascript:alert(1)" }));
});

test("manifest.json satisfies MV3 toolbar-only sniffer schema with zero page overlays", () => {
  const manifestUrl = new URL("./manifest.json", import.meta.url);
  const manifest = JSON.parse(readFileSync(manifestUrl, "utf8"));

  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.background?.service_worker, "background.js");
  assert.equal(manifest.background?.type, "module");
  assert.equal(manifest.background?.scripts, undefined);
  assert.equal(manifest.browser_specific_settings, undefined);
  assert.equal(manifest.action?.default_popup, "popup.html");

  assert.deepEqual(manifest.permissions, [
    "webRequest",
    "storage",
    "activeTab",
    "cookies",
  ]);
  assert.deepEqual(manifest.host_permissions, ["http://*/*", "https://*/*"]);
  assert.equal(manifest.optional_host_permissions, undefined);

  const raw = JSON.stringify(manifest);
  assert.equal(raw.includes('"downloads"'), false);
  assert.equal(raw.includes('"contextMenus"'), false);
  assert.equal(raw.includes("127.0.0.1"), false);
  assert.equal(raw.includes("localhost"), false);
  assert.equal(raw.includes("content.css"), false);

  const mainScript = manifest.content_scripts.find(
    (entry) => entry.world === "MAIN" && entry.js?.includes("page-hook.js"),
  );
  assert.ok(mainScript);
  assert.equal(mainScript.run_at, "document_start");
  assert.deepEqual(mainScript.matches, [
    "https://*.facebook.com/*",
    "https://*.instagram.com/*",
    "https://*.tiktok.com/*",
  ]);

  const isolatedScript = manifest.content_scripts.find(
    (entry) => entry.world === "ISOLATED" && entry.js?.includes("content.js"),
  );
  assert.ok(isolatedScript);
  assert.equal(isolatedScript.css, undefined);
  assert.equal(isolatedScript.run_at, "document_idle");
  assert.deepEqual(isolatedScript.matches, ["http://*/*", "https://*/*"]);
  assert.deepEqual(isolatedScript.exclude_matches, [
    "https://social-media-flexible.hieunhangia.dpdns.org/*",
  ]);

  const war = manifest.web_accessible_resources.find((entry) =>
    ["browser-api.js", "shared.js", "capture-parser.js"].every((r) =>
      entry.resources?.includes(r),
    ),
  );
  assert.ok(war);
  assert.equal(war.resources.includes("media-sniffer.js"), false);
  assert.deepEqual(war.matches, ["http://*/*", "https://*/*"]);

  const contentSrc = readFileSync(new URL("./content.js", import.meta.url), "utf8");
  for (const forbidden of [
    "attachShadow",
    "smf-shadow-host",
    "smf-media-btn",
    "smf-video-bar",
    "smf-corner-wrap",
    "mousemove",
    "requestAnimationFrame",
    "setInterval",
    "TAB_MEDIA_UPDATED",
  ]) {
    assert.equal(
      contentSrc.includes(forbidden),
      false,
      `headless content.js must not contain ${forbidden}`,
    );
  }
});

test("build-extension.mjs outputs clean Chromium and Firefox MV3 packages without test files or content.css", () => {
  const outDir = mkdtempSync(path.join(tmpdir(), "smf-ext-build-"));
  try {
    const result = buildExtension({ outDir });
    const chromiumFiles = readdirSync(result.chromiumDir);
    const firefoxFiles = readdirSync(result.firefoxDir);

    assert.deepEqual(chromiumFiles.sort(), firefoxFiles.sort());
    assert.equal(chromiumFiles.some((name) => name.endsWith(".test.mjs")), false);
    assert.equal(chromiumFiles.includes("content.css"), false);
    assert.ok(chromiumFiles.includes("manifest.json"));
    assert.ok(chromiumFiles.includes("background.js"));
    assert.ok(chromiumFiles.includes("popup.html"));
    assert.ok(chromiumFiles.includes("popup.js"));
    assert.ok(chromiumFiles.includes("popup.css"));
    assert.ok(chromiumFiles.includes("media-sniffer.js"));

    const chromiumManifest = JSON.parse(
      readFileSync(path.join(result.chromiumDir, "manifest.json"), "utf8"),
    );
    assert.equal(chromiumManifest.background?.service_worker, "background.js");
    assert.equal(chromiumManifest.background?.type, "module");
    assert.equal(chromiumManifest.background?.scripts, undefined);
    assert.equal(chromiumManifest.browser_specific_settings, undefined);

    const firefoxManifest = JSON.parse(
      readFileSync(path.join(result.firefoxDir, "manifest.json"), "utf8"),
    );
    assert.deepEqual(firefoxManifest.background?.scripts, ["background.js"]);
    assert.equal(firefoxManifest.background?.type, "module");
    assert.equal(firefoxManifest.background?.service_worker, undefined);
    assert.deepEqual(firefoxManifest.browser_specific_settings?.gecko, {
      id: "social-media-flexible@local.dev",
      strict_min_version: "128.0",
    });

    assert.throws(() => buildManifestForTarget(chromiumManifest, "safari"));
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
});

test("web/format.js detects platforms and formats server-provided Vietnamese errors safely", () => {
  assert.equal(detectPlatformClient("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), "youtube");
  assert.equal(detectPlatformClient("https://youtu.be/dQw4w9WgXcQ"), "youtube");
  assert.equal(detectPlatformClient("https://music.youtube.com/watch?v=abc"), "youtube");
  assert.equal(detectPlatformClient("https://www.youtube-nocookie.com/embed/abc"), "youtube");
  assert.equal(detectPlatformClient("https://notyoutube.com/watch?v=abc"), "unknown");

  assert.equal(detectPlatform("https://www.tiktokv.com/share/video/123"), "tiktok");
  assert.equal(detectPlatformClient("https://www.tiktokv.com/share/video/123"), "tiktok");

  // formatJobError prefers server user_error_message and falls back safely.
  assert.equal(
    formatJobError({
      user_error_message: "  Video TikTok này bị giới hạn khu vực.  ",
      error_message: "status == 10231: Region locked",
    }),
    "Video TikTok này bị giới hạn khu vực.",
  );
  assert.equal(
    formatJobError({ error_message: "ERROR: raw english stderr" }),
    "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
  );
  assert.equal(
    formatJobError({ user_error_message: "   " }),
    "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
  );
  assert.equal(
    formatJobError(null),
    "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
  );

  // formatClientError prefers userMessage from server ApiError.
  assert.equal(
    formatClientError({
      status: 400,
      code: "bad_request",
      message: "invalid source URL",
      userMessage: "  Đường dẫn không hợp lệ từ máy chủ.  ",
    }),
    "Đường dẫn không hợp lệ từ máy chủ.",
  );
  assert.equal(
    formatClientError({
      status: 401,
      code: "unauthorized",
      message: "server API token is not configured",
      userMessage: "Máy chủ chưa cấu hình mã truy cập.",
    }),
    "Máy chủ chưa cấu hình mã truy cập.",
  );

  // Local HTTP / network status fallbacks (never leak raw English message / HTML).
  assert.equal(
    formatClientError({ status: 0, code: "network_error", message: "TypeError: Failed to fetch" }),
    "Không thể kết nối tới máy chủ. Vui lòng kiểm tra mạng và thử lại.",
  );
  assert.equal(
    formatClientError({ status: 401, message: "invalid API token" }),
    "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại.",
  );
  assert.equal(
    formatClientError({ status: 404, message: "Not found" }),
    "Không tìm thấy nội dung hoặc tác vụ yêu cầu.",
  );
  assert.equal(
    formatClientError({ status: 410, message: "file expired" }),
    "Tệp này đã hết thời gian lưu và được dọn dẹp.",
  );
  assert.equal(
    formatClientError({ status: 413, message: "Payload Too Large" }),
    "Yêu cầu gửi lên quá lớn. Vui lòng chọn ít mục hơn rồi thử lại.",
  );
  assert.equal(
    formatClientError({ status: 429, message: "Too Many Requests" }),
    "Bạn thao tác hơi nhanh. Vui lòng đợi một lát rồi thử lại.",
  );
  assert.equal(
    formatClientError({ status: 502, message: "<html>502 Bad Gateway</html>" }),
    "Máy chủ đang quá tải hoặc gặp sự cố tạm thời. Vui lòng thử lại sau ít phút.",
  );
  assert.equal(
    formatClientError({ status: 503, message: "Service Unavailable" }),
    "Máy chủ đang quá tải hoặc gặp sự cố tạm thời. Vui lòng thử lại sau ít phút.",
  );
  assert.equal(
    formatClientError({ status: 504, message: "Gateway Timeout" }),
    "Máy chủ đang quá tải hoặc gặp sự cố tạm thời. Vui lòng thử lại sau ít phút.",
  );
  assert.equal(
    formatClientError({ status: 500, message: "Internal Server Error" }),
    "Máy chủ đang gặp sự cố. Vui lòng thử lại sau.",
  );

  // Unknown errors use contextual fallback and never leak err.message.
  const rawErr = new Error("Some raw English error");
  assert.equal(
    formatClientError(rawErr, "Không thể thực hiện thao tác."),
    "Không thể thực hiện thao tác.",
  );
  assert.equal(formatClientError(null), "Đã xảy ra lỗi. Vui lòng thử lại.");
});

test("cookie target detection and platform filtering keep only essential cookies", () => {
  assert.equal(COOKIE_CODE_PREFIX, "smfc1:");

  assert.deepEqual(getCookieQueryTarget("https://youtu.be/dQw4w9WgXcQ"), {
    platform: "youtube",
    domain: "youtube.com",
    url: "https://youtu.be/dQw4w9WgXcQ",
  });
  assert.equal(getCookieQueryTarget("https://www.tiktok.com/@u/video/1").domain, "tiktok.com");
  assert.equal(getCookieQueryTarget("https://www.facebook.com/reel/1").domain, "facebook.com");
  assert.equal(getCookieQueryTarget("https://www.instagram.com/p/1/").domain, "instagram.com");
  assert.equal(getCookieQueryTarget("https://example.org/watch/1").domain, "example.org");

  const nowSec = 1_700_000_000;
  const ytFiltered = filterCookiesForPlatform(
    [
      {
        domain: ".youtube.com",
        hostOnly: false,
        name: "SID",
        value: "sid-val",
        path: "/",
        secure: true,
        httpOnly: false,
        expirationDate: nowSec + 3600,
      },
      {
        domain: "youtube.com",
        hostOnly: false,
        name: "__Secure-1PSID",
        value: "psid-val",
        path: "/",
        secure: true,
        httpOnly: true,
        expirationDate: nowSec + 7200,
      },
      {
        domain: ".youtube.com",
        hostOnly: false,
        name: "VISITOR_INFO1_LIVE",
        value: "expired-val",
        path: "/",
        secure: true,
        httpOnly: true,
        expirationDate: nowSec - 60,
      },
      {
        domain: ".youtube.com",
        hostOnly: false,
        name: "GPS",
        value: "noise",
        path: "/",
        secure: false,
        httpOnly: false,
      },
      {
        domain: ".youtube.com",
        hostOnly: false,
        name: "_ga",
        value: "tracking",
        path: "/",
        secure: false,
        httpOnly: false,
      },
      {
        domain: ".youtube.com",
        hostOnly: false,
        name: "SID",
        value: "newer-sid-val",
        path: "/",
        secure: true,
        httpOnly: false,
        expirationDate: nowSec + 9999,
      },
    ],
    "youtube",
    nowSec,
  );
  assert.deepEqual(
    ytFiltered.map((c) => [c.domain, c.name, c.value, c.http_only]),
    [
      [".youtube.com", "SID", "newer-sid-val", false],
      [".youtube.com", "__Secure-1PSID", "psid-val", true],
    ],
  );

  // Generic site drops analytics cookies but retains cf_clearance and session cookies.
  const genericFiltered = filterCookiesForPlatform(
    [
      { domain: "example.org", hostOnly: true, name: "cf_clearance", value: "ok", path: "/" },
      { domain: ".example.org", hostOnly: false, name: "session", value: "s1", path: "/" },
      { domain: ".example.org", hostOnly: false, name: "_ga_ABC123", value: "drop", path: "/" },
      { domain: ".example.org", hostOnly: false, name: "_fbp", value: "drop", path: "/" },
    ],
    "unknown",
    nowSec,
  );
  assert.deepEqual(
    genericFiltered.map((c) => [c.domain, c.name]),
    [
      ["example.org", "cf_clearance"],
      [".example.org", "session"],
    ],
  );
});

test("buildAllVideoCookiesCode bundles all major platforms plus active site in one click", () => {
  const nowSec = 1_700_000_000;
  const combined = buildAllVideoCookiesCode({
    platformCookies: {
      youtube: [
        { domain: ".youtube.com", hostOnly: false, name: "SID", value: "yt1", path: "/" },
        { domain: ".youtube.com", hostOnly: false, name: "GPS", value: "drop", path: "/" },
      ],
      facebook: [
        { domain: ".facebook.com", hostOnly: false, name: "c_user", value: "fb1", path: "/" },
        { domain: ".facebook.com", hostOnly: false, name: "xs", value: "fb2", path: "/" },
        { domain: ".facebook.com", hostOnly: false, name: "wd", value: "drop", path: "/" },
      ],
      instagram: [
        { domain: ".instagram.com", hostOnly: false, name: "sessionid", value: "ig1", path: "/" },
      ],
      tiktok: [
        { domain: ".tiktok.com", hostOnly: false, name: "ttwid", value: "tt1", path: "/" },
        {
          domain: ".tiktok.com",
          hostOnly: false,
          name: "tt_chain_token",
          value: "expired",
          path: "/",
          expirationDate: nowSec - 10,
        },
      ],
    },
    activeTabUrl: "https://vimeo.com/12345",
    activeTabCookies: [
      { domain: "vimeo.com", hostOnly: true, name: "vuid", value: "vm1", path: "/" },
      { domain: ".vimeo.com", hostOnly: false, name: "_ga", value: "drop", path: "/" },
    ],
    nowSec,
  });

  assert.equal(combined.count, 6);
  assert.deepEqual(combined.domains, [
    "youtube.com",
    "facebook.com",
    "instagram.com",
    "tiktok.com",
    "vimeo.com",
  ]);
  assert.deepEqual(combined.summary, [
    { domain: "youtube.com", count: 1 },
    { domain: "facebook.com", count: 2 },
    { domain: "instagram.com", count: 1 },
    { domain: "tiktok.com", count: 1 },
    { domain: "vimeo.com", count: 1 },
  ]);

  const decoded = JSON.parse(decodeBase64Url(combined.code.slice(COOKIE_CODE_PREFIX.length)));
  assert.equal(decoded.v, 1);
  assert.deepEqual(decoded.domains, combined.domains);
  assert.equal(decoded.cookies.length, 6);

  assert.throws(() =>
    buildAllVideoCookiesCode({
      platformCookies: {},
      activeTabUrl: "chrome://extensions",
      activeTabCookies: [],
      nowSec,
    }),
  );
});

test("isLoginRequiredErrorCode matches only login-required error codes", () => {
  for (const code of [
    "private_or_login_required",
    "facebook_private_or_login",
    "tiktok_private_or_login",
    "instagram_login_or_rate_limit",
    "youtube_private",
    "youtube_age_restricted",
    "youtube_bot_check",
    "age_restricted",
  ]) {
    assert.equal(isLoginRequiredErrorCode(code), true, `expected true for ${code}`);
  }
  for (const code of [
    "youtube_unavailable",
    "tiktok_region_locked",
    "tiktok_ip_blocked",
    "drm_protected",
    "content_not_found",
    "rate_limited",
    "network_error",
    "youtube_members_only",
    "invalid_cookies_config",
    "",
    null,
    undefined,
  ]) {
    assert.equal(isLoginRequiredErrorCode(code), false, `expected false for ${code}`);
  }
});
