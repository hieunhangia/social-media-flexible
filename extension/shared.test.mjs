import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import {
  DEFAULT_CONFIG,
  buildDirectImagePayload,
  cookieDomainsForUrl,
  detectPlatform,
  isRemoteHttpsServer,
  normalizeServerUrl,
  statusLabel,
  toBackendCookieItems,
} from "./shared.js";

test("DEFAULT_CONFIG matches local server defaults", () => {
  assert.equal(DEFAULT_CONFIG.serverUrl, "http://127.0.0.1:8787");
  assert.equal(DEFAULT_CONFIG.apiToken, "change-me-local-token");
  assert.equal(DEFAULT_CONFIG.includeCookiesForPrivate, true);
});

test("normalizeServerUrl accepts loopback http and remote https URLs", () => {
  assert.equal(normalizeServerUrl("http://127.0.0.1:8787/"), "http://127.0.0.1:8787");
  assert.equal(
    normalizeServerUrl("http://localhost:8787/foo?bar=1#baz"),
    "http://localhost:8787",
  );
  assert.equal(normalizeServerUrl("http://127.0.0.1"), "http://127.0.0.1");
  assert.equal(normalizeServerUrl("https://dl.example.com/foo"), "https://dl.example.com");
  assert.equal(normalizeServerUrl("https://dl.example.com:8443/"), "https://dl.example.com:8443");
  assert.equal(isRemoteHttpsServer("https://dl.example.com"), true);
  assert.equal(isRemoteHttpsServer("http://127.0.0.1:8787"), false);
});

test("normalizeServerUrl rejects non-loopback http, credentials, and invalid schemes", () => {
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
  assert.deepEqual(cookieDomainsForUrl("https://www.tiktok.com/@u/video/1"), ["tiktok.com"]);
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

test("statusLabel returns Vietnamese labels matching Web UI", () => {
  assert.equal(statusLabel("queued"), "Đang chờ");
  assert.equal(statusLabel("extracting"), "Đang phân tích");
  assert.equal(statusLabel("downloading"), "Đang tải");
  assert.equal(statusLabel("remuxing"), "Đang ghép");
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
  assert.equal(manifest.browser_specific_settings?.gecko?.id, "flexible-social-dl@local.dev");
  assert.equal(manifest.browser_specific_settings?.gecko?.strict_min_version, "128.0");

  for (const perm of ["activeTab", "cookies", "storage", "contextMenus"]) {
    assert.ok(manifest.permissions.includes(perm), `missing permission: ${perm}`);
  }
  for (const host of [
    "http://127.0.0.1/*",
    "http://localhost/*",
    "https://*.facebook.com/*",
    "https://fb.watch/*",
    "https://*.instagram.com/*",
    "https://*.tiktok.com/*",
  ]) {
    assert.ok(manifest.host_permissions.includes(host), `missing host_permission: ${host}`);
  }
  assert.ok(
    Array.isArray(manifest.optional_host_permissions) &&
      manifest.optional_host_permissions.includes("https://*/*"),
    "missing optional_host_permissions entry: https://*/*",
  );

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
