import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import {
  DEFAULT_CONFIG,
  buildDirectImagePayload,
  buildServerDownloadTarget,
  cookieDomainsForUrl,
  detectPlatform,
  normalizeServerUrl,
  resolveDownloadUrl,
  sanitizeDownloadFilename,
  statusLabel,
  toBackendCookieItems,
} from "./shared.js";

test("DEFAULT_CONFIG is unconfigured VPS-only with autoDownloadToDevice disabled", () => {
  assert.equal(DEFAULT_CONFIG.serverUrl, "");
  assert.equal(DEFAULT_CONFIG.apiToken, "");
  assert.equal(DEFAULT_CONFIG.includeCookiesForPrivate, true);
  assert.equal(DEFAULT_CONFIG.autoDownloadToDevice, false);
});

test("normalizeServerUrl accepts HTTPS VPS URLs only", () => {
  assert.equal(normalizeServerUrl("https://dl.example.com"), "https://dl.example.com");
  assert.equal(normalizeServerUrl("https://dl.example.com/path/"), "https://dl.example.com");
  assert.equal(normalizeServerUrl("https://dl.example.com:8443/"), "https://dl.example.com:8443");
});

test("normalizeServerUrl rejects http, loopback, credentials, and invalid schemes", () => {
  assert.throws(() => normalizeServerUrl("http://127.0.0.1:8787"));
  assert.throws(() => normalizeServerUrl("http://localhost:8787"));
  assert.throws(() => normalizeServerUrl("http://dl.example.com"));
  assert.throws(() => normalizeServerUrl("http://192.168.1.1:8787"));
  assert.throws(() => normalizeServerUrl("http://localhost.evil.com"));
  assert.throws(() => normalizeServerUrl("https://user:pass@dl.example.com"));
  assert.throws(() => normalizeServerUrl("ftp://dl.example.com"));
  assert.throws(() => normalizeServerUrl("javascript:alert(1)"));
  assert.throws(() => normalizeServerUrl(""));
});

test("detectPlatform and cookieDomainsForUrl respect domain boundaries", () => {
  assert.equal(detectPlatform("https://www.facebook.com/reel/123"), "facebook");
  assert.equal(detectPlatform("https://fb.watch/abc/"), "facebook");
  assert.equal(detectPlatform("https://m.fb.com/story"), "facebook");
  assert.equal(detectPlatform("https://www.instagram.com/p/xyz/"), "instagram");
  assert.equal(detectPlatform("https://instagr.am/p/xyz/"), "instagram");
  assert.equal(detectPlatform("https://www.tiktok.com/@u/video/1"), "tiktok");

  assert.equal(detectPlatform("https://evilfacebook.com/reel/123"), "unknown");
  assert.equal(detectPlatform("https://not-instagram.com/p/1"), "unknown");
  assert.equal(detectPlatform("chrome://extensions"), "unknown");
  assert.equal(detectPlatform("about:debugging"), "unknown");

  assert.deepEqual(cookieDomainsForUrl("https://fb.watch/abc/"), ["facebook.com"]);
  assert.deepEqual(cookieDomainsForUrl("https://www.instagram.com/p/1"), ["instagram.com"]);
  assert.deepEqual(cookieDomainsForUrl("https://www.tiktok.com/@u/video/1"), [
    "tiktok.com",
    "tiktokcdn.com",
  ]);
  assert.deepEqual(cookieDomainsForUrl("https://evilfacebook.com/"), []);
});

test("toBackendCookieItems maps fields, filters invalid entries, and deduplicates", () => {
  const result = toBackendCookieItems([
    {
      domain: ".facebook.com",
      name: "c_user",
      value: "old",
      path: "",
      secure: 1,
      httpOnly: 0,
      expirationDate: 1735689600.9,
    },
    {
      domain: ".facebook.com",
      name: "c_user",
      value: "new",
      path: "/",
      secure: true,
      httpOnly: true,
      expirationDate: 1735689601.7,
    },
    {
      domain: ".facebook.com",
      name: "session",
      value: "abc",
      secure: false,
      httpOnly: false,
    },
    { domain: "", name: "bad", value: "1" },
    { domain: ".facebook.com", name: "", value: "1" },
    null,
  ]);

  assert.deepEqual(result, [
    {
      domain: ".facebook.com",
      name: "c_user",
      value: "new",
      path: "/",
      secure: true,
      expires: 1735689601,
      http_only: true,
    },
    {
      domain: ".facebook.com",
      name: "session",
      value: "abc",
      path: "/",
      secure: false,
      expires: 0,
      http_only: false,
    },
  ]);
});

