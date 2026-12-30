import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

import {
  extractMediaFromJsonText,
  isCapturableImgCandidate,
  mergeCandidates,
  parseDashManifest,
  toDirectMediaItems,
} from "./capture-parser.js";

test("parseDashManifest extracts highest video and audio BaseURL and decodes XML entities", () => {
  const xml = `<?xml version="1.0" encoding="UTF-8"?>
<MPD>
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="sd" bandwidth="400000" width="480" height="854">
        <BaseURL>https://video.fbcdn.net/sd.mp4?a=1&amp;b=2</BaseURL>
      </Representation>
      <Representation id="hd_low_bw" bandwidth="900000" width="1080" height="1920">
        <BaseURL>https://video.fbcdn.net/hd_low.mp4?sig=abc&amp;oe=111</BaseURL>
      </Representation>
      <Representation id="hd_high_bw" bandwidth="2500000" width="1080" height="1920">
        <BaseURL>https://video.fbcdn.net/hd_best.mp4?sig=xyz&amp;oe=222&amp;q=&quot;1&quot;</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio">
      <Representation id="a1" mimeType="audio/mp4" bandwidth="64000">
        <BaseURL>https://video.fbcdn.net/audio_low.m4a?a=1&amp;b=2</BaseURL>
      </Representation>
      <Representation id="a2" mimeType="audio/mp4" bandwidth="128000">
        <BaseURL>https://video.fbcdn.net/audio_best.m4a?a=1&amp;b=2&amp;k=&lt;ok&gt;</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>`;

  const parsed = parseDashManifest(xml);
  assert.deepEqual(parsed, {
    videoUrl: 'https://video.fbcdn.net/hd_best.mp4?sig=xyz&oe=222&q="1"',
    audioUrl: "https://video.fbcdn.net/audio_best.m4a?a=1&b=2&k=<ok>",
    width: 1080,
    height: 1920,
    bandwidth: 2500000,
  });

  const muxedXml = `<MPD><AdaptationSet mimeType="video/mp4"><Representation bandwidth="800000" width="720" height="1280"><BaseURL>https://cdn.example/v.mp4?x=1&amp;y=2</BaseURL></Representation></AdaptationSet></MPD>`;
  assert.deepEqual(parseDashManifest(muxedXml), {
    videoUrl: "https://cdn.example/v.mp4?x=1&y=2",
    audioUrl: null,
    width: 720,
    height: 1280,
    bandwidth: 800000,
  });

  assert.equal(parseDashManifest(""), null);
  assert.equal(parseDashManifest("not xml at all"), null);
  assert.equal(parseDashManifest("<MPD><AdaptationSet mimeType='audio/mp4'></AdaptationSet></MPD>"), null);
  assert.equal(
    parseDashManifest(
      `<MPD><AdaptationSet mimeType="video/mp4"><Representation bandwidth="500"><BaseURL>blob:https://facebook.com/1</BaseURL></Representation></AdaptationSet></MPD>`,
    ),
    null,
  );
});

