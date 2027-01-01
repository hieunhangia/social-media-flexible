import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";

import { buildExtension, buildManifestForTarget } from "../scripts/build-extension.mjs";
import {
  COOKIE_CODE_PREFIX,
  WEB_APP_ORIGIN,
  buildAllVideoCookiesCode,
  buildWebInspectUrl,
  computeAudioBitrateKbps,
  computeRouteKey,
  computeVideoQualityP,
  detectPlatformDomain,
  encodeBase64Url,
  filterCookiesForPlatform,
  formatBytesCompact,
  formatMediaDisplayName,
  formatMediaQuality,
  getCookieQueryTarget,
  isAllowedRedirectUrl,
  isOwnAppUrl,
  isSupportedPlatformDomain,
  matchPlatformMediaUrl,
} from "./shared.js";

test("redirect constants and strict origin guards work properly", () => {
  assert.equal(WEB_APP_ORIGIN, "https://social-media-flexible.hieunhangia.dpdns.org");

  assert.equal(isOwnAppUrl("https://social-media-flexible.hieunhangia.dpdns.org/?url=https%3A%2F%2Fexample.com"), true);
  assert.equal(isAllowedRedirectUrl("https://social-media-flexible.hieunhangia.dpdns.org/"), true);

  assert.equal(
    isAllowedRedirectUrl("https://social-media-flexible.hieunhangia.dpdns.org.evil.com/"),
    false,
  );
  assert.equal(isAllowedRedirectUrl("http://social-media-flexible.hieunhangia.dpdns.org/"), false);
  assert.equal(isAllowedRedirectUrl("javascript:alert(1)"), false);
  assert.equal(isAllowedRedirectUrl(""), false);
});

