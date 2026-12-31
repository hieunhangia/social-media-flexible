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
} from "../web/format.js";
import {
  CAPTURE_BASE_URL,
  DESKTOP_CODE_PREFIX,
  MAX_REDIRECT_ITEMS,
  WEB_APP_ORIGIN,
  buildCapturePayload,
  buildCaptureRedirectUrl,
  buildDesktopCaptureCode,
  computeRouteKey,
  decodeBase64Url,
  detectPlatform,
  encodeBase64Url,
  formatBytesCompact,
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

test("manifest.json satisfies MV3 IDM sniffer schema with zero legacy permissions", () => {
  const manifestUrl = new URL("./manifest.json", import.meta.url);
  const manifest = JSON.parse(readFileSync(manifestUrl, "utf8"));

  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.background?.service_worker, "background.js");
  assert.equal(manifest.background?.type, "module");
  assert.equal(manifest.background?.scripts, undefined);
  assert.equal(manifest.browser_specific_settings, undefined);

  assert.deepEqual(manifest.permissions, ["webRequest", "storage", "activeTab", "contextMenus"]);
  assert.deepEqual(manifest.host_permissions, ["http://*/*", "https://*/*"]);
  assert.equal(manifest.optional_host_permissions, undefined);

  const raw = JSON.stringify(manifest);
  assert.equal(raw.includes('"cookies"'), false);
  assert.equal(raw.includes('"downloads"'), false);
  assert.equal(raw.includes("127.0.0.1"), false);
  assert.equal(raw.includes("localhost"), false);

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
    (entry) =>
      entry.world === "ISOLATED" &&
      entry.js?.includes("content.js") &&
      entry.css?.includes("content.css"),
  );
  assert.ok(isolatedScript);
  assert.equal(isolatedScript.run_at, "document_idle");
  assert.deepEqual(isolatedScript.matches, ["http://*/*", "https://*/*"]);
  assert.deepEqual(isolatedScript.exclude_matches, [
    "https://social-media-flexible.hieunhangia.dpdns.org/*",
  ]);

  const war = manifest.web_accessible_resources.find((entry) =>
    ["browser-api.js", "shared.js", "capture-parser.js", "media-sniffer.js"].every((r) =>
      entry.resources?.includes(r),
    ),
  );
  assert.ok(war);
  assert.deepEqual(war.matches, ["http://*/*", "https://*/*"]);
});

test("build-extension.mjs outputs clean Chromium and Firefox MV3 packages without test files", () => {
  const outDir = mkdtempSync(path.join(tmpdir(), "smf-ext-build-"));
  try {
    const result = buildExtension({ outDir });
    const chromiumFiles = readdirSync(result.chromiumDir);
    const firefoxFiles = readdirSync(result.firefoxDir);

    assert.deepEqual(chromiumFiles.sort(), firefoxFiles.sort());
    assert.equal(chromiumFiles.some((name) => name.endsWith(".test.mjs")), false);
    assert.ok(chromiumFiles.includes("manifest.json"));
    assert.ok(chromiumFiles.includes("background.js"));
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