test("extractMediaFromJsonText(facebook) parses for(;;); prefix, NDJSON, DASH, HD, and comment photos", () => {
  const dashXml = `<MPD><AdaptationSet mimeType="video/mp4"><Representation bandwidth="2000000" width="720" height="1280"><BaseURL>https://video.fbcdn.net/dash_v.mp4?e=1&amp;s=2</BaseURL></Representation></AdaptationSet><AdaptationSet mimeType="audio/mp4"><Representation bandwidth="128000"><BaseURL>https://video.fbcdn.net/dash_a.m4a?e=1&amp;s=2</BaseURL></Representation></AdaptationSet></MPD>`;

  const line1 = JSON.stringify({
    data: {
      node: {
        dash_manifest_xml_string: dashXml,
        playable_url_quality_hd: "https://video.fbcdn.net/hd.mp4?sig=hd",
        playable_url: "https://video.fbcdn.net/sd.mp4?sig=sd",
        browser_native_sd_url: "blob:https://www.facebook.com/ignored",
      },
    },
  });

  const line2 = JSON.stringify({
    comment: {
      attachments: [
        {
          photo_image: {
            uri: "https://scontent.xx.fbcdn.net/v/t39/comment_hi.jpg?stp=dst",
            width: 1200,
            height: 900,
          },
        },
        {
          image: {
            uri: "https://scontent.xx.fbcdn.net/v/t39/avatar_small.jpg",
            width: 64,
            height: 64,
          },
        },
        {
          image: {
            uri: "https://static.xx.fbcdn.net/rsrc.php/v3/ab/r/icon.png",
            width: 512,
            height: 512,
          },
        },
      ],
    },
  });

  const raw = `for (;;);${line1}\nnot-json-line\n${line2}`;
  const pageUrl = "https://www.facebook.com/reel/123";
  const items = extractMediaFromJsonText("facebook", raw, pageUrl);

  const dash = items.find((c) => c.url === "https://video.fbcdn.net/dash_v.mp4?e=1&s=2");
  assert.ok(dash, "missing DASH video candidate");
  assert.equal(dash.media_kind, "video");
  assert.equal(dash.audio_url, "https://video.fbcdn.net/dash_a.m4a?e=1&s=2");
  assert.equal(dash.qualityScore, 1280 * 1000 + 500000);
  assert.deepEqual(dash.headers, { Referer: pageUrl });

  const hd = items.find((c) => c.url === "https://video.fbcdn.net/hd.mp4?sig=hd");
  const sd = items.find((c) => c.url === "https://video.fbcdn.net/sd.mp4?sig=sd");
  assert.ok(hd && sd, "missing HD/SD video candidates");
  assert.ok(dash.qualityScore > hd.qualityScore);
  assert.ok(hd.qualityScore > sd.qualityScore);

  const commentImg = items.find(
    (c) => c.url === "https://scontent.xx.fbcdn.net/v/t39/comment_hi.jpg?stp=dst",
  );
  assert.ok(commentImg, "missing comment photo_image");
  assert.equal(commentImg.media_kind, "image");
  assert.equal(commentImg.width, 1200);
  assert.equal(commentImg.height, 900);

  assert.equal(
    items.some((c) => c.url.includes("avatar_small.jpg")),
    false,
    "should skip <200px image",
  );
  assert.equal(
    items.some((c) => c.url.includes("rsrc.php")),
    false,
    "should skip rsrc.php image",
  );
  assert.equal(
    items.some((c) => c.url.startsWith("blob:")),
    false,
    "should skip blob: URLs",
  );
});

test("extractMediaFromJsonText(instagram) parses DASH, video_versions, image_versions2, and carousel_media", () => {
  const dashXml = `<MPD><AdaptationSet mimeType="video/mp4"><Representation bandwidth="1800000" width="1080" height="1920"><BaseURL>https://scontent.cdninstagram.com/reel_v.mp4?a=1&amp;b=2</BaseURL></Representation></AdaptationSet><AdaptationSet mimeType="audio/mp4"><Representation bandwidth="96000"><BaseURL>https://scontent.cdninstagram.com/reel_a.m4a?a=1&amp;b=2</BaseURL></Representation></AdaptationSet></MPD>`;

  const payload = JSON.stringify({
    items: [
      {
        video_dash_manifest: dashXml,
        carousel_media: [
          {
            image_versions2: {
              candidates: [
                { url: "https://scontent.cdninstagram.com/s1_thumb.jpg", width: 150, height: 150 },
                { url: "https://scontent.cdninstagram.com/s1_mid.jpg", width: 640, height: 640 },
                { url: "https://scontent.cdninstagram.com/s1_hi.jpg", width: 1080, height: 1350 },
              ],
            },
          },
          {
            video_versions: [
              { url: "https://scontent.cdninstagram.com/s2_low.mp4", width: 480, height: 600, bandwidth: 500000 },
              { url: "https://scontent.cdninstagram.com/s2_hi_bw.mp4", width: 720, height: 900, bandwidth: 1900000 },
              { url: "https://scontent.cdninstagram.com/s2_lo_bw.mp4", width: 720, height: 900, bandwidth: 900000 },
            ],
          },
        ],
      },
    ],
  });

  const items = extractMediaFromJsonText("instagram", payload, "https://www.instagram.com/p/abc/");
  const dash = items.find((c) => c.url === "https://scontent.cdninstagram.com/reel_v.mp4?a=1&b=2");
  assert.ok(dash);
  assert.equal(dash.audio_url, "https://scontent.cdninstagram.com/reel_a.m4a?a=1&b=2");

  const img = items.find((c) => c.url === "https://scontent.cdninstagram.com/s1_hi.jpg");
  assert.ok(img);
  assert.equal(img.media_kind, "image");
  assert.equal(items.some((c) => c.url.includes("s1_mid.jpg")), false);
  assert.equal(items.some((c) => c.url.includes("s1_thumb.jpg")), false);

  const vid = items.find((c) => c.url === "https://scontent.cdninstagram.com/s2_hi_bw.mp4");
  assert.ok(vid);
  assert.equal(vid.media_kind, "video");
  assert.equal(items.some((c) => c.url.includes("s2_lo_bw.mp4")), false);
  assert.equal(items.some((c) => c.url.includes("s2_low.mp4")), false);
});