test("detectPlatformDomain, isSupportedPlatformDomain, computeRouteKey, and formatBytesCompact", () => {
  assert.equal(detectPlatformDomain("https://www.youtube.com/watch?v=abc"), "youtube");
  assert.equal(detectPlatformDomain("https://youtu.be/abc"), "youtube");
  assert.equal(
    detectPlatformDomain("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ"),
    "youtube",
  );
  assert.equal(detectPlatformDomain("https://www.facebook.com/reel/123"), "facebook");
  assert.equal(detectPlatformDomain("https://fb.watch/abc/"), "facebook");
  assert.equal(detectPlatformDomain("https://m.fb.com/watch?v=1"), "facebook");
  assert.equal(detectPlatformDomain("https://fb.me/abc"), "facebook");
  assert.equal(detectPlatformDomain("https://www.instagram.com/p/xyz/"), "instagram");
  assert.equal(detectPlatformDomain("https://instagr.am/p/xyz/"), "instagram");
  assert.equal(detectPlatformDomain("https://www.tiktok.com/@u/video/1"), "tiktok");
  assert.equal(detectPlatformDomain("https://vm.tiktok.com/ZM123/"), "tiktok");
  assert.equal(detectPlatformDomain("https://www.tiktokv.com/share/video/1"), "tiktok");

  assert.equal(detectPlatformDomain("https://evilfacebook.com/reel/123"), "unknown");
  assert.equal(detectPlatformDomain("https://notfb.me/abc"), "unknown");
  assert.equal(detectPlatformDomain("https://notyoutube.com/watch?v=abc"), "unknown");
  assert.equal(detectPlatformDomain("https://movie.example/ep1"), "unknown");
  assert.equal(detectPlatformDomain("chrome://extensions"), "unknown");

  assert.equal(isSupportedPlatformDomain("https://www.youtube.com/feed/playlists"), true);
  assert.equal(isSupportedPlatformDomain("https://movie.example/ep1"), false);

  assert.equal(
    computeRouteKey("https://www.youtube.com/watch?v=abc&t=10"),
    "https://www.youtube.com/watch?v=abc",
  );
  assert.equal(formatBytesCompact(0), "");
  assert.equal(formatBytesCompact(1536), "1.50 KB");
  assert.equal(formatBytesCompact(25 * 1024 * 1024), "25.0 MB");

  assert.equal(computeVideoQualityP(1920, 1080), 1080);
  assert.equal(computeVideoQualityP(1080, 1920), 1080);
  assert.equal(computeVideoQualityP(720, 1280), 720);
  assert.equal(computeVideoQualityP(1080, 1080), 1080);
  assert.equal(computeVideoQualityP(0, 720), 720);
  assert.equal(computeVideoQualityP(32, 32), 0);
  assert.equal(computeVideoQualityP(0, 0), 0);

  assert.equal(computeAudioBitrateKbps({ bitrateKbps: 128.4 }), 128);
  assert.equal(computeAudioBitrateKbps({ sizeBytes: 1_600_000, durationSec: 100 }), 128);
  assert.equal(computeAudioBitrateKbps({ bitrateKbps: 3 }), 0);
  assert.equal(computeAudioBitrateKbps({ sizeBytes: 1000, durationSec: 0 }), 0);

  assert.deepEqual(formatMediaQuality({ media_kind: "video", width: 1080, height: 1920 }), {
    text: "1080p",
    kind: "video",
  });
  assert.deepEqual(formatMediaQuality({ media_kind: "audio", bitrate_kbps: 320 }), {
    text: "320Kbps",
    kind: "audio",
  });
  assert.deepEqual(
    formatMediaQuality({ media_kind: "audio", size_bytes: 1_600_000, duration_sec: 100 }),
    { text: "128Kbps", kind: "audio" },
  );
  assert.equal(formatMediaQuality({ media_kind: "image", width: 1080, height: 1080 }), null);
  assert.equal(formatMediaQuality({ media_kind: "unknown", width: 1080, height: 1920 }), null);

  assert.equal(
    formatMediaDisplayName({ media_kind: "video", label: "1080p MP4 Video" }, "1080p"),
    "MP4 Video",
  );
  assert.equal(
    formatMediaDisplayName({ media_kind: "video", label: "1080p HLS Stream" }, "1080p"),
    "HLS Stream",
  );
  assert.equal(
    formatMediaDisplayName({ media_kind: "audio", label: "128Kbps MP3 Audio" }, "128Kbps"),
    "MP3 Audio",
  );
  assert.equal(
    formatMediaDisplayName({ media_kind: "video", label: "1080p" }, "1080p"),
    "Video",
  );
  assert.equal(
    formatMediaDisplayName(
      { media_kind: "video", filename_hint: "1080p clip.mp4", label: "1080p MP4 Video" },
      "1080p",
    ),
    "1080p clip.mp4",
  );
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
  assert.equal(Buffer.from(encoded, "base64url").toString("utf8"), sample);
});

