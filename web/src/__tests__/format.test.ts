import { describe, expect, it } from "vitest";
import {
  detectPlatformClient,
  formatBytes,
  formatClientError,
  formatDurationClock,
  formatExpiryCountdown,
  formatJobError,
  formatSpeed,
  friendlyFileType,
  isSafeHttpUrl,
} from "../lib/format.ts";

describe("format utilities", () => {
  it("formats bytes, speeds, and duration clocks", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1536)).toBe("1.50 KB");
    expect(formatBytes(25 * 1024 * 1024)).toBe("25.0 MB");
    expect(formatSpeed(2048)).toBe("2.00 KB/s");
    expect(formatSpeed(0)).toBe("");
    expect(formatDurationClock(125)).toBe("2:05");
    expect(formatDurationClock(3661)).toBe("1:01:01");
    expect(formatDurationClock(0)).toBe("");
  });

  it("formats expiry countdowns", () => {
    const now = 1_700_000_000_000;
    expect(formatExpiryCountdown(now - 1000, now)).toEqual({
      text: "Đã hết hạn",
      expired: true,
      urgent: false,
    });
    expect(formatExpiryCountdown(now + 45_000, now)).toEqual({
      text: "Tự xóa sau 45 giây",
      expired: false,
      urgent: true,
    });
    expect(formatExpiryCountdown(now + 1_800_000, now)).toEqual({
      text: "Tự xóa sau 30 phút",
      expired: false,
      urgent: false,
    });
  });

  it("detects supported platforms and validates safe HTTP URLs", () => {
    expect(detectPlatformClient("https://www.youtube.com/watch?v=dQw4w9WgXcQ")).toBe("youtube");
    expect(detectPlatformClient("https://youtu.be/dQw4w9WgXcQ")).toBe("youtube");
    expect(detectPlatformClient("https://music.youtube.com/watch?v=abc")).toBe("youtube");
    expect(detectPlatformClient("https://www.youtube-nocookie.com/embed/abc")).toBe("youtube");
    expect(detectPlatformClient("https://notyoutube.com/watch?v=abc")).toBe("unknown");
    expect(detectPlatformClient("https://www.tiktokv.com/share/video/123")).toBe("tiktok");
    expect(detectPlatformClient("https://fb.watch/abc/")).toBe("facebook");
    expect(detectPlatformClient("https://www.instagram.com/reel/1/")).toBe("instagram");

    expect(isSafeHttpUrl("https://example.com/a")).toBe(true);
    expect(isSafeHttpUrl("http://example.com/a")).toBe(true);
    expect(isSafeHttpUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeHttpUrl("")).toBe(false);
  });

  it("maps friendly file types", () => {
    expect(friendlyFileType("video/mp4", "clip.mp4")).toBe("Video");
    expect(friendlyFileType("audio/mpeg", "song.mp3")).toBe("Âm thanh");
    expect(friendlyFileType("application/zip", "album.zip")).toBe("Tệp nén");
    expect(friendlyFileType("", "photo.webp")).toBe("Hình ảnh");
  });

  it("prefers server-provided Vietnamese messages and falls back safely", () => {
    expect(
      formatJobError({
        user_error_message: "  Video TikTok này bị giới hạn khu vực.  ",
        error_message: "status == 10231: Region locked",
      }),
    ).toBe("Video TikTok này bị giới hạn khu vực.");
    expect(formatJobError({ error_message: "ERROR: raw english stderr" })).toBe(
      "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
    );
    expect(formatJobError({ user_error_message: "   " })).toBe(
      "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
    );
    expect(formatJobError(null)).toBe(
      "Chưa thể tải nội dung này lúc này. Bạn hãy thử lại hoặc kiểm tra lại đường dẫn.",
    );

    expect(
      formatClientError({
        status: 422,
        code: "external_tool",
        userMessage: "  YouTube đang yêu cầu xác minh không phải bot.  ",
      }),
    ).toBe("YouTube đang yêu cầu xác minh không phải bot.");
    expect(formatClientError({ status: 0, code: "network_error" })).toBe(
      "Không thể kết nối tới máy chủ. Vui lòng kiểm tra mạng và thử lại.",
    );
    expect(formatClientError({ status: 401 })).toBe(
      "Phiên đăng nhập đã hết hạn. Vui lòng đăng nhập lại.",
    );
    expect(formatClientError({ status: 403 })).toBe("Không có quyền truy cập.");
    expect(formatClientError({ status: 404 })).toBe("Không tìm thấy nội dung hoặc tác vụ yêu cầu.");
    expect(formatClientError({ status: 410 })).toBe(
      "Tệp này đã hết thời gian lưu và được dọn dẹp.",
    );
    expect(formatClientError({ status: 413 })).toBe(
      "Yêu cầu gửi lên quá lớn. Vui lòng chọn ít mục hơn rồi thử lại.",
    );
    expect(formatClientError({ status: 429 })).toBe(
      "Bạn thao tác hơi nhanh. Vui lòng đợi một lát rồi thử lại.",
    );
    expect(formatClientError({ status: 502 })).toBe(
      "Máy chủ đang quá tải hoặc gặp sự cố tạm thời. Vui lòng thử lại sau ít phút.",
    );
    expect(formatClientError({ status: 500 })).toBe("Máy chủ đang gặp sự cố. Vui lòng thử lại sau.");
    expect(formatClientError(new Error("raw"), "Không thể thực hiện thao tác.")).toBe(
      "Không thể thực hiện thao tác.",
    );
  });
});