test("extractMediaFromJsonText(facebook) parses 2025-2026 videoDeliveryResponseFragment dash_manifests and progressive_urls", () => {
  const dashXml = `<MPD><AdaptationSet mimeType="video/mp4"><Representation bandwidth="3200000" width="1080" height="1920"><BaseURL>https://video.fbcdn.net/vdr_1080.mp4?e=1&amp;s=2</BaseURL></Representation></AdaptationSet><AdaptationSet mimeType="audio/mp4"><Representation bandwidth="128000"><BaseURL>https://video.fbcdn.net/vdr_audio.m4a?e=1&amp;s=2</BaseURL></Representation></AdaptationSet></MPD>`;
  const payload = JSON.stringify({
    data: {
      video: {
        videoDeliveryResponseFragment: {
          videoDeliveryResponseResult: {
            dash_manifests: [{ manifest_xml: dashXml }, { manifest_xml: null }],
            progressive_urls: [
              {
                progressive_url: "https://video.fbcdn.net/vdr_hd.mp4?sig=hd",
                metadata: { quality: "hd" },
              },
              {
                progressive_url: "https://video.fbcdn.net/vdr_sd.mp4?sig=sd",
                metadata: { quality: "SD" },
              },
              {
                progressive_url: "blob:https://www.facebook.com/skip",
                metadata: { quality: "HD" },
              },
            ],
          },
        },
      },
    },
  });

  const pageUrl = "https://www.facebook.com/reel/2026";
  const items = extractMediaFromJsonText("facebook", payload, pageUrl);
  const dash = items.find((c) => c.url === "https://video.fbcdn.net/vdr_1080.mp4?e=1&s=2");
  const hd = items.find((c) => c.url === "https://video.fbcdn.net/vdr_hd.mp4?sig=hd");
  const sd = items.find((c) => c.url === "https://video.fbcdn.net/vdr_sd.mp4?sig=sd");

  assert.ok(dash, "missing dash_manifests candidate");
  assert.equal(dash.audio_url, "https://video.fbcdn.net/vdr_audio.m4a?e=1&s=2");
  assert.equal(dash.qualityScore, 1920 * 1000 + 500000);
  assert.ok(hd, "missing progressive HD candidate");
  assert.equal(hd.label, "HD Video");
  assert.equal(hd.qualityScore, 720 * 1000 + 150000);
  assert.ok(sd, "missing progressive SD candidate");
  assert.equal(sd.label, "SD Video");
  assert.equal(sd.qualityScore, 480 * 1000);
  assert.ok(dash.qualityScore > hd.qualityScore);
  assert.ok(hd.qualityScore > sd.qualityScore);
  assert.equal(items.some((c) => c.url.startsWith("blob:")), false);
});