test("buildDirectImagePayload validates URLs and attaches Referer", () => {
  const payload = buildDirectImagePayload(
    "https://www.instagram.com/p/abc/",
    "https://scontent.cdninstagram.com/img.jpg",
    "image",
    "Sample",
  );
  assert.deepEqual(payload, {
    source_url: "https://www.instagram.com/p/abc/",
    title: "Sample",
    direct_items: [
      {
        url: "https://scontent.cdninstagram.com/img.jpg",
        audio_url: null,
        filename_hint: null,
        media_kind: "image",
        headers: { Referer: "https://www.instagram.com/p/abc/" },
      },
    ],
  });

  assert.throws(() =>
    buildDirectImagePayload("javascript:alert(1)", "https://cdn.example/a.jpg", "image", null),
  );
  assert.throws(() =>
    buildDirectImagePayload("https://example.com/", "data:image/png;base64,aa", "image", null),
  );
});

test("sanitizeDownloadFilename strips traversal, forbidden chars, leading dots, and caps length", () => {
  assert.equal(sanitizeDownloadFilename("../../evil/video.mp4"), "video.mp4");
  assert.equal(sanitizeDownloadFilename("C:\\tmp\\my  clip:1?.mp4"), "my_clip1.mp4");
  assert.equal(sanitizeDownloadFilename("...hidden\x00file.mp4"), "hiddenfile.mp4");
  assert.equal(sanitizeDownloadFilename(".."), "media");
  assert.equal(sanitizeDownloadFilename("///", "album"), "album");
  assert.equal(sanitizeDownloadFilename("", "fallback"), "fallback");
  assert.equal(sanitizeDownloadFilename("a".repeat(200)).length, 120);
});

test("buildServerDownloadTarget builds link API targets without leaking tokens", () => {
  const futureExp = Date.now() + 3600_000;
  const single = buildServerDownloadTarget("https://dl.example.com/", {
    id: "job/1",
    title: "My Video",
    expires_at_ms: futureExp,
    output_files: [{ filename: "../../evil/video.mp4" }],
  });
  assert.deepEqual(single, {
    linkPath: "/api/jobs/job%2F1/files/0/link",
    filename: "video.mp4",
  });

  const album = buildServerDownloadTarget("https://dl.example.com", {
    id: "abc-123",
    title: "Summer Trip: 2026?",
    expires_at_ms: futureExp,
    output_files: [{ filename: "1.jpg" }, { filename: "2.jpg" }],
  });
  assert.deepEqual(album, {
    linkPath: "/api/jobs/abc-123/archive/link",
    filename: "Summer_Trip_2026.zip",
  });

  const albumAlreadyZip = buildServerDownloadTarget("https://dl.example.com", {
    id: "abc-124",
    title: "bundle.ZIP",
    expires_at_ms: futureExp,
    output_files: [{ filename: "1.jpg" }, { filename: "2.jpg" }],
  });
  assert.equal(albumAlreadyZip?.filename, "bundle.ZIP");

  const albumNoTitle = buildServerDownloadTarget("https://dl.example.com", {
    id: "abc-125",
    expires_at_ms: futureExp,
    output_files: [{ filename: "1.jpg" }, { filename: "2.jpg" }],
  });
  assert.equal(albumNoTitle?.filename, "album.zip");

  assert.equal(
    buildServerDownloadTarget("https://dl.example.com", {
      id: "expired-1",
      expires_at_ms: Date.now() - 1000,
      output_files: [{ filename: "a.mp4" }],
    }),
    null,
  );
  assert.equal(
    buildServerDownloadTarget("http://127.0.0.1:8787", {
      id: "1",
      output_files: [{ filename: "a.mp4" }],
    }),
    null,
  );
  assert.equal(
    buildServerDownloadTarget("https://dl.example.com", {
      id: "",
      output_files: [{ filename: "a.mp4" }],
    }),
    null,
  );
  assert.equal(buildServerDownloadTarget("https://dl.example.com", { id: "1", output_files: [] }), null);
  assert.equal(buildServerDownloadTarget("https://dl.example.com", null), null);
});

