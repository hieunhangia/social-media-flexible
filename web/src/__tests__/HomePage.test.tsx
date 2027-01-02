import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App.tsx";
import type { ApiJob, AuthUser, WhitelistEntry } from "../types/api.ts";

class MockWebSocket {
  static OPEN = 1;
  static instances: MockWebSocket[] = [];
  readyState = MockWebSocket.OPEN;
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

  emit(payload: unknown) {
    this.onmessage?.({ data: JSON.stringify(payload) });
  }

  close() {
    this.readyState = 3;
  }
}

function makeUser(overrides: Partial<AuthUser> = {}): AuthUser {
  return {
    id: "user-1",
    email: "user@example.com",
    name: "Test User",
    avatar_url: null,
    is_admin: false,
    ...overrides,
  };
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

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("App auth, admin, and account persistence", () => {
  beforeEach(() => {
    MockWebSocket.instances = [];
    window.localStorage.clear();
    window.history.replaceState({}, "", "/");
    vi.stubGlobal("WebSocket", MockWebSocket);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("redirects guest to /login and preserves ?url= in ?next=", async () => {
    const targetUrl = "https://www.youtube.com/watch?v=abc";
    window.history.replaceState({}, "", `/?url=${encodeURIComponent(targetUrl)}`);

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({ authenticated: false, user: null });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    const loginBtn = await screen.findByRole("link", { name: "Đăng nhập với Google" });
    expect(window.location.pathname).toBe("/login");
    expect(loginBtn).toHaveAttribute(
      "href",
      `/api/auth/google/login?next=${encodeURIComponent(`/?url=${encodeURIComponent(targetUrl)}`)}`,
    );
    expect(window.localStorage.length).toBe(0);
  });

  it("shows ONLY 'Không có quyền truy cập.' on /login?error=access_denied", async () => {
    window.history.replaceState({}, "", "/login?error=access_denied");

    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      jsonResponse({ authenticated: false, user: null }),
    );

    render(<App />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Không có quyền truy cập.");
    expect(document.body.textContent?.toLowerCase()).not.toContain("whitelist");
    expect(document.body.textContent?.toLowerCase()).not.toContain("white list");
    expect(screen.getByRole("link", { name: "Đăng nhập với Google" })).toBeInTheDocument();
  });

  it("hides admin menu for regular users and blocks /admin/white-list-email", async () => {
    window.history.replaceState({}, "", "/admin/white-list-email");
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({ authenticated: true, user: makeUser({ is_admin: false }) });
      }
      if (url === "/api/account/cookie") {
        return jsonResponse({ has_cookie: false, domains: [], updated_at_ms: null });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(await screen.findByRole("alert")).toHaveTextContent("Không có quyền truy cập.");
    expect(screen.queryByRole("button", { name: /Quản lý/ })).not.toBeInTheDocument();
  });

  it("shows admin menu for admin user and manages whitelist emails", async () => {
    const user = userEvent.setup();
    let entries: WhitelistEntry[] = [
      {
        id: "wl-1",
        email: "member@example.com",
        added_by_email: "admin@example.com",
        created_at_ms: Date.now(),
      },
    ];

    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({
          authenticated: true,
          user: makeUser({ email: "admin@example.com", is_admin: true }),
        });
      }
      if (url === "/api/account/cookie") {
        return jsonResponse({ has_cookie: false, domains: [], updated_at_ms: null });
      }
      if (url === "/api/jobs") {
        return jsonResponse([]);
      }
      if (url === "/api/admin/whitelist" && (!init?.method || init.method === "GET")) {
        return jsonResponse({ entries, admin_emails: ["admin@example.com"] });
      }
      if (url === "/api/admin/whitelist" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { email: string };
        const created: WhitelistEntry = {
          id: "wl-2",
          email: body.email,
          added_by_email: "admin@example.com",
          created_at_ms: Date.now(),
        };
        entries = [created, ...entries];
        return jsonResponse(created, 201);
      }
      if (url === "/api/admin/whitelist/wl-1" && init?.method === "DELETE") {
        entries = entries.filter((item) => item.id !== "wl-1");
        return jsonResponse({ deleted: true, id: "wl-1" });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    const manageBtn = await screen.findByRole("button", { name: /Quản lý/ });
    await user.click(manageBtn);
    await user.click(await screen.findByRole("menuitem", { name: "Whitelist Email" }));

    expect(window.location.pathname).toBe("/admin/white-list-email");
    expect(await screen.findByText("member@example.com")).toBeInTheDocument();
    expect(screen.getAllByText("admin@example.com").length).toBeGreaterThanOrEqual(2);

    const emailInput = screen.getByLabelText("Địa chỉ email");
    await user.type(emailInput, "friend@example.com");
    await user.click(screen.getByRole("button", { name: "Thêm email" }));
    expect(await screen.findByText("friend@example.com")).toBeInTheDocument();

    const deleteButtons = screen.getAllByRole("button", { name: "Xóa" });
    await user.click(deleteButtons[1]!);
    await waitFor(() => {
      expect(screen.queryByText("member@example.com")).not.toBeInTheDocument();
    });
  });

  it("loads history from server, updates via WebSocket, clears history, and never uses localStorage", async () => {
    const user = userEvent.setup();
    vi.spyOn(window, "confirm").mockReturnValue(true);

    const serverJobs: ApiJob[] = [
      makeJob({ id: "job-old", title: "Saved Server Job", status: "completed" }),
    ];

    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({ authenticated: true, user: makeUser() });
      }
      if (url === "/api/account/cookie") {
        return jsonResponse({
          has_cookie: true,
          domains: ["youtube.com"],
          updated_at_ms: Date.now(),
        });
      }
      if (url === "/api/jobs" && (!init?.method || init.method === "GET")) {
        return jsonResponse(serverJobs);
      }
      if (url === "/api/jobs/job-ws" && init?.method === "DELETE") {
        return jsonResponse({ deleted: true, id: "job-ws" });
      }
      if (url === "/api/jobs/history" && init?.method === "DELETE") {
        return jsonResponse({ deleted_count: 1 });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(await screen.findByText("Saved Server Job")).toBeInTheDocument();
    await waitFor(() => {
      expect(MockWebSocket.instances.length).toBeGreaterThan(0);
    });

    act(() => {
      MockWebSocket.instances[0]?.emit({
        type: "job_created",
        job: makeJob({ id: "job-ws", title: "Realtime Job", status: "downloading" }),
      });
    });
    expect(await screen.findByText("Realtime Job")).toBeInTheDocument();

    act(() => {
      MockWebSocket.instances[0]?.emit({
        type: "job_deleted",
        id: "job-ws",
      });
    });
    await waitFor(() => {
      expect(screen.queryByText("Realtime Job")).not.toBeInTheDocument();
    });

    await user.click(screen.getByRole("button", { name: "Xóa lịch sử" }));
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/jobs/history",
        expect.objectContaining({ method: "DELETE" }),
      );
      expect(
        screen.getByText("Chưa có nội dung nào. Dán đường dẫn ở trên để bắt đầu."),
      ).toBeInTheDocument();
    });
    expect(window.localStorage.length).toBe(0);
  });

  it("saves cookie via /api/account/cookie in CookieModal and SettingsPanel without localStorage", async () => {
    const user = userEvent.setup();
    let cookieState = {
      has_cookie: false,
      domains: [] as string[],
      updated_at_ms: null as number | null,
    };

    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({ authenticated: true, user: makeUser() });
      }
      if (url === "/api/account/cookie" && (!init?.method || init.method === "GET")) {
        return jsonResponse(cookieState);
      }
      if (url === "/api/account/cookie" && init?.method === "PUT") {
        cookieState = {
          has_cookie: true,
          domains: ["youtube.com", "facebook.com"],
          updated_at_ms: Date.now(),
        };
        return jsonResponse(cookieState);
      }
      if (url === "/api/account/cookie" && init?.method === "DELETE") {
        cookieState = { has_cookie: false, domains: [], updated_at_ms: null };
        return jsonResponse(cookieState);
      }
      if (url === "/api/jobs") {
        return jsonResponse([]);
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as { source_url: string; cookie_code?: string };
        if (!body.cookie_code) {
          return jsonResponse(
            {
              error: {
                code: "external_tool",
                detail_code: "youtube_bot_check",
                message: "Sign in to confirm you're not a bot",
                user_message: "YouTube yêu cầu xác minh không phải bot.",
                requires_cookie: true,
              },
            },
            422,
          );
        }
        return jsonResponse({
          source_url: body.source_url,
          platform: "youtube",
          media_kind: "video",
          title: "Protected Video",
          duration_seconds: 120,
          thumbnail_url: null,
          video_options: [],
          audio_options: [],
          default_video_id: null,
          default_audio_id: null,
          item_count: 1,
        });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    const urlInput = await screen.findByLabelText("Đường dẫn video hoặc bài viết");
    await user.type(urlInput, "https://www.youtube.com/watch?v=DEzVl6JQ2mc");
    await user.click(screen.getByRole("button", { name: "Kiểm tra link" }));

    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Chuỗi cookie từ extension"), "smfc1:account-cookie");
    await user.click(screen.getByRole("button", { name: "Tiếp tục" }));

    expect(await screen.findByText("Protected Video")).toBeInTheDocument();
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/account/cookie",
      expect.objectContaining({
        method: "PUT",
        body: JSON.stringify({ cookie_code: "smfc1:account-cookie" }),
      }),
    );

    await user.click(screen.getByRole("button", { name: "Cài đặt" }));
    expect(
      await screen.findByText("Đã lưu cookie cho tài khoản (youtube.com, facebook.com)."),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Xóa cookie" }));
    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/account/cookie",
        expect.objectContaining({ method: "DELETE" }),
      );
      expect(
        screen.queryByText("Đã lưu cookie cho tài khoản (youtube.com, facebook.com)."),
      ).not.toBeInTheDocument();
    });
    expect(window.localStorage.length).toBe(0);
  });

  it("auto-inspects ?url= with safe referer/origin after authentication", async () => {
    const user = userEvent.setup();
    const hlsUrl = "https://cdn.example.com/stream.m3u8";
    const referer = "https://site.example/watch";
    const origin = "https://site.example";
    window.history.replaceState(
      {},
      "",
      `/?url=${encodeURIComponent(hlsUrl)}&referer=${encodeURIComponent(referer)}&origin=${encodeURIComponent(origin)}`,
    );

    const inspectBodies: Array<Record<string, unknown>> = [];
    const jobBodies: Array<Record<string, unknown>> = [];
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/auth/me") {
        return jsonResponse({ authenticated: true, user: makeUser() });
      }
      if (url === "/api/account/cookie") {
        return jsonResponse({ has_cookie: false, domains: [], updated_at_ms: null });
      }
      if (url === "/api/jobs" && (!init?.method || init.method === "GET")) {
        return jsonResponse([]);
      }
      if (url === "/api/inspect" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        inspectBodies.push(body);
        return jsonResponse({
          source_url: body.source_url,
          platform: "unknown",
          media_kind: "video",
          title: "HLS Stream",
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
        });
      }
      if (url === "/api/jobs" && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        jobBodies.push(body);
        return jsonResponse(makeJob({ id: "job-hls", source_url: String(body.source_url) }), 201);
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    render(<App />);

    expect(await screen.findByText("HLS Stream")).toBeInTheDocument();
    expect(inspectBodies).toEqual([
      {
        source_url: hlsUrl,
        referer,
        origin,
      },
    ]);
    await user.click(screen.getByRole("button", { name: /Tải xuống/ }));
    await waitFor(() => {
      expect(jobBodies).toEqual([
        {
          source_url: hlsUrl,
          title: "HLS Stream",
          referer,
          origin,
          download_mode: "merged",
          video_format_id: "best",
        },
      ]);
    });
  });

  it("redirects /capture to / and then to /login for guests", async () => {
    window.history.replaceState({}, "", "/capture");
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      jsonResponse({ authenticated: false, user: null }),
    );

    render(<App />);

    await waitFor(() => {
      expect(window.location.pathname).toBe("/login");
    });
    expect(screen.getByRole("link", { name: "Đăng nhập với Google" })).toBeInTheDocument();
  });
});