test("extractMediaFromJsonText(instagram) parses display_resources, display_url, and video_url fallbacks", () => {
  const payload = JSON.stringify({
    data: {
      xdt_shortcode_media: {
        dimensions: { width: 1080, height: 1350 },
        display_resources: [
          { src: "https://scontent.cdninstagram.com/dr_small.jpg", config_width: 150, config_height: 150 },
          { src: "https://scontent.cdninstagram.com/dr_mid.jpg", config_width: 640, config_height: 800 },
          { src: "https://scontent.cdninstagram.com/dr_hi.jpg", config_width: 1080, config_height: 1350 },
        ],
        display_url: "https://scontent.cdninstagram.com/should_not_emit.jpg",
        video_url: "https://scontent.cdninstagram.com/reel_fallback.mp4",
      },
      photo_only_display_url: {
        dimensions: { width: 1080, height: 1080 },
        display_url: "https://scontent.cdninstagram.com/single_display.jpg",
      },
      tiny_display_url: {
        dimensions: { width: 150, height: 150 },
        display_url: "https://scontent.cdninstagram.com/tiny_display.jpg",
      },
      with_versions_skip_fallback: {
        dimensions: { width: 1080, height: 1080 },
        image_versions2: {
          candidates: [
            { url: "https://scontent.cdninstagram.com/v2_img.jpg", width: 1080, height: 1080 },
          ],
        },
        display_resources: [
          { src: "https://scontent.cdninstagram.com/dr_ignored.jpg", config_width: 1080, config_height: 1080 },
        ],
        display_url: "https://scontent.cdninstagram.com/du_ignored.jpg",
        video_versions: [
          { url: "https://scontent.cdninstagram.com/vv_vid.mp4", width: 720, height: 1280, bandwidth: 1000000 },
        ],
        video_url: "https://scontent.cdninstagram.com/vu_ignored.mp4",
      },
    },
  });

  const items = extractMediaFromJsonText("instagram", payload, "https://www.instagram.com/p/2026/");
  assert.ok(items.some((c) => c.url === "https://scontent.cdninstagram.com/dr_hi.jpg" && c.media_kind === "image"));
  assert.equal(items.some((c) => c.url.includes("dr_small.jpg")), false);
  assert.equal(items.some((c) => c.url.includes("dr_mid.jpg")), false);
  assert.equal(items.some((c) => c.url.includes("should_not_emit.jpg")), false);
  assert.ok(items.some((c) => c.url === "https://scontent.cdninstagram.com/reel_fallback.mp4" && c.media_kind === "video"));
  assert.ok(items.some((c) => c.url === "https://scontent.cdninstagram.com/single_display.jpg" && c.media_kind === "image"));
  assert.equal(items.some((c) => c.url.includes("tiny_display.jpg")), false);

  assert.ok(items.some((c) => c.url === "https://scontent.cdninstagram.com/v2_img.jpg"));
  assert.equal(items.some((c) => c.url.includes("dr_ignored.jpg")), false);
  assert.equal(items.some((c) => c.url.includes("du_ignored.jpg")), false);
  assert.ok(items.some((c) => c.url === "https://scontent.cdninstagram.com/vv_vid.mp4"));
  assert.equal(items.some((c) => c.url.includes("vu_ignored.mp4")), false);
});

test("extractMediaFromJsonText(tiktok) picks highest bitrateInfo, prefers playAddr, and extracts imagePost", () => {
  const payload = JSON.stringify({
    itemStruct: {
      video: {
        width: 1080,
        height: 1920,
        bitrateInfo: [
          {
            Bitrate: 500000,
            PlayAddr: {
              Width: 576,
              Height: 1024,
              UrlList: ["https://v16.tiktokcdn.com/low.mp4"],
            },
          },
          {
            Bitrate: 2400000,
            PlayAddr: {
              Width: 1080,
              Height: 1920,
              UrlList: ["data:video/mp4;base64,bad", "https://v16.tiktokcdn.com/best.mp4?tk=1"],
            },
          },
        ],
        playAddr: { urlList: ["https://v16.tiktokcdn.com/play.mp4"] },
        downloadAddr: "https://v16.tiktokcdn.com/download.mp4",
      },
      imagePost: {
        images: [
          {
            imageURL: { urlList: ["https://p16.tiktokcdn.com/slide1.webp", "https://p16.tiktokcdn.com/slide1_alt.webp"] },
            imageWidth: 1080,
            imageHeight: 1440,
          },
          {
            imageURL: { urlList: ["https://p16.tiktokcdn.com/slide2.webp"] },
            imageWidth: 1080,
            imageHeight: 1440,
          },
        ],
      },
    },
  });

  const items = extractMediaFromJsonText("tiktok", payload, "https://www.tiktok.com/@u/video/1");
  assert.ok(items.some((c) => c.url === "https://v16.tiktokcdn.com/best.mp4?tk=1"));
  assert.equal(items.some((c) => c.url.includes("low.mp4")), false);
  assert.ok(items.some((c) => c.url === "https://v16.tiktokcdn.com/play.mp4"));
  assert.equal(items.some((c) => c.url.includes("download.mp4")), false);
  assert.ok(items.some((c) => c.url === "https://p16.tiktokcdn.com/slide1.webp" && c.media_kind === "image"));
  assert.ok(items.some((c) => c.url === "https://p16.tiktokcdn.com/slide2.webp" && c.media_kind === "image"));
  assert.equal(items.some((c) => c.url.startsWith("data:")), false);

  const fallbackPayload = JSON.stringify({
    video: {
      playAddr: "blob:https://www.tiktok.com/123",
      downloadAddr: "https://v16.tiktokcdn.com/fallback_dl.mp4",
    },
  });
  const fallbackItems = extractMediaFromJsonText("tiktok", fallbackPayload, "https://www.tiktok.com/@u/video/2");
  assert.deepEqual(
    fallbackItems.map((c) => c.url),
    ["https://v16.tiktokcdn.com/fallback_dl.mp4"],
  );
});