test("matchPlatformMediaUrl strictly validates and cleans URLs across all 4 platforms", () => {
  // YouTube valid single videos
  assert.deepEqual(
    matchPlatformMediaUrl("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=RD123&index=2&t=42s"),
    { platform: "youtube", cleanUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ" },
  );
  assert.deepEqual(matchPlatformMediaUrl("https://youtu.be/dQw4w9WgXcQ?si=xyz"), {
    platform: "youtube",
    cleanUrl: "https://youtu.be/dQw4w9WgXcQ",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.youtube.com/shorts/abc123?feature=share"), {
    platform: "youtube",
    cleanUrl: "https://www.youtube.com/shorts/abc123",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://m.youtube.com/live/liveId_1?feature=share"), {
    platform: "youtube",
    cleanUrl: "https://www.youtube.com/live/liveId_1",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1"), {
    platform: "youtube",
    cleanUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.youtube.com/clip/UgkxExample?si=1"), {
    platform: "youtube",
    cleanUrl: "https://www.youtube.com/clip/UgkxExample",
  });
  assert.deepEqual(
    matchPlatformMediaUrl("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?rel=0"),
    { platform: "youtube", cleanUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ" },
  );

  // YouTube invalid / non-single-video pages
  for (const url of [
    "https://www.youtube.com/",
    "https://www.youtube.com/feed/playlists",
    "https://www.youtube.com/feed/subscriptions",
    "https://www.youtube.com/playlist?list=PL123",
    "https://www.youtube.com/results?search_query=test",
    "https://www.youtube.com/@channel",
    "https://www.youtube.com/channel/UC123",
    "https://www.youtube.com/shorts/",
    "https://www.youtube.com/clip/",
    "https://www.youtube.com/watch",
    "https://www.youtube.com/watch?v=",
    "https://youtu.be/",
    "https://youtu.be/a/b",
    "https://notyoutube.com/watch?v=dQw4w9WgXcQ",
  ]) {
    assert.equal(matchPlatformMediaUrl(url), null, `expected null for ${url}`);
  }

  // Facebook valid
  assert.deepEqual(matchPlatformMediaUrl("https://fb.watch/abc_123/?mibextid=x"), {
    platform: "facebook",
    cleanUrl: "https://fb.watch/abc_123/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://fb.me/abc123"), {
    platform: "facebook",
    cleanUrl: "https://fb.me/abc123",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://fb.me/e/xyz999"), {
    platform: "facebook",
    cleanUrl: "https://fb.me/e/xyz999",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/stories/123456/UzpfST123/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/stories/123456/UzpfST123/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/stories/somepage/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/stories/somepage/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/media/set/?set=a.12345&type=3"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/media/set/?set=a.12345",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/watch?v=123456&ref=sharing"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/watch/?v=123456",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/reel/123?mibextid=x"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/reel/123",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/reels/456/?s=tab"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/reel/456",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/share/v/abc123/?mibextid=x"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/share/v/abc123",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/share/r/def456/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/share/r/def456",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/share/p/ghi789/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/share/p/ghi789",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/videos/987654321"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/videos/987654321",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/somepage/videos/987654321/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/somepage/videos/987654321",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/somepage/posts/pfbid0123"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/somepage/posts/pfbid0123",
  });
  assert.deepEqual(
    matchPlatformMediaUrl("https://www.facebook.com/MyPage/posts/some-slug/123456789/"),
    {
      platform: "facebook",
      cleanUrl: "https://www.facebook.com/MyPage/posts/some-slug/123456789",
    },
  );
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/groups/111/posts/222/?x=1"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/groups/111/posts/222",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/groups/111/permalink/333/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/groups/111/permalink/333",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/groups/111/videos/444/"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/groups/111/videos/444",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/photo/?fbid=123&set=a.456&x=9"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/photo/?fbid=123&set=a.456",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/photo.php?fbid=123"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/photo/?fbid=123",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/story.php?story_fbid=99&id=11&x=2"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/story.php?story_fbid=99&id=11",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.facebook.com/permalink.php?story_fbid=88"), {
    platform: "facebook",
    cleanUrl: "https://www.facebook.com/permalink.php?story_fbid=88",
  });

  // Facebook invalid
  for (const url of [
    "https://www.facebook.com/",
    "https://www.facebook.com/watch",
    "https://www.facebook.com/reels/",
    "https://www.facebook.com/reel/create",
    "https://www.facebook.com/reel/feed",
    "https://www.facebook.com/friends",
    "https://www.facebook.com/groups/123",
    "https://www.facebook.com/someuser",
    "https://www.facebook.com/somepage/videos/",
    "https://www.facebook.com/stories/create",
    "https://www.facebook.com/media/set/",
    "https://www.facebook.com/marketplace",
    "https://evilfacebook.com/reel/123",
    "https://notfb.me/abc",
  ]) {
    assert.equal(matchPlatformMediaUrl(url), null, `expected null for ${url}`);
  }

  // Instagram valid
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/p/Cx123/?igsh=abc"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/p/Cx123/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/reels/Cy456/?igsh=abc"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/reel/Cy456/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/someuser/reel/Cz789/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/reel/Cz789/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/stories/someuser/123456789/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/stories/someuser/123456789/",
  });
  assert.deepEqual(
    matchPlatformMediaUrl("https://www.instagram.com/stories/highlights/17912345678/"),
    {
      platform: "instagram",
      cleanUrl: "https://www.instagram.com/stories/highlights/17912345678/",
    },
  );
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/stories/nasa/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/stories/nasa/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/NASA/highlights/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/nasa/highlights/",
  });
  assert.equal(matchPlatformMediaUrl("https://www.instagram.com/stories/highlights/"), null);
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/nasa/?igsh=xyz"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/nasa/avatar/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.instagram.com/NASA/avatar/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/nasa/avatar/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://instagr.am/tv/Ct000/"), {
    platform: "instagram",
    cleanUrl: "https://www.instagram.com/tv/Ct000/",
  });

  // Instagram invalid
  for (const url of [
    "https://www.instagram.com/",
    "https://www.instagram.com/explore/",
    "https://www.instagram.com/reels/",
    "https://www.instagram.com/accounts/",
    "https://www.instagram.com/settings/",
    "https://www.instagram.com/..bad/",
    "https://www.instagram.com/nasa/avatar/extra/",
    "https://www.instagram.com/direct/inbox/",
    "https://www.instagram.com/username/reels/",
    "https://www.instagram.com/explore/p/Cx123/",
  ]) {
    assert.equal(matchPlatformMediaUrl(url), null, `expected null for ${url}`);
  }

  // TikTok valid
  assert.deepEqual(
    matchPlatformMediaUrl("https://www.tiktok.com/@user/video/7123456789?is_from_webapp=1"),
    { platform: "tiktok", cleanUrl: "https://www.tiktok.com/@user/video/7123456789" },
  );
  assert.deepEqual(matchPlatformMediaUrl("https://www.tiktok.com/@user/photo/7123456789"), {
    platform: "tiktok",
    cleanUrl: "https://www.tiktok.com/@user/photo/7123456789",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://vm.tiktok.com/ZM123abc/?_r=1"), {
    platform: "tiktok",
    cleanUrl: "https://vm.tiktok.com/ZM123abc/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://vt.tiktok.com/ZS999/"), {
    platform: "tiktok",
    cleanUrl: "https://vt.tiktok.com/ZS999/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.tiktok.com/t/ZT888/"), {
    platform: "tiktok",
    cleanUrl: "https://www.tiktok.com/t/ZT888/",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.tiktok.com/v/7123456789.html"), {
    platform: "tiktok",
    cleanUrl: "https://www.tiktok.com/v/7123456789.html",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.tiktok.com/embed/v2/7123456789"), {
    platform: "tiktok",
    cleanUrl: "https://www.tiktok.com/embed/v2/7123456789",
  });
  assert.deepEqual(matchPlatformMediaUrl("https://www.tiktok.com/embed/7123456789"), {
    platform: "tiktok",
    cleanUrl: "https://www.tiktok.com/embed/v2/7123456789",
  });

  // TikTok invalid
  for (const url of [
    "https://www.tiktok.com/",
    "https://www.tiktok.com/foryou",
    "https://www.tiktok.com/following",
    "https://www.tiktok.com/friends",
    "https://www.tiktok.com/explore",
    "https://www.tiktok.com/live",
    "https://www.tiktok.com/@user",
    "https://www.tiktok.com/tag/music",
    "https://www.tiktok.com/music/test-123",
    "https://www.tiktok.com/search?q=hi",
    "https://evil-tiktok.com/@user/video/7123456789",
    "javascript:alert(1)",
  ]) {
    assert.equal(matchPlatformMediaUrl(url), null, `expected null for ${url}`);
  }
});

