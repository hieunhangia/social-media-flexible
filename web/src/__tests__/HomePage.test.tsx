import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App.tsx";
import { COOKIE_STORAGE_KEY } from "../lib/cookie-storage.ts";
import { HISTORY_STORAGE_KEY, loadJobHistory, saveJobHistory } from "../lib/history-storage.ts";
import type { ApiJob } from "../types/api.ts";

class MockWebSocket {
  static OPEN = 1;
  static instances: MockWebSocket[] = [];
  readyState = MockWebSocket.OPEN;
  sent: string[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: (() => void) | null = null;

  constructor() {
    MockWebSocket.instances.push(this);
    window.setTimeout(() => {
      this.onopen?.();
    }, 0);
  }

  send(data: string) {
    this.sent.push(data);
  }

  emit(payload: unknown) {
    this.onmessage?.({ data: JSON.stringify(payload) });
  }

  close() {
    this.readyState = 3;
  }
}

function makeJob(overrides: Partial<ApiJob> = {}): ApiJob {
  const now = Date.now();
  return {
    id: "job-1",
    source_url: "https://www.youtube.com/watch?v=DEzVl6JQ2mc",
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
    created_at_ms: now,
    updated_at_ms: now,
    error_code: null,
    user_error_message: null,
    requires_cookie: false,
    ...overrides,
  };
}

describe("HomePage", () => {
  beforeEach(() => {
    MockWebSocket.instances = [];
    window.localStorage.clear();
    window.localStorage.setItem("smf_api_token", "test-secret-token");
    window.history.replaceState({}, "", "/");
    vi.stubGlobal("WebSocket", MockWebSocket);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("does not render inspect loading banner on initial load and never calls GET /api/jobs", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    render(<App />);
    await waitFor(() => {
      expect(
        screen.getByText("Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu."),
      ).toBeInTheDocument();
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/auth/verify", expect.anything());
    expect(
      fetchMock.mock.calls.some(([url]) => String(url).startsWith("/api/jobs")),
    ).toBe(false);
    expect(screen.queryByText("Đang kiểm tra các tùy chọn chất lượng...")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Chọn chất lượng tải")).not.toBeInTheDocument();
  });

  it("opens CookieModal on 422 requires_cookie, retries inspect, submits job, and persists across remount", async () => {
    const user = userEvent.setup();
    const inspectBodies: Array<Record<string, unknown>> = [];
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        inspectBodies.push(body);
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
        return new Response(JSON.stringify(makeJob({ id: "job-1", source_url: body.source_url })), {
          status: 201,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/jobs/job-1") {
        return new Response(
          JSON.stringify(makeJob({ id: "job-1", status: "completed", progress_percent: 100 })),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    const first = render(<App />);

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
    expect(window.localStorage.getItem(HISTORY_STORAGE_KEY)).toContain("job-1");
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBe("smfc1:valid-test-cookie");
    first.unmount();

    // Remount loads history & cookie from localStorage and automatically sends saved cookie
    render(<App />);
    expect(await screen.findByText("Demo YouTube Video")).toBeInTheDocument();
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith("/api/jobs/job-1", expect.anything());
    });

    const urlInputAfterRemount = screen.getByLabelText("Đường dẫn video hoặc bài viết");
    await user.type(urlInputAfterRemount, "https://www.youtube.com/watch?v=SECOND");
    await user.click(screen.getByRole("button", { name: "Kiểm tra link" }));

    await waitFor(() => {
      expect(inspectBodies[inspectBodies.length - 1]).toEqual({
        source_url: "https://www.youtube.com/watch?v=SECOND",
        cookie_code: "smfc1:valid-test-cookie",
      });
    });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("manages saved cookie in Settings panel (validate, save, clear)", async () => {
    const user = userEvent.setup();
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    render(<App />);
    await user.click(screen.getByRole("button", { name: "Cài đặt" }));

    const cookieInput = await screen.findByLabelText("Cookie tải video");
    await user.type(cookieInput, "bad-value");
    await user.click(screen.getByRole("button", { name: "Lưu cookie" }));
    expect(
      await screen.findByText(
        'Chuỗi cookie không đúng định dạng. Hãy nhấn "Copy cookie tải video" trên extension.',
      ),
    ).toBeInTheDocument();
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBeNull();

    await user.clear(cookieInput);
    await user.type(cookieInput, "smfc1:settings-cookie");
    await user.click(screen.getByRole("button", { name: "Lưu cookie" }));
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBe("smfc1:settings-cookie");
    expect(
      await screen.findByText("Đã lưu chuỗi cookie trên trình duyệt này."),
    ).toBeInTheDocument();

    await user.clear(cookieInput);
    const encodedPayload = btoa(
      JSON.stringify({
        v: 1,
        domains: ["youtube.com", "facebook.com"],
        cookies: [
          { domain: ".youtube.com", name: "SID", value: "1" },
          { domain: ".facebook.com", name: "c_user", value: "2" },
        ],
      }),
    )
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/, "");
    const encodedCookie = `smfc1:${encodedPayload}`;
    await user.type(cookieInput, encodedCookie);
    await user.click(screen.getByRole("button", { name: "Lưu cookie" }));
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBe(encodedCookie);
    expect(
      await screen.findByText("Đã lưu cookie trên trình duyệt (youtube.com, facebook.com)."),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Xóa cookie" }));
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBeNull();
    expect(
      screen.queryByText("Đã lưu cookie trên trình duyệt (youtube.com, facebook.com)."),
    ).not.toBeInTheDocument();
  });

  it("reconciles missing active jobs on ws job_not_found, retries via POST on 404, deletes on 404, and clears history", async () => {
    const user = userEvent.setup();
    vi.spyOn(window, "confirm").mockReturnValue(true);
    window.localStorage.setItem(COOKIE_STORAGE_KEY, "smfc1:retry-cookie");

    saveJobHistory([
      makeJob({ id: "missing-active", title: "Active Before Restart", status: "downloading" }),
      makeJob({ id: "stale-done", title: "Completed History", status: "completed" }),
    ]);

    const retryBodies: unknown[] = [];
    const postBodies: unknown[] = [];
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/jobs/missing-active" && (!init?.method || init.method === "GET")) {
        return new Response(
          JSON.stringify({ error: { code: "not_found", message: "missing" } }),
          { status: 404, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs/missing-active/retry" && init?.method === "POST") {
        retryBodies.push(init.body ? JSON.parse(String(init.body)) : null);
        return new Response(
          JSON.stringify({ error: { code: "not_found", message: "missing" } }),
          { status: 404, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs" && init?.method === "POST") {
        postBodies.push(init.body ? JSON.parse(String(init.body)) : null);
        return new Response(
          JSON.stringify(
            makeJob({
              id: "retried-new",
              title: "Active Before Restart",
              status: "queued",
            }),
          ),
          { status: 201, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs/retried-new" && init?.method === "DELETE") {
        return new Response(
          JSON.stringify({ error: { code: "not_found", message: "gone" } }),
          { status: 404, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(
      await screen.findByText("Tác vụ bị gián đoạn do máy chủ khởi động lại hoặc không còn tồn tại."),
    ).toBeInTheDocument();

    // Also verify ws job_not_found handler works on a newly subscribed job
    await waitFor(() => {
      expect(MockWebSocket.instances.length).toBeGreaterThan(0);
    });

    // Retry forwards saved cookie_code and on 404 falls back to POST /api/jobs with cookie_code
    await user.click(screen.getByRole("button", { name: "Thử lại" }));
    await waitFor(() => {
      expect(retryBodies).toEqual([{ cookie_code: "smfc1:retry-cookie" }]);
      expect(postBodies).toEqual([
        {
          source_url: "https://www.youtube.com/watch?v=DEzVl6JQ2mc",
          title: "Active Before Restart",
          cookie_code: "smfc1:retry-cookie",
        },
      ]);
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/jobs",
        expect.objectContaining({ method: "POST" }),
      );
      expect(loadJobHistory().some((j) => j.id === "retried-new")).toBe(true);
      expect(loadJobHistory().some((j) => j.id === "missing-active")).toBe(false);
    });

    // WS job_not_found turns active job into failed
    act(() => {
      MockWebSocket.instances[0]?.emit({ type: "job_not_found", id: "retried-new" });
    });
    expect(
      await screen.findByText("Tác vụ bị gián đoạn do máy chủ khởi động lại hoặc không còn tồn tại."),
    ).toBeInTheDocument();

    // Delete on 404 still removes from localStorage
    const deleteButtons = screen.getAllByRole("button", { name: "Xóa" });
    await user.click(deleteButtons[0]!);
    await waitFor(() => {
      expect(loadJobHistory().some((j) => j.id === "retried-new")).toBe(false);
    });

    // Clear history removes remaining terminal jobs
    await user.click(screen.getByRole("button", { name: "Xóa lịch sử" }));
    await waitFor(() => {
      expect(loadJobHistory()).toEqual([]);
      expect(
        screen.getByText("Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu."),
      ).toBeInTheDocument();
    });
  });

  it("pre-fills input, auto-inspects once, and keeps ?url= in window.location.search", async () => {
    const targetUrl = "https://www.youtube.com/watch?v=abc";
    const expectedSearch = `?url=${encodeURIComponent(targetUrl)}`;
    window.history.replaceState({}, "", `/${expectedSearch}`);

    const inspectBodies: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        inspectBodies.push(body);
        return new Response(
          JSON.stringify({
            source_url: body.source_url,
            platform: "youtube",
            media_kind: "video",
            title: "Auto Inspected Video",
            duration_seconds: 90,
            thumbnail_url: null,
            video_options: [
              {
                id: "137",
                label: "1080p",
                ext: "mp4",
                height: 1080,
                width: 1920,
                fps: 30,
                vcodec: "avc1",
                acodec: null,
                tbr_kbps: 2000,
                abr_kbps: null,
                filesize_bytes: 10_000_000,
                has_video: true,
                has_audio: false,
                protocol: "https",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            audio_options: [],
            default_video_id: "137",
            default_audio_id: null,
            item_count: 1,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(screen.getByLabelText("Đường dẫn video hoặc bài viết")).toHaveValue(targetUrl);
    expect(await screen.findByText("Auto Inspected Video")).toBeInTheDocument();
    expect(inspectBodies).toEqual([{ source_url: targetUrl }]);
    expect(window.location.search).toBe(expectedSearch);
  });

  it("forwards referer and origin for query URL and does not leak them to a manually entered URL", async () => {
    const user = userEvent.setup();
    const hlsUrl = "https://cdn.example.com/stream.m3u8";
    const otherUrl = "https://www.youtube.com/watch?v=manual";
    const referer = "https://site.example/watch";
    const origin = "https://site.example";
    window.history.replaceState(
      {},
      "",
      `/?url=${encodeURIComponent(hlsUrl)}&referer=${encodeURIComponent(referer)}&origin=${encodeURIComponent(origin)}`,
    );

    const jobBodies: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        return new Response(
          JSON.stringify({
            source_url: body.source_url,
            platform: "unknown",
            media_kind: "video",
            title: body.source_url === hlsUrl ? "HLS Stream" : "Manual Video",
            duration_seconds: 60,
            thumbnail_url: null,
            video_options: [
              {
                id: "best",
                label: "720p",
                ext: "mp4",
                height: 720,
                width: 1280,
                fps: 30,
                vcodec: "h264",
                acodec: "aac",
                tbr_kbps: 1500,
                abr_kbps: 128,
                filesize_bytes: 5_000_000,
                has_video: true,
                has_audio: true,
                protocol: "m3u8",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            audio_options: [],
            default_video_id: "best",
            default_audio_id: null,
            item_count: 1,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        jobBodies.push(body);
        return new Response(
          JSON.stringify(makeJob({ id: `job-${jobBodies.length}`, source_url: String(body.source_url) })),
          { status: 201, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(await screen.findByText("HLS Stream")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Tải xuống/ }));
    await waitFor(() => {
      expect(jobBodies).toHaveLength(1);
    });
    expect(jobBodies[0]).toEqual({
      source_url: hlsUrl,
      title: "HLS Stream",
      referer,
      origin,
      download_mode: "merged",
      video_format_id: "best",
    });

    // Edit URL input manually and submit; input must not be overwritten and headers must not leak
    const urlInput = screen.getByLabelText("Đường dẫn video hoặc bài viết");
    await user.clear(urlInput);
    await user.type(urlInput, otherUrl);
    expect(urlInput).toHaveValue(otherUrl);

    await user.click(screen.getByRole("button", { name: "Kiểm tra link" }));
    expect(await screen.findByText("Manual Video")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Tải xuống/ }));
    await waitFor(() => {
      expect(jobBodies).toHaveLength(2);
    });
    expect(jobBodies[1]).toEqual({
      source_url: otherUrl,
      title: "Manual Video",
      download_mode: "merged",
      video_format_id: "best",
    });
  });

  it("ignores unsafe referer and origin query params", async () => {
    const user = userEvent.setup();
    const hlsUrl = "https://cdn.example.com/stream.m3u8";
    window.history.replaceState(
      {},
      "",
      `/?url=${encodeURIComponent(hlsUrl)}&referer=${encodeURIComponent("javascript:alert(1)")}&origin=${encodeURIComponent("javascript:alert(2)")}`,
    );

    const jobBodies: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        return new Response(
          JSON.stringify({
            source_url: body.source_url,
            platform: "unknown",
            media_kind: "video",
            title: "Safe Headers Video",
            duration_seconds: 30,
            thumbnail_url: null,
            video_options: [
              {
                id: "best",
                label: "720p",
                ext: "mp4",
                height: 720,
                width: 1280,
                fps: 30,
                vcodec: "h264",
                acodec: "aac",
                tbr_kbps: 1500,
                abr_kbps: 128,
                filesize_bytes: 5_000_000,
                has_video: true,
                has_audio: true,
                protocol: "m3u8",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            audio_options: [],
            default_video_id: "best",
            default_audio_id: null,
            item_count: 1,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url === "/api/jobs" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        jobBodies.push(body);
        return new Response(
          JSON.stringify(makeJob({ id: "job-safe", source_url: String(body.source_url) })),
          { status: 201, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(await screen.findByText("Safe Headers Video")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Tải xuống/ }));
    await waitFor(() => {
      expect(jobBodies).toHaveLength(1);
    });
    expect(jobBodies[0]).toEqual({
      source_url: hlsUrl,
      title: "Safe Headers Video",
      download_mode: "merged",
      video_format_id: "best",
    });
    expect(jobBodies[0]).not.toHaveProperty("referer");
    expect(jobBodies[0]).not.toHaveProperty("origin");
  });

  it("pre-fills input and prompts for token when missing, then auto-inspects after saving token", async () => {
    const user = userEvent.setup();
    window.localStorage.removeItem("smf_api_token");
    const targetUrl = "https://www.youtube.com/watch?v=need-token";
    window.history.replaceState({}, "", `/?url=${encodeURIComponent(targetUrl)}`);

    const inspectBodies: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/verify") {
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        inspectBodies.push(body);
        return new Response(
          JSON.stringify({
            source_url: body.source_url,
            platform: "youtube",
            media_kind: "video",
            title: "Unlocked Video",
            duration_seconds: 45,
            thumbnail_url: null,
            video_options: [
              {
                id: "137",
                label: "1080p",
                ext: "mp4",
                height: 1080,
                width: 1920,
                fps: 30,
                vcodec: "avc1",
                acodec: null,
                tbr_kbps: 2000,
                abr_kbps: null,
                filesize_bytes: 10_000_000,
                has_video: true,
                has_audio: false,
                protocol: "https",
                note: null,
                language: null,
                is_direct_fallback: false,
              },
            ],
            audio_options: [],
            default_video_id: "137",
            default_audio_id: null,
            item_count: 1,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(screen.getByLabelText("Đường dẫn video hoặc bài viết")).toHaveValue(targetUrl);
    expect(
      await screen.findByText("Vui lòng nhập mã truy cập trước khi kiểm tra link."),
    ).toBeInTheDocument();
    expect(inspectBodies).toHaveLength(0);

    const tokenInput = screen.getByLabelText("Mã truy cập");
    await user.type(tokenInput, "new-secret-token");
    await user.click(screen.getByRole("button", { name: "Lưu" }));

    expect(await screen.findByText("Unlocked Video")).toBeInTheDocument();
    expect(inspectBodies).toEqual([{ source_url: targetUrl }]);
  });

  it("shows validation error for invalid ?url= and never calls /api/inspect", async () => {
    window.history.replaceState({}, "", `/?url=${encodeURIComponent("javascript:alert(1)")}`);

    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    render(<App />);

    expect(screen.getByLabelText("Đường dẫn video hoặc bài viết")).toHaveValue(
      "javascript:alert(1)",
    );
    expect(
      await screen.findByText("Vui lòng dán một đường dẫn hợp lệ (bắt đầu bằng http:// hoặc https://)."),
    ).toBeInTheDocument();
    expect(
      fetchMock.mock.calls.some(([url]) => String(url) === "/api/inspect"),
    ).toBe(false);
  });

  it("redirects /capture to /", async () => {
    window.history.replaceState({}, "", "/capture");
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    render(<App />);

    await waitFor(() => {
      expect(window.location.pathname).toBe("/");
    });
    expect(screen.getByRole("heading", { name: /Tải video & hình ảnh/ })).toBeInTheDocument();
  });
});