test("mergeCandidates deduplicates by exact (url, audio_url), keeps higher quality, and caps oldest", () => {
  const existing = [
    {
      url: "https://cdn.example/a.mp4?sig=1",
      audio_url: null,
      width: 480,
      height: 640,
      qualityScore: 480000,
    },
    {
      url: "https://cdn.example/b.jpg?sig=2",
      audio_url: null,
      width: 800,
      height: 800,
      qualityScore: 640000,
    },
  ];
  const incoming = [
    {
      url: "https://cdn.example/a.mp4?sig=1",
      audio_url: null,
      width: 1080,
      height: 1920,
      qualityScore: 900000,
    },
    {
      url: "https://cdn.example/a.mp4?sig=different",
      audio_url: null,
      width: 720,
      height: 1280,
      qualityScore: 720000,
    },
    {
      url: "https://cdn.example/a.mp4?sig=1",
      audio_url: "https://cdn.example/a.m4a?sig=1",
      width: 1080,
      height: 1920,
      qualityScore: 1500000,
    },
  ];

  const merged = mergeCandidates(existing, incoming, 3);
  assert.equal(merged.length, 3);
  // Oldest ("a.mp4?sig=1" without audio) evicted when cap=3 exceeded.
  assert.deepEqual(
    merged.map((c) => [c.url, c.audio_url]),
    [
      ["https://cdn.example/b.jpg?sig=2", null],
      ["https://cdn.example/a.mp4?sig=different", null],
      ["https://cdn.example/a.mp4?sig=1", "https://cdn.example/a.m4a?sig=1"],
    ],
  );

  const keptHigher = mergeCandidates(
    [{ url: "https://cdn.example/same.mp4", audio_url: null, qualityScore: 500, width: 100, height: 100 }],
    [{ url: "https://cdn.example/same.mp4", audio_url: null, qualityScore: 900, width: 200, height: 200 }],
  );
  assert.equal(keptHigher.length, 1);
  assert.equal(keptHigher[0].qualityScore, 900);
});

test("toDirectMediaItems maps to backend DirectMediaItem contract", () => {
  const sourceUrl = "https://www.instagram.com/p/xyz/";
  const direct = toDirectMediaItems(
    [
      {
        id: "v1",
        media_kind: "video",
        url: "https://cdn.example/v.mp4",
        audio_url: "https://cdn.example/a.m4a",
        filename_hint: "clip.mp4",
        headers: { "X-Test": "1" },
      },
      {
        id: "i1",
        media_kind: "image",
        url: "https://cdn.example/img.jpg",
        headers: { Referer: "" },
      },
      {
        id: "bad",
        media_kind: "video",
        url: "blob:https://www.instagram.com/abc",
      },
    ],
    sourceUrl,
  );

  assert.deepEqual(direct, [
    {
      url: "https://cdn.example/v.mp4",
      audio_url: "https://cdn.example/a.m4a",
      filename_hint: "clip.mp4",
      media_kind: "video",
      headers: { Referer: sourceUrl, "X-Test": "1" },
    },
    {
      url: "https://cdn.example/img.jpg",
      audio_url: null,
      filename_hint: null,
      media_kind: "image",
      headers: { Referer: sourceUrl },
    },
  ]);
});

