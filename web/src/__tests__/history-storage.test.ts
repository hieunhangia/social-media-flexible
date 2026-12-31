import { beforeEach, describe, expect, it } from "vitest";
import {
  HISTORY_STORAGE_KEY,
  MAX_HISTORY_ITEMS,
  clearTerminalHistoryJobs,
  loadJobHistory,
  markJobFilesExpired,
  needsServerSync,
  reconcileMissingJob,
  removeHistoryJob,
  saveJobHistory,
  shouldMergeIncomingJob,
  upsertHistoryJob,
} from "../lib/history-storage.ts";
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

describe("history-storage", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("handles corrupt, malformed, and duplicate entries gracefully", () => {
    window.localStorage.setItem(HISTORY_STORAGE_KEY, "{not-json");
    expect(loadJobHistory()).toEqual([]);

    window.localStorage.setItem(
      HISTORY_STORAGE_KEY,
      JSON.stringify({
        version: 1,
        jobs: [
          null,
          { id: "", source_url: "https://example.com" },
          makeJob({ id: "old", created_at_ms: 100, updated_at_ms: 100, title: "Old" }),
          makeJob({ id: "dup", created_at_ms: 200, updated_at_ms: 200, title: "Stale" }),
          makeJob({ id: "dup", created_at_ms: 200, updated_at_ms: 500, title: "Fresh" }),
          makeJob({
            id: "bad-enums",
            created_at_ms: 300,
            updated_at_ms: 300,
            platform: "mars" as ApiJob["platform"],
            status: "weird" as ApiJob["status"],
            progress_percent: 150,
          }),
        ],
      }),
    );

    const loaded = loadJobHistory();
    expect(loaded.map((j) => j.id)).toEqual(["bad-enums", "dup", "old"]);
    expect(loaded[0]?.platform).toBe("unknown");
    expect(loaded[0]?.status).toBe("failed");
    expect(loaded[0]?.progress_percent).toBe(100);
    expect(loaded[1]?.title).toBe("Fresh");
  });

  it("caps stored history at MAX_HISTORY_ITEMS newest-first", () => {
    const jobs = Array.from({ length: MAX_HISTORY_ITEMS + 25 }, (_, i) =>
      makeJob({ id: `job-${i}`, created_at_ms: i + 1, updated_at_ms: i + 1 }),
    );
    saveJobHistory(jobs);
    const loaded = loadJobHistory();
    expect(loaded).toHaveLength(MAX_HISTORY_ITEMS);
    expect(loaded[0]?.id).toBe(`job-${MAX_HISTORY_ITEMS + 24}`);
    expect(loaded[MAX_HISTORY_ITEMS - 1]?.id).toBe("job-25");
  });

  it("guards against stale out-of-order updates and allows newer retries", () => {
    const completed = makeJob({ id: "j1", status: "completed", updated_at_ms: 500 });
    const olderActive = makeJob({ id: "j1", status: "downloading", updated_at_ms: 400 });
    const sameTsActive = makeJob({ id: "j1", status: "queued", updated_at_ms: 500 });
    const newerRetry = makeJob({ id: "j1", status: "queued", updated_at_ms: 600 });

    expect(shouldMergeIncomingJob(undefined, olderActive)).toBe(true);
    expect(shouldMergeIncomingJob(completed, olderActive)).toBe(false);
    expect(shouldMergeIncomingJob(completed, sameTsActive)).toBe(false);
    expect(shouldMergeIncomingJob(completed, newerRetry)).toBe(true);

    upsertHistoryJob(completed);
    upsertHistoryJob(olderActive);
    expect(loadJobHistory()[0]?.status).toBe("completed");

    upsertHistoryJob(newerRetry);
    expect(loadJobHistory()[0]?.status).toBe("queued");
  });

  it("removes individual jobs and clears only terminal jobs", () => {
    upsertHistoryJob(makeJob({ id: "active", status: "downloading", created_at_ms: 3 }));
    upsertHistoryJob(makeJob({ id: "done", status: "completed", created_at_ms: 2 }));
    upsertHistoryJob(makeJob({ id: "fail", status: "failed", created_at_ms: 1 }));

    const afterClear = clearTerminalHistoryJobs();
    expect(afterClear.map((j) => j.id)).toEqual(["active"]);
    expect(loadJobHistory().map((j) => j.id)).toEqual(["active"]);

    const afterRemove = removeHistoryJob("active");
    expect(afterRemove).toEqual([]);
    expect(loadJobHistory()).toEqual([]);
  });

  it("evaluates needsServerSync, reconcileMissingJob, and markJobFilesExpired", () => {
    const now = 10_000;
    const file = {
      storage_key: "k/000.mp4",
      filename: "clip.mp4",
      content_type: "video/mp4",
      size_bytes: 123,
      crc32: null,
    };

    const active = makeJob({ status: "downloading" });
    expect(needsServerSync(active, now)).toBe(true);
    const reconciledActive = reconcileMissingJob(active, now);
    expect(reconciledActive.status).toBe("failed");
    expect(reconciledActive.error_code).toBe("server_interrupted");
    expect(reconciledActive.speed_bps).toBe(0);

    const liveCompleted = makeJob({
      status: "completed",
      output_files: [file],
      expires_at_ms: now + 60_000,
    });
    expect(needsServerSync(liveCompleted, now)).toBe(true);
    const reconciledCompleted = reconcileMissingJob(liveCompleted, now);
    expect(reconciledCompleted.output_files).toEqual([]);
    expect(reconciledCompleted.status).toBe("completed");

    const expiredCompleted = makeJob({
      status: "completed",
      output_files: [file],
      expires_at_ms: now - 1,
    });
    expect(needsServerSync(expiredCompleted, now)).toBe(false);

    const markedExpired = markJobFilesExpired(liveCompleted, now + 5);
    expect(markedExpired.output_files).toEqual([]);
    expect(markedExpired.expires_at_ms).toBe(liveCompleted.expires_at_ms);
    expect(markedExpired.updated_at_ms).toBe(now + 5);
  });
});