test("resolveDownloadUrl handles relative signed paths and absolute HTTPS presigned URLs", () => {
  assert.equal(
    resolveDownloadUrl("https://dl.example.com", "/dl/file/1/0?exp=999&sig=abc"),
    "https://dl.example.com/dl/file/1/0?exp=999&sig=abc",
  );
  assert.equal(
    resolveDownloadUrl("https://dl.example.com", "https://s3.example.com/bucket/key?X-Amz-Signature=1"),
    "https://s3.example.com/bucket/key?X-Amz-Signature=1",
  );
  assert.equal(resolveDownloadUrl("https://dl.example.com", "http://s3.example.com/insecure"), null);
  assert.equal(resolveDownloadUrl("http://127.0.0.1:8787", "/dl/file/1/0"), null);
  assert.equal(resolveDownloadUrl("https://dl.example.com", ""), null);
});

test("statusLabel returns Vietnamese labels matching Web UI", () => {
  assert.equal(statusLabel("queued"), "Đang chờ");
  assert.equal(statusLabel("extracting"), "Đang phân tích");
  assert.equal(statusLabel("downloading"), "Đang tải");
  assert.equal(statusLabel("remuxing"), "Đang ghép");
  assert.equal(statusLabel("uploading"), "Đang tải lên kho");
  assert.equal(statusLabel("completed"), "Hoàn thành");
  assert.equal(statusLabel("failed"), "Lỗi");
  assert.equal(statusLabel("canceled"), "Đã hủy");
});

test("manifest.json satisfies cross-browser MV3 schema", () => {
  const manifestUrl = new URL("./manifest.json", import.meta.url);
  const manifest = JSON.parse(readFileSync(manifestUrl, "utf8"));

  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.background?.service_worker, "background.js");
  assert.deepEqual(manifest.background?.scripts, ["background.js"]);
  assert.equal(manifest.background?.type, "module");
  assert.equal(manifest.browser_specific_settings?.gecko?.id, "social-media-flexible@local.dev");
  assert.equal(manifest.browser_specific_settings?.gecko?.strict_min_version, "128.0");

  for (const perm of ["activeTab", "cookies", "storage", "contextMenus", "downloads"]) {
    assert.ok(manifest.permissions.includes(perm), `missing permission: ${perm}`);
  }
  assert.deepEqual(manifest.host_permissions, [
    "https://*.facebook.com/*",
    "https://fb.watch/*",
    "https://*.instagram.com/*",
    "https://*.tiktok.com/*",
  ]);
  const manifestRaw = JSON.stringify(manifest);
  assert.equal(manifestRaw.includes("127.0.0.1"), false, "manifest must not reference 127.0.0.1");
  assert.equal(manifestRaw.includes("localhost"), false, "manifest must not reference localhost");
  assert.deepEqual(manifest.optional_host_permissions, ["https://*/*"]);

  const expectedMatches = [
    "https://*.facebook.com/*",
    "https://*.instagram.com/*",
    "https://*.tiktok.com/*",
  ];
  assert.ok(Array.isArray(manifest.content_scripts), "missing content_scripts");
  const mainScript = manifest.content_scripts.find(
    (entry) => entry.world === "MAIN" && entry.js?.includes("page-hook.js"),
  );
  assert.ok(mainScript, "missing MAIN world page-hook.js content_script");
  assert.equal(mainScript.run_at, "document_start");
  assert.deepEqual(mainScript.matches, expectedMatches);

  const isolatedScript = manifest.content_scripts.find(
    (entry) =>
      entry.world === "ISOLATED" &&
      entry.js?.includes("content.js") &&
      entry.css?.includes("content.css"),
  );
  assert.ok(isolatedScript, "missing ISOLATED world content.js/content.css content_script");
  assert.equal(isolatedScript.run_at, "document_idle");
  assert.deepEqual(isolatedScript.matches, expectedMatches);

  assert.ok(
    Array.isArray(manifest.web_accessible_resources),
    "missing web_accessible_resources",
  );
  const war = manifest.web_accessible_resources.find(
    (entry) =>
      Array.isArray(entry.resources) &&
      ["browser-api.js", "shared.js", "capture-parser.js"].every((r) =>
        entry.resources.includes(r),
      ),
  );
  assert.ok(war, "missing web_accessible_resources entry for shared modules");
  assert.deepEqual(war.matches, expectedMatches);
});