test("isCapturableImgCandidate enforces URL and dimension rules", () => {
  assert.equal(
    isCapturableImgCandidate({
      src: "https://scontent.xx.fbcdn.net/photo.jpg",
      naturalWidth: 200,
      naturalHeight: 150,
    }),
    true,
  );
  assert.equal(
    isCapturableImgCandidate({
      src: "https://scontent.xx.fbcdn.net/small.jpg",
      naturalWidth: 199,
      naturalHeight: 199,
    }),
    false,
  );
  assert.equal(
    isCapturableImgCandidate({
      src: "https://static.xx.fbcdn.net/rsrc.php/icon.png",
      naturalWidth: 512,
      naturalHeight: 512,
    }),
    false,
  );
  assert.equal(
    isCapturableImgCandidate({
      src: "https://static.xx.fbcdn.net/images/emoji/1f600.png",
      naturalWidth: 512,
      naturalHeight: 512,
    }),
    false,
  );
  assert.equal(
    isCapturableImgCandidate({
      src: "https://cdn.example.com/static/logo.png",
      naturalWidth: 512,
      naturalHeight: 512,
    }),
    false,
  );
  assert.equal(
    isCapturableImgCandidate({
      src: "data:image/png;base64,abc",
      naturalWidth: 512,
      naturalHeight: 512,
    }),
    false,
  );
});

test("page-hook.js buffers payloads until fsdl-content-ready, caps oldest, and flushes in order", async () => {
  const hookCode = readFileSync(new URL("./page-hook.js", import.meta.url), "utf8");
  const messageListeners = [];
  const posted = [];
  const scripts = [
    { textContent: JSON.stringify({ playable_url: "https://video.fbcdn.net/script_0.mp4" }) },
  ];

  const mockWindow = {
    location: { origin: "https://www.facebook.com", href: "https://www.facebook.com/reel/1" },
    addEventListener(type, fn) {
      if (type === "message") {
        messageListeners.push(fn);
      }
    },
    postMessage(data, origin) {
      posted.push({ data, origin });
    },
    setTimeout() {
      return 1;
    },
  };

  let nextFetchBody = "";
  mockWindow.fetch = async function () {
    const body = nextFetchBody;
    return {
      ok: true,
      headers: { get: () => "application/json" },
      clone() {
        return {
          text: async () => body,
        };
      },
    };
  };

  const mockDocument = {
    readyState: "complete",
    addEventListener() {},
    querySelectorAll() {
      return scripts;
    },
  };

  vm.runInNewContext(hookCode, {
    window: mockWindow,
    document: mockDocument,
  });

  // 1 initial script payload is buffered, not posted yet.
  assert.equal(posted.length, 0);

  // Send 31 fetch payloads before ready -> total 32, oldest 2 evicted, 30 remain.
  for (let i = 1; i <= 31; i += 1) {
    nextFetchBody = JSON.stringify({ playable_url: `https://video.fbcdn.net/fetch_${i}.mp4` });
    await mockWindow.fetch(`https://www.facebook.com/api/graphql?i=${i}`);
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(posted.length, 0);

  // Add a late-inserted script before signaling content ready.
  scripts.push({
    textContent: JSON.stringify({ playable_url: "https://video.fbcdn.net/late_script.mp4" }),
  });

  // Ignore message from wrong source.
  for (const fn of messageListeners) {
    fn({ source: {}, data: { source: "fsdl-content-ready" } });
  }
  assert.equal(posted.length, 0);

  // Send valid ready signal from window -> flush buffered 30 in order + late script.
  for (const fn of messageListeners) {
    fn({ source: mockWindow, data: { source: "fsdl-content-ready" } });
  }
  assert.equal(posted.length, 31);
  assert.equal(posted[0].origin, "https://www.facebook.com");
  assert.equal(posted[0].data.source, "fsdl-page-hook");
  assert.ok(posted[0].data.text.includes("fetch_2.mp4"));
  assert.ok(posted[29].data.text.includes("fetch_31.mp4"));
  assert.ok(posted[30].data.text.includes("late_script.mp4"));

  // Subsequent payloads post immediately without buffering.
  nextFetchBody = JSON.stringify({ playable_url: "https://video.fbcdn.net/after_ready.mp4" });
  await mockWindow.fetch("https://www.facebook.com/api/graphql?after=1");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(posted.length, 32);
  assert.ok(posted[31].data.text.includes("after_ready.mp4"));
});
