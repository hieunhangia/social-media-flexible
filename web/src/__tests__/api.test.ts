import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiError,
  addAdminWhitelistEmail,
  apiRequest,
  buildWsUrl,
  clearJobHistory,
  deleteAccountCookie,
  deleteAdminWhitelistEmail,
  fetchAccountCookie,
  fetchAdminWhitelist,
  fetchAuthMe,
  listJobs,
  logout,
  saveAccountCookie,
} from "../lib/api.ts";

describe("api client", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("uses same-origin credentials with no Authorization header and parses 422 errors", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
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

    const callInit = fetchMock.mock.calls[0]?.[1];
    expect(callInit?.credentials).toBe("same-origin");
    expect(callInit?.headers).toEqual({ "Content-Type": "application/json" });
  });

  it("handles non-JSON error responses cleanly", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response("Bad Gateway", { status: 502, headers: { "Content-Type": "text/plain" } }),
    );

    await expect(apiRequest("/api/auth/me")).rejects.toMatchObject({
      status: 502,
      code: "http_error",
      requiresCookie: false,
      userMessage: null,
    });
  });

  it("calls auth, account cookie, jobs, and admin endpoints cleanly", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async () => {
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    });

    await fetchAuthMe();
    await logout();
    await fetchAccountCookie();
    await saveAccountCookie("  smfc1:abc  ");
    await deleteAccountCookie();
    await listJobs();
    await clearJobHistory();
    await fetchAdminWhitelist();
    await addAdminWhitelistEmail(" User@Example.com ");
    await deleteAdminWhitelistEmail("id-1");

    expect(fetchMock.mock.calls.map(([url, init]) => [url, init?.method])).toEqual([
      ["/api/auth/me", "GET"],
      ["/api/auth/logout", "POST"],
      ["/api/account/cookie", "GET"],
      ["/api/account/cookie", "PUT"],
      ["/api/account/cookie", "DELETE"],
      ["/api/jobs", "GET"],
      ["/api/jobs/history", "DELETE"],
      ["/api/admin/whitelist", "GET"],
      ["/api/admin/whitelist", "POST"],
      ["/api/admin/whitelist/id-1", "DELETE"],
    ]);

    expect(fetchMock.mock.calls[3]?.[1]?.body).toBe(JSON.stringify({ cookie_code: "smfc1:abc" }));
    expect(fetchMock.mock.calls[8]?.[1]?.body).toBe(JSON.stringify({ email: "User@Example.com" }));
  });

  it("builds WebSocket URL without token query param", () => {
    expect(buildWsUrl()).toMatch(/^wss?:\/\/.+\/api\/ws$/);
    expect(buildWsUrl()).not.toContain("token=");
  });
});
