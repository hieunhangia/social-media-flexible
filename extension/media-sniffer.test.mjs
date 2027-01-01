import assert from "node:assert/strict";
import test from "node:test";

import {
  classifyNetworkResponse,
  extractAudioBitrateHint,
  extractVideoResolutionHint,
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

  // YouTube googlevideo and 4-platform URLs/pageUrls are ignored
  assert.equal(isGooglevideoUrl("https://rr4---sn-abc.googlevideo.com/videoplayback?id=1"), true);
  assert.equal(isGooglevideoUrl("https://evilgooglevideo.com/videoplayback"), false);
  for (const ignoredCase of [
    {
      url: "https://rr4---sn-abc.googlevideo.com/videoplayback?expire=999",
      pageUrl: "https://movie.example/ep1",
    },
    {
      url: "https://cdn.example.com/stream.m3u8",
      pageUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    },
    {
      url: "https://cdn.example.com/stream.m3u8",
      pageUrl: "https://www.facebook.com/reel/123",
    },
    {
      url: "https://cdn.example.com/stream.mp4",
      pageUrl: "https://www.instagram.com/p/Cx123/",
    },
    {
      url: "https://cdn.example.com/stream.mp4",
      pageUrl: "https://www.tiktok.com/@u/video/7123456789",
    },
    {
      url: "https://www.facebook.com/video.mp4",
      pageUrl: "https://movie.example/ep1",
    },
  ]) {
    assert.equal(
      classifyNetworkResponse({
        url: ignoredCase.url,
        statusCode: 206,
        responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
        pageUrl: ignoredCase.pageUrl,
      }).type,
      "ignore",
      `expected ${ignoredCase.url} on ${ignoredCase.pageUrl} to be ignored`,
    );
  }
});

test("mergeMediaCandidates deduplicates by normalized URL, enriches size/quality, and sorts cleanly", () => {
  const existing = [
    {
      id: "v-dom",
      media_kind: "video",
      delivery: "direct_http",
      stream_type: "direct",
      url: "https://cdn.example.com/v1080.mp4?sig=1",
      width: 1920,
      height: 1080,
      duration_sec: 120,
      size_bytes: 0,
      quality_source: "metadata",
      label: "1080p Video",
      qualityScore: 720_000,
      detectedAt: 100,
    },
  ];
  const incoming = [
    {
      id: "v-net",
      media_kind: "video",
      delivery: "direct_http",
      stream_type: "direct",
      url: "https://cdn.example.com/v1080.mp4?sig=1&bytestart=0&byteend=999",
      mime_type: "video/mp4",
      size_bytes: 18_000_000,
      referer: "https://movie.example/ep1",
      origin: "https://movie.example",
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
      size_bytes: 0,
      label: "HLS Master (.m3u8)",
      qualityScore: 1_000_000,
      detectedAt: 300,
    },
    {
      id: "dash-1",
      media_kind: "video",
      delivery: "manifest_ffmpeg",
      stream_type: "dash",
      url: "https://cdn.example.com/manifest.mpd",
      size_bytes: 0,
      label: "DASH Stream (.mpd)",
      qualityScore: 880_000,
      detectedAt: 250,
    },
  ];

  const merged = mergeMediaCandidates(existing, incoming, 10);
  assert.equal(merged.length, 3);
  // Sorted by qualityScore desc: HLS master first, DASH second, direct MP4 third.
  assert.equal(merged[0].url, "https://cdn.example.com/master.m3u8");
  assert.equal(merged[1].url, "https://cdn.example.com/manifest.mpd");
  assert.equal(merged[2].url, "https://cdn.example.com/v1080.mp4?sig=1");
  assert.equal(merged[2].width, 1920);
  assert.equal(merged[2].height, 1080);
  assert.equal(merged[2].quality_source, "metadata");
  assert.equal(merged[2].duration_sec, 120);
  assert.equal(merged[2].size_bytes, 18_000_000);
  assert.equal(merged[2].mime_type, "video/mp4");
  assert.equal(merged[2].referer, "https://movie.example/ep1");
  assert.equal(merged[2].origin, "https://movie.example");
});

test("extractVideoResolutionHint and extractAudioBitrateHint parse reliable hints and avoid false positives", () => {
  assert.deepEqual(extractVideoResolutionHint("https://cdn.example.com/1920x1080/video.mp4"), {
    width: 1920,
    height: 1080,
  });
  assert.deepEqual(extractVideoResolutionHint("https://cdn.example.com/clips/720p.mp4"), {
    width: 0,
    height: 720,
  });
  assert.deepEqual(extractVideoResolutionHint("https://cdn.example.com/v.mp4?quality=1080p"), {
    width: 0,
    height: 1080,
  });
  // Bare numeric path segment is NOT treated as resolution
  assert.deepEqual(extractVideoResolutionHint("https://cdn.example.com/posts/720/video.mp4"), {
    width: 0,
    height: 0,
  });

  assert.equal(extractAudioBitrateHint("https://cdn.example.com/track_320kbps.mp3"), 320);
  assert.equal(extractAudioBitrateHint("https://cdn.example.com/audio-128k.m4a"), 128);
  assert.equal(extractAudioBitrateHint("https://cdn.example.com/track.mp3?abr=192"), 192);
  assert.equal(extractAudioBitrateHint("https://cdn.example.com/track.m4a?bitrate=128000"), 128);
  assert.equal(extractAudioBitrateHint("https://cdn.example.com/track.mp3"), 0);
});

