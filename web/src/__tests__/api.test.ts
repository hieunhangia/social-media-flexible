import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, apiRequest, buildWsUrl, verifyAuth } from "../lib/api.ts";

describe("api client", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("parses 422 JSON errors including requires_cookie", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(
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
      ),
    );

    await expect(
      apiRequest("/api/inspect", {
        method: "POST",
        body: { source_url: "https://www.youtube.com/watch?v=abc" },
        token: "tok",
      }),
    ).rejects.toSatisfy((err: unknown) => {
      return (
        err instanceof ApiError &&
        err.status === 422 &&
        err.code === "external_tool" &&
        err.detailCode === "youtube_bot_check" &&
        err.userMessage === "YouTube yêu cầu xác minh không phải bot." &&
        err.requiresCookie === true
      );
    });
  });

  it("handles non-JSON error responses cleanly", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response("Bad Gateway", { status: 502, headers: { "Content-Type": "text/plain" } }),
    );

    await expect(apiRequest("/api/auth/verify", { token: "tok" })).rejects.toMatchObject({
      status: 502,
      code: "http_error",
      requiresCookie: false,
      userMessage: null,
    });
  });

  it("verifies auth token via /api/auth/verify", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

    await expect(verifyAuth("my-tok")).resolves.toEqual({ ok: true });
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/auth/verify",
      expect.objectContaining({
        method: "GET",
        headers: { Authorization: "Bearer my-tok" },
      }),
    );
  });

  it("builds encoded WebSocket URL", () => {
    expect(buildWsUrl("abc+123")).toMatch(/^wss?:\/\/.+\/api\/ws\?token=abc%2B123$/);
  });
});
