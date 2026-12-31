import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App.tsx";
import { COOKIE_STORAGE_KEY } from "../lib/cookie-storage.ts";
import { loadJobHistory } from "../lib/history-storage.ts";

function encodeBase64Url(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const b of bytes) {
    binary += String.fromCharCode(b);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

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
  close() {
    this.readyState = 3;
  }
}

describe("CapturePage", () => {
  beforeEach(() => {
    MockWebSocket.instances = [];
    window.localStorage.clear();
    window.localStorage.setItem("smf_api_token", "test-secret-token");
    vi.stubGlobal("WebSocket", MockWebSocket);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("shows error state when capture hash is missing", async () => {
    window.history.replaceState({}, "", "/capture");
    render(<App />);
    expect(
      await screen.findByText("Không tìm thấy nội dung cần tải. Vui lòng mở lại từ trình duyệt của bạn."),
    ).toBeInTheDocument();
  });

  it("decodes payload, allows selecting items, and submits direct_items", async () => {
    const user = userEvent.setup();
    const payload = {
      source_url: "https://www.instagram.com/p/abc/",
      title: "Album Test",
      items: [
        {
          url: "https://cdn.example.com/1.jpg",
          media_kind: "image",
          filename_hint: "one.jpg",
          size_bytes: 1000,
        },
        {
          url: "https://cdn.example.com/2.jpg",
          media_kind: "image",
          filename_hint: "two.jpg",
          size_bytes: 2000,
        },
      ],
    };
    window.history.replaceState(
      {},
      "",
      `/capture#payload=${encodeBase64Url(JSON.stringify(payload))}`,
    );

    let capturedBody: unknown = null;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/jobs" && init?.method === "POST") {
        capturedBody = JSON.parse(String(init.body));
        return new Response(
          JSON.stringify({
            id: "cap-job-1",
            source_url: payload.source_url,
            platform: "instagram",
            lane: "direct",
            media_kind: "image",
            title: "Album Test",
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

    expect(await screen.findByText("one.jpg")).toBeInTheDocument();
    expect(screen.getByText("two.jpg")).toBeInTheDocument();
    expect(screen.getByText("Đã chọn 2/2 mục")).toBeInTheDocument();

    const checkboxes = screen.getAllByRole("checkbox");
    // checkboxes[0] = item 1, checkboxes[1] = item 2, checkboxes[2] = auto-save
    await user.click(checkboxes[1]);
    expect(screen.getByText("Đã chọn 1/2 mục")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Tải ngay" }));

    await waitFor(() => {
      expect(capturedBody).toEqual({
        source_url: "https://www.instagram.com/p/abc/",
        title: "Album Test",
        direct_items: [
          {
            url: "https://cdn.example.com/1.jpg",
            audio_url: null,
            filename_hint: "one.jpg",
            media_kind: "image",
            delivery: "direct_http",
            headers: {
              Referer: "https://www.instagram.com/p/abc/",
            },
          },
        ],
      });
    });

    expect(await screen.findByText("Trạng thái tải")).toBeInTheDocument();
    expect(loadJobHistory().some((j) => j.id === "cap-job-1")).toBe(true);
    await waitFor(() => {
      expect(MockWebSocket.instances[0]?.sent).toContain(
        JSON.stringify({ type: "subscribe", ids: ["cap-job-1"] }),
      );
    });
  });

  it("automatically attaches saved cookie from localStorage when submitting capture job", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem(COOKIE_STORAGE_KEY, "smfc1:saved-capture-cookie");
    const payload = {
      source_url: "https://www.youtube.com/watch?v=cap123",
      title: "Capture YT",
      items: [],
    };
    window.history.replaceState(
      {},
      "",
      `/capture#payload=${encodeBase64Url(JSON.stringify(payload))}`,
    );

    let capturedBody: unknown = null;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === "/api/jobs" && init?.method === "POST") {
        capturedBody = JSON.parse(String(init.body));
        return new Response(
          JSON.stringify({
            id: "cap-job-2",
            source_url: payload.source_url,
            platform: "youtube",
            lane: "server",
            media_kind: "video",
            title: "Capture YT",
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
    await user.click(await screen.findByRole("button", { name: "Tải ngay" }));

    await waitFor(() => {
      expect(capturedBody).toEqual({
        source_url: "https://www.youtube.com/watch?v=cap123",
        title: "Capture YT",
        cookie_code: "smfc1:saved-capture-cookie",
      });
    });
  });
});
