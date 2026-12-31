import { describe, expect, it } from "vitest";
import {
  buildCreateJobBody,
  decodeBase64Url,
  decodeCaptureHash,
  summarizeCaptureMedia,
} from "../lib/capture-payload.ts";

function encodeBase64Url(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const b of bytes) {
    binary += String.fromCharCode(b);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

describe("capture-payload", () => {
  it("round-trips Base64URL with Vietnamese UTF-8 and emoji", () => {
    const sample = JSON.stringify({
      title: "Video tiếng Việt 🎬🔥 — thử nghiệm #1",
      url: "https://cdn.example.com/item.jpg?token=abc+def/ghi=123",
    });
    const encoded = encodeBase64Url(sample);
    expect(decodeBase64Url(encoded)).toBe(sample);
  });

  it("decodes direct MP4 + DASH + HLS manifest payloads and builds CreateJobPayload", () => {
    const hash = `#payload=${encodeBase64Url(
      JSON.stringify({
        source_url: "https://www.facebook.com/reel/999",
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
      }),
    )}`;

    const decoded = decodeCaptureHash(hash);
    expect(decoded.ok).toBe(true);
    if (!decoded.ok) return;

    expect(decoded.payload.platform).toBe("facebook");
    expect(decoded.payload.items[0].audio_url).toBe("https://video.fbcdn.net/a128.m4a");
    expect(decoded.payload.items[1].delivery).toBe("manifest_ffmpeg");

    const summary = summarizeCaptureMedia(decoded.payload);
    expect(summary.lane).toBe("direct");
    expect(summary.hasManifest).toBe(true);
    expect(summary.hasDashAudio).toBe(true);
    expect(summary.totalKnownBytes).toBe(12_500_000);

    expect(
      buildCreateJobBody(decoded.payload, {
        titleOverride: "Custom Title",
        selectedIndices: [0],
      }),
    ).toEqual({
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
  });

  it("handles server-lane YouTube payloads, tampered platforms, and invalid hashes", () => {
    const ytHash = `#payload=${encodeBase64Url(
      JSON.stringify({
        source_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        title: "YouTube Clip",
        items: [],
      }),
    )}`;
    const ytDecoded = decodeCaptureHash(ytHash);
    expect(ytDecoded.ok).toBe(true);
    if (!ytDecoded.ok) return;
    expect(summarizeCaptureMedia(ytDecoded.payload).lane).toBe("server");
    expect(buildCreateJobBody(ytDecoded.payload)).toEqual({
      source_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
      title: "YouTube Clip",
    });

    const tamperedHash = `#payload=${encodeBase64Url(
      JSON.stringify({
        source_url: "https://example.com/v",
        platform: 'evil" onclick="alert(1)',
        items: [],
      }),
    )}`;
    const tampered = decodeCaptureHash(tamperedHash);
    expect(tampered.ok).toBe(true);
    if (!tampered.ok) return;
    expect(tampered.payload.platform).toBe("unknown");

    expect(decodeCaptureHash("").ok).toBe(false);
    expect(decodeCaptureHash("#payload=!!!").ok).toBe(false);
  });
});
