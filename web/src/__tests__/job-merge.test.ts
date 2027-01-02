import { describe, expect, it } from "vitest";
import {
  markJobFilesExpired,
  sanitizeReturnPath,
  shouldMergeIncomingJob,
} from "../lib/job-merge.ts";
import type { ApiJob } from "../types/api.ts";

function makeJob(overrides: Partial<ApiJob> = {}): ApiJob {
  return {
    id: "job-1",
    source_url: "https://www.youtube.com/watch?v=abc",
    platform: "youtube",
    lane: "server",
    media_kind: "video",
    title: "Test Video",
    status: "completed",
    progress_percent: 100,
    downloaded_bytes: 1024,
    total_bytes: 1024,
    speed_bps: 0,
    output_files: [],
    expires_at_ms: null,
    error_message: null,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    error_code: null,
    user_error_message: null,
    requires_cookie: false,
    ...overrides,
  };
}

describe("job-merge", () => {
  it("guards against stale out-of-order updates and allows newer retries", () => {
    const completed = makeJob({ id: "j1", status: "completed", updated_at_ms: 500 });
    const olderActive = makeJob({ id: "j1", status: "downloading", updated_at_ms: 400 });
    const sameTsActive = makeJob({ id: "j1", status: "queued", updated_at_ms: 500 });
    const newerRetry = makeJob({ id: "j1", status: "queued", updated_at_ms: 600 });

    expect(shouldMergeIncomingJob(undefined, olderActive)).toBe(true);
    expect(shouldMergeIncomingJob(completed, olderActive)).toBe(false);
    expect(shouldMergeIncomingJob(completed, sameTsActive)).toBe(false);
    expect(shouldMergeIncomingJob(completed, newerRetry)).toBe(true);
  });

  it("clears output files when marked expired", () => {
    const job = makeJob({
      output_files: [
        {
          storage_key: "k/000.mp4",
          filename: "clip.mp4",
          content_type: "video/mp4",
          size_bytes: 123,
          crc32: null,
        },
      ],
      expires_at_ms: 10_000,
    });
    const expired = markJobFilesExpired(job, 12_345);
    expect(expired.output_files).toEqual([]);
    expect(expired.expires_at_ms).toBe(10_000);
    expect(expired.updated_at_ms).toBe(12_345);
  });

  it("sanitizes return paths safely", () => {
    expect(sanitizeReturnPath(undefined)).toBe("/");
    expect(sanitizeReturnPath("/?url=https%3A%2F%2Fyoutube.com%2Fwatch%3Fv%3D1")).toBe(
      "/?url=https%3A%2F%2Fyoutube.com%2Fwatch%3Fv%3D1",
    );
    expect(sanitizeReturnPath("/admin/white-list-email")).toBe("/admin/white-list-email");
    expect(sanitizeReturnPath("https://evil.com")).toBe("/");
    expect(sanitizeReturnPath("//evil.com")).toBe("/");
    expect(sanitizeReturnPath("/\\evil.com")).toBe("/");
    expect(sanitizeReturnPath("/login?error=access_denied")).toBe("/");
    expect(sanitizeReturnPath("/api/auth/me")).toBe("/");
  });
});