test("buildWebInspectUrl builds clean /?url=... links and validates inputs", () => {
  assert.equal(
    buildWebInspectUrl({ url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }),
    `${WEB_APP_ORIGIN}/?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ`,
  );

  const withHeaders = buildWebInspectUrl({
    url: "https://cdn.example/master.m3u8",
    referer: "https://movie.example/ep1",
    origin: "https://movie.example",
  });
  const parsed = new URL(withHeaders);
  assert.equal(parsed.origin, WEB_APP_ORIGIN);
  assert.equal(parsed.pathname, "/");
  assert.equal(parsed.searchParams.get("url"), "https://cdn.example/master.m3u8");
  assert.equal(parsed.searchParams.get("referer"), "https://movie.example/ep1");
  assert.equal(parsed.searchParams.get("origin"), "https://movie.example");

  const withInvalidOptional = buildWebInspectUrl({
    url: "https://cdn.example/master.m3u8",
    referer: "javascript:alert(1)",
    origin: "not-a-url",
  });
  const parsedInvalid = new URL(withInvalidOptional);
  assert.equal(parsedInvalid.searchParams.get("url"), "https://cdn.example/master.m3u8");
  assert.equal(parsedInvalid.searchParams.has("referer"), false);
  assert.equal(parsedInvalid.searchParams.has("origin"), false);

  assert.throws(() => buildWebInspectUrl({ url: "javascript:alert(1)" }));
  assert.throws(() => buildWebInspectUrl({ url: "" }));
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

  const expectedExcludes = [
    "https://social-media-flexible.hieunhangia.dpdns.org/*",
    "*://*.youtube.com/*",
    "*://youtu.be/*",
    "*://*.youtube-nocookie.com/*",
    "*://*.facebook.com/*",
    "*://*.fb.watch/*",
    "*://*.fb.com/*",
    "*://*.fb.me/*",
    "*://*.instagram.com/*",
    "*://*.instagr.am/*",
    "*://*.tiktok.com/*",
    "*://*.tiktokv.com/*",
  ];

  assert.equal(raw.includes("page-hook.js"), false);
  assert.equal(raw.includes("capture-parser.js"), false);

  const manifestHookScript = manifest.content_scripts.find(
    (entry) => entry.world === "MAIN" && entry.js?.includes("manifest-hook.js"),
  );
  assert.ok(manifestHookScript);
  assert.equal(manifestHookScript.run_at, "document_start");
  assert.equal(manifestHookScript.all_frames, true);
  assert.deepEqual(manifestHookScript.matches, ["http://*/*", "https://*/*"]);
  assert.deepEqual(manifestHookScript.exclude_matches, expectedExcludes);

  const isolatedScript = manifest.content_scripts.find(
    (entry) => entry.world === "ISOLATED" && entry.js?.includes("content.js"),
  );
  assert.ok(isolatedScript);
  assert.equal(isolatedScript.css, undefined);
  assert.equal(isolatedScript.run_at, "document_idle");
  assert.equal(isolatedScript.all_frames, true);
  assert.deepEqual(isolatedScript.matches, ["http://*/*", "https://*/*"]);
  assert.deepEqual(isolatedScript.exclude_matches, expectedExcludes);

  const war = manifest.web_accessible_resources[0];
  assert.ok(war);
  assert.deepEqual(war.resources, ["browser-api.js", "shared.js"]);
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
    assert.equal(chromiumFiles.includes("page-hook.js"), false);
    assert.equal(chromiumFiles.includes("capture-parser.js"), false);
    assert.ok(chromiumFiles.includes("manifest.json"));
    assert.ok(chromiumFiles.includes("background.js"));
    assert.ok(chromiumFiles.includes("popup.html"));
    assert.ok(chromiumFiles.includes("popup.js"));
    assert.ok(chromiumFiles.includes("popup.css"));
    assert.ok(chromiumFiles.includes("media-sniffer.js"));
    assert.ok(chromiumFiles.includes("media-quality.js"));
    assert.ok(chromiumFiles.includes("manifest-hook.js"));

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

  const decoded = JSON.parse(
    Buffer.from(combined.code.slice(COOKIE_CODE_PREFIX.length), "base64url").toString("utf8"),
  );
  assert.equal(decoded.v, 1);
  assert.deepEqual(decoded.domains, [
    "youtube.com",
    "facebook.com",
    "instagram.com",
    "tiktok.com",
    "vimeo.com",
  ]);
  assert.equal(decoded.cookies.length, 6);
  assert.equal("count" in combined, false);
  assert.equal("domains" in combined, false);
  assert.equal("summary" in combined, false);

  assert.throws(() =>
    buildAllVideoCookiesCode({
      platformCookies: {},
      activeTabUrl: "chrome://extensions",
      activeTabCookies: [],
      nowSec,
    }),
  );
});
