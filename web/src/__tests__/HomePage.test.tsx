import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App.tsx";

class MockWebSocket {
  static OPEN = 1;
  readyState = MockWebSocket.OPEN;
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;

  constructor() {
    window.setTimeout(() => {
      this.onopen?.();
    }, 0);
  }

  close() {
    this.readyState = 3;
  }
}

describe("HomePage", () => {
  beforeEach(() => {
    window.localStorage.clear();
    window.localStorage.setItem("smf_api_token", "test-secret-token");
    window.history.replaceState({}, "", "/");
    vi.stubGlobal("WebSocket", MockWebSocket);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("does not render inspect loading banner on initial load", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ jobs: [] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText("Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu.")).toBeInTheDocument();
    });

    expect(screen.queryByText("Đang kiểm tra các tùy chọn chất lượng...")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Chọn chất lượng tải")).not.toBeInTheDocument();
  });

  it("opens CookieModal on 422 requires_cookie, retries inspect, and submits selected download", async () => {
    const user = userEvent.setup();
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url.startsWith("/api/jobs?")) {
        return new Response(JSON.stringify({ jobs: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        if (!body.cookie_code) {
          return new Response(
            JSON.stringify({
              error: {
                code: "external_tool",
                detail_code: "youtube_bot_check",
                message: "Sign in to confirm you're not a bot",
                user_message: "YouTube yêu cầu xác minh không phải bot.",
                requires_cookie: true,
              },
            }),
            { status: 422, headers: { "Content-Type": "application/json" } },
          );
        }
        return new Response(
          JSON.stringify({
            source_url: body.source_url,
            platform: "youtube",
            media_kind: "video",
            title: "Demo YouTube Video",
            duration_seconds: 125,
            thumbnail_url: null,
            video_options: [
              {
                id: "137",
                label: "1080p (~20 MB)",
                ext: "mp4",
                height: 1080,
                width: 1920,
                fps: 30,
                vcodec: "avc1",
                acodec: null,
                tbr_kbps: 2000,
                abr_kbps: null,
                filesize_bytes: 20_000_000,
                has_video: true,
                has_audio: false,
                protocol: "https",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            audio_options: [
              {
                id: "251",
                label: "160 kbps",
                ext: "webm",
                height: null,
                width: null,
                fps: null,
                vcodec: null,
                acodec: "opus",
                tbr_kbps: 160,
                abr_kbps: 160,
                filesize_bytes: 2_000_000,
                has_video: false,
                has_audio: true,
                protocol: "https",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            default_video_id: "137",
            default_audio_id: "251",
            item_count: 1,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs" && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        expect(body).toEqual({
          source_url: "https://www.youtube.com/watch?v=DEzVl6JQ2mc",
          title: "Demo YouTube Video",
          download_mode: "merged",
          video_format_id: "137",
          audio_format_id: "251",
          cookie_code: "smfc1:valid-test-cookie",
        });
        return new Response(
          JSON.stringify({
            id: "job-1",
            source_url: body.source_url,
            platform: "youtube",
            lane: "server",
            media_kind: "video",
            title: "Demo YouTube Video",
            status: "queued",
            progress_percent: 0,
            downloaded_bytes: 0,
            total_bytes: null,
            speed_bps: 0,
            output_files: [],
            expires_at_ms: null,
            error_message: null,
            created_at_ms: Date.now(),
            updated_at_ms: Date.now(),
            error_code: null,
            user_error_message: null,
            requires_cookie: false,
          }),
          { status: 201, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    const urlInput = screen.getByLabelText("Đường dẫn video hoặc bài viết");
    await user.type(urlInput, "https://www.youtube.com/watch?v=DEzVl6JQ2mc");
    await user.click(screen.getByRole("button", { name: "Kiểm tra link" }));

    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    expect(screen.getByRole("dialog")).toHaveTextContent("YouTube yêu cầu xác minh không phải bot.");

    const cookieInput = screen.getByLabelText("Chuỗi cookie từ extension");
    await user.type(cookieInput, "smfc1:valid-test-cookie");
    await user.click(screen.getByRole("button", { name: "Tiếp tục" }));

    expect(await screen.findByText("Demo YouTube Video")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Chất lượng hình ảnh")).toHaveValue("137");
    expect(screen.getByLabelText("Chất lượng âm thanh")).toHaveValue("251");

    await user.click(screen.getByRole("button", { name: /Tải xuống/ }));

    expect(await screen.findByText("Đang trong hàng chờ...")).toBeInTheDocument();
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/jobs",
      expect.objectContaining({ method: "POST" }),
    );
  });
});