test("classifyNetworkResponse populates bitrate_kbps and quality_source", () => {
  const audio = classifyNetworkResponse({
    url: "https://cdn.example.com/song_192kbps.mp3",
    statusCode: 200,
    responseHeaders: [
      { name: "Content-Type", value: "audio/mpeg" },
      { name: "Content-Length", value: "4000000" },
    ],
  });
  assert.equal(audio.type, "media");
  assert.equal(audio.candidate.bitrate_kbps, 192);
  assert.equal(audio.candidate.quality_source, "hint");

  const video = classifyNetworkResponse({
    url: "https://cdn.example.com/720p/video.mp4",
    statusCode: 200,
    responseHeaders: [
      { name: "Content-Type", value: "video/mp4" },
      { name: "Content-Length", value: "8000000" },
    ],
  });
  assert.equal(video.type, "media");
  assert.equal(video.candidate.height, 720);
  assert.equal(video.candidate.quality_source, "hint");
});

test("mergeMediaCandidates honors probe confidence, derives audio bitrate, and upgrades audio manifests", () => {
  // Probed dimensions overwrite higher URL hint
  const probedOverHint = mergeMediaCandidates(
    [
      {
        media_kind: "video",
        delivery: "direct_http",
        url: "https://cdn.example.com/1080p/clip.mp4",
        width: 0,
        height: 1080,
        quality_source: "hint",
        label: "1080p MP4 Video",
        qualityScore: 700_000,
      },
    ],
    [
      {
        media_kind: "video",
        delivery: "direct_http",
        url: "https://cdn.example.com/1080p/clip.mp4",
        width: 1280,
        height: 720,
        quality_source: "probe",
        label: "MP4 Video",
        qualityScore: 700_000,
      },
    ],
  );
  assert.equal(probedOverHint[0].width, 1280);
  assert.equal(probedOverHint[0].height, 720);
  assert.equal(probedOverHint[0].quality_source, "probe");

  // Audio size_bytes + DOM duration_sec derives bitrate_kbps
  const derivedAudio = mergeMediaCandidates(
    [
      {
        media_kind: "audio",
        delivery: "direct_http",
        url: "https://cdn.example.com/podcast.mp3",
        size_bytes: 1_600_000,
        duration_sec: 0,
        bitrate_kbps: 0,
        qualityScore: 500_000,
      },
    ],
    [
      {
        media_kind: "audio",
        delivery: "direct_http",
        url: "https://cdn.example.com/podcast.mp3",
        size_bytes: 0,
        duration_sec: 100,
        bitrate_kbps: 0,
        qualityScore: 520_000,
      },
    ],
  );
  assert.equal(derivedAudio[0].bitrate_kbps, 128);

  // Audio-only probe upgrades provisional video manifest to audio
  const upgradedManifest = mergeMediaCandidates(
    [
      {
        media_kind: "video",
        delivery: "manifest_ffmpeg",
        stream_type: "hls",
        url: "https://cdn.example.com/audio.m3u8",
        width: 0,
        height: 0,
        label: "HLS Stream (.m3u8)",
        qualityScore: 900_000,
      },
    ],
    [
      {
        media_kind: "audio",
        delivery: "manifest_ffmpeg",
        stream_type: "hls",
        url: "https://cdn.example.com/audio.m3u8",
        width: 0,
        height: 0,
        bitrate_kbps: 128,
        quality_source: "probe",
        qualityScore: 900_000,
      },
    ],
  );
  assert.equal(upgradedManifest[0].media_kind, "audio");
  assert.equal(upgradedManifest[0].label, "HLS Audio (.m3u8)");
  assert.equal(upgradedManifest[0].bitrate_kbps, 128);
});

test("classifyNetworkResponse and mergeMediaCandidates preserve frame_id and rank player below hint/metadata/probe", () => {
  const hls = classifyNetworkResponse({
    url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
    statusCode: 200,
    responseHeaders: [{ name: "Content-Type", value: "application/mpegurl" }],
    frameId: 42,
  });
  assert.equal(hls.type, "media");
  assert.equal(hls.candidate.frame_id, 42);

  // hint overrides player
  const hintOverPlayer = mergeMediaCandidates(
    [
      {
        media_kind: "video",
        delivery: "manifest_ffmpeg",
        stream_type: "hls",
        url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
        width: 640,
        height: 360,
        quality_source: "player",
        frame_id: 42,
        qualityScore: 900_000,
      },
    ],
    [
      {
        media_kind: "video",
        delivery: "manifest_ffmpeg",
        stream_type: "hls",
        url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
        width: 0,
        height: 720,
        quality_source: "hint",
        frame_id: -1,
        qualityScore: 900_000,
      },
    ],
  );
  assert.equal(hintOverPlayer[0].height, 720);
  assert.equal(hintOverPlayer[0].quality_source, "hint");
  assert.equal(hintOverPlayer[0].frame_id, 42);

  // probe overrides hint
  const probeOverHint = mergeMediaCandidates(hintOverPlayer, [
    {
      media_kind: "video",
      delivery: "manifest_ffmpeg",
      stream_type: "hls",
      url: "https://rr3---sn-8pxuuxa-i5ozr.gooqlevideo.com/manifest-s1/01003.vl",
      width: 1920,
      height: 1080,
      quality_source: "probe",
      frame_id: -1,
      qualityScore: 900_000,
    },
  ]);
  assert.equal(probeOverHint[0].width, 1920);
  assert.equal(probeOverHint[0].height, 1080);
  assert.equal(probeOverHint[0].quality_source, "probe");
  assert.equal(probeOverHint[0].frame_id, 42);
});
