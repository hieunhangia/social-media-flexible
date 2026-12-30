import assert from "node:assert/strict";
import test from "node:test";

import {
  classifyNetworkResponse,
  isGooglevideoUrl,
  mergeMediaCandidates,
  normalizeSniffedMediaUrl,
  parseContentDispositionFilename,
  parseContentRangeTotal,
} from "./media-sniffer.js";

test("parseContentRangeTotal parses valid byte range totals and rejects unknowns", () => {
  assert.equal(parseContentRangeTotal("bytes 0-1048575/50331648"), 50331648);
  assert.equal(parseContentRangeTotal("bytes */123456"), 123456);
  assert.equal(parseContentRangeTotal("bytes 0-10/*"), 0);
  assert.equal(parseContentRangeTotal("invalid"), 0);
});

test("parseContentDispositionFilename handles RFC 5987 and plain filenames", () => {
  assert.equal(
    parseContentDispositionFilename("attachment; filename*=UTF-8''Video%20Ti%E1%BA%BFng%20Vi%E1%BB%87t.mp4"),
    "Video Tiếng Việt.mp4",
  );
  assert.equal(
    parseContentDispositionFilename('inline; filename="sample_clip.mp4"'),
    "sample_clip.mp4",
  );
  assert.equal(parseContentDispositionFilename("attachment; filename=raw.mp3"), "raw.mp3");
  assert.equal(parseContentDispositionFilename(""), null);
});

test("normalizeSniffedMediaUrl strips bytestart, byteend, and hash", () => {
  const normalized = normalizeSniffedMediaUrl(
    "https://video.fbcdn.net/v/t42/clip.mp4?efg=abc&bytestart=0&byteend=524287#frag",
  );
  assert.equal(normalized, "https://video.fbcdn.net/v/t42/clip.mp4?efg=abc");
  assert.equal(normalizeSniffedMediaUrl("blob:https://example.com/1"), "");
});

test("classifyNetworkResponse detects HLS, DASH, direct video/audio, and filters noise", () => {
  // HLS by MIME
  const hls = classifyNetworkResponse({
    url: "https://cdn.example.com/live/master?token=123",
    statusCode: 200,
    responseHeaders: [{ name: "Content-Type", value: "application/vnd.apple.mpegurl; charset=utf-8" }],
    requestHeaders: [
      { name: "Referer", value: "https://player.example.com/watch" },
      { name: "Origin", value: "https://player.example.com" },
      { name: "Cookie", value: "secret=never-read" },
      { name: "Authorization", value: "Bearer never-read" },
    ],
    pageUrl: "https://site.example.com/movie",
  });
  assert.equal(hls.type, "media");
  assert.equal(hls.candidate.delivery, "manifest_ffmpeg");
  assert.equal(hls.candidate.stream_type, "hls");
  assert.equal(hls.candidate.media_kind, "video");
  assert.equal(hls.candidate.referer, "https://player.example.com/watch");
  assert.equal(hls.candidate.origin, "https://player.example.com");
  assert.equal("cookie" in hls.candidate, false);
  assert.equal("authorization" in hls.candidate, false);
  assert.equal("headers" in hls.candidate, false);

  // HLS by application/mpegurl MIME (disguised extension)
  const hlsAltMime = classifyNetworkResponse({
    url: "https://rr3---sn-abc.example.com/manifest-s1/01003.vl",
    statusCode: 200,
    responseHeaders: [{ name: "Content-Type", value: "application/mpegurl" }],
  });
  assert.equal(hlsAltMime.type, "media");
  assert.equal(hlsAltMime.candidate.delivery, "manifest_ffmpeg");
  assert.equal(hlsAltMime.candidate.stream_type, "hls");

  // HTML soft-404 on .m3u8 / .mpd paths ignored
  for (const bogusUrl of [
    "https://cdn.example.com/playlist.m3u8",
    "https://cdn.example.com/stream.mpd",
  ]) {
    assert.equal(
      classifyNetworkResponse({
        url: bogusUrl,
        statusCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "text/html; charset=utf-8" }],
      }).type,
      "ignore",
    );
  }

  // DASH by extension
  const dash = classifyNetworkResponse({
    url: "https://cdn.example.com/stream/manifest.mpd?sig=1",
    statusCode: 200,
    responseHeaders: [{ name: "Content-Type", value: "application/octet-stream" }],
    pageUrl: "https://site.example.com/",
  });
  assert.equal(dash.type, "media");
  assert.equal(dash.candidate.delivery, "manifest_ffmpeg");
  assert.equal(dash.candidate.stream_type, "dash");

  // Direct MP4 with 206 Content-Range total size
  const mp4 = classifyNetworkResponse({
    url: "https://cdn.example.com/1080p/video.mp4?bytestart=0&byteend=65535",
    statusCode: 206,
    responseHeaders: [
      { name: "Content-Type", value: "video/mp4" },
      { name: "Content-Range", value: "bytes 0-65535/25000000" },
      { name: "Content-Disposition", value: 'attachment; filename="movie_hd.mp4"' },
    ],
    pageUrl: "https://site.example.com/watch",
  });
  assert.equal(mp4.type, "media");
  assert.equal(mp4.candidate.url, "https://cdn.example.com/1080p/video.mp4");
  assert.equal(mp4.candidate.size_bytes, 25000000);
  assert.equal(mp4.candidate.height, 1080);
  assert.equal(mp4.candidate.filename_hint, "movie_hd.mp4");
  assert.equal(mp4.candidate.delivery, "direct_http");

  // Small video (< 100 KB) ignored
  const tinyVideo = classifyNetworkResponse({
    url: "https://cdn.example.com/ad.mp4",
    statusCode: 200,
    responseHeaders: [
      { name: "Content-Type", value: "video/mp4" },
      { name: "Content-Length", value: "50000" },
    ],
  });
  assert.equal(tinyVideo.type, "ignore");

  // Direct audio >= 64 KB
  const mp3 = classifyNetworkResponse({
    url: "https://cdn.example.com/track.mp3",
    statusCode: 200,
    responseHeaders: [
      { name: "Content-Type", value: "audio/mpeg" },
      { name: "Content-Length", value: "3500000" },
    ],
  });
  assert.equal(mp3.type, "media");
  assert.equal(mp3.candidate.media_kind, "audio");
  assert.equal(mp3.candidate.size_bytes, 3500000);

  // Small audio (< 64 KB) ignored
  const tinyAudio = classifyNetworkResponse({
    url: "https://cdn.example.com/ping.mp3",
    statusCode: 200,
    responseHeaders: [
      { name: "Content-Type", value: "audio/mpeg" },
      { name: "Content-Length", value: "12000" },
    ],
  });
  assert.equal(tinyAudio.type, "ignore");

  // Segments and non-media ignored
  for (const noiseUrl of [
    "https://cdn.example.com/seg_001.ts",
    "https://cdn.example.com/chunk.m4s",
    "https://cdn.example.com/subs.vtt",
    "https://cdn.example.com/page.html",
    "https://cdn.example.com/app.js",
    "https://social-media-flexible.hieunhangia.dpdns.org/dl/file/1/0",
  ]) {
    assert.equal(
      classifyNetworkResponse({
        url: noiseUrl,
        statusCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
      }).type,
      "ignore",
      `expected ${noiseUrl} to be ignored`,
    );
  }

  // Own app ignored even with mp4 extension
  assert.equal(
    classifyNetworkResponse({
      url: "https://social-media-flexible.hieunhangia.dpdns.org/video.mp4",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    }).type,
    "ignore",
  );

  // YouTube googlevideo returns youtube_stream instead of direct IP-locked URL
  assert.equal(isGooglevideoUrl("https://rr4---sn-abc.googlevideo.com/videoplayback?id=1"), true);
  assert.equal(isGooglevideoUrl("https://evilgooglevideo.com/videoplayback"), false);
  assert.equal(
    classifyNetworkResponse({
      url: "https://rr4---sn-abc.googlevideo.com/videoplayback?expire=999",
      statusCode: 206,
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    }).type,
    "youtube_stream",
  );
});

test("mergeMediaCandidates enriches paired HD+AUDIO with network size_bytes without duplicating", () => {
  const existing = [
    {
      id: "v-pair",
      media_kind: "video",
      delivery: "direct_http",
      stream_type: "dash_pair",
      url: "https://video.fbcdn.net/v1080.mp4?sig=1",
      audio_url: "https://video.fbcdn.net/a128.m4a?sig=1",
      width: 1080,
      height: 1920,
      size_bytes: 0,
      label: "1080p HD+AUDIO",
      qualityScore: 1_580_000,
      detectedAt: 100,
    },
  ];
  const incoming = [
    {
      id: "v-net",
      media_kind: "video",
      delivery: "direct_http",
      stream_type: "direct",
      url: "https://video.fbcdn.net/v1080.mp4?sig=1&bytestart=0&byteend=999",
      audio_url: null,
      mime_type: "video/mp4",
      size_bytes: 18_000_000,
      referer: "https://www.facebook.com/reel/1",
      label: "MP4 Video",
      qualityScore: 700_180,
      detectedAt: 200,
    },
    {
      id: "hls-1",
      media_kind: "video",
      delivery: "manifest_ffmpeg",
      stream_type: "hls",
      url: "https://cdn.example.com/master.m3u8",
      audio_url: null,
      size_bytes: 0,
      label: "HLS Master (.m3u8)",
      qualityScore: 1_000_000,
      detectedAt: 300,
    },
  ];

  const merged = mergeMediaCandidates(existing, incoming, 10);
  assert.equal(merged.length, 2);
  // Sorted by qualityScore desc: paired HD+AUDIO first, HLS second.
  assert.equal(merged[0].label, "1080p HD+AUDIO");
  assert.equal(merged[0].audio_url, "https://video.fbcdn.net/a128.m4a?sig=1");
  assert.equal(merged[0].size_bytes, 18_000_000);
  assert.equal(merged[0].mime_type, "video/mp4");
  assert.equal(merged[0].referer, "https://www.facebook.com/reel/1");
  assert.equal(merged[1].url, "https://cdn.example.com/master.m3u8");
});
