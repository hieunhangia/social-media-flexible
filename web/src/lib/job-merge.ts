import type { ApiJob } from "../types/api.ts";
import { ACTIVE_STATUSES } from "./format.ts";

export function shouldMergeIncomingJob(existing: ApiJob | undefined, incoming: ApiJob): boolean {
  if (!existing) return true;
  if (incoming.updated_at_ms < existing.updated_at_ms) {
    return false;
  }
  if (!ACTIVE_STATUSES.has(existing.status) && ACTIVE_STATUSES.has(incoming.status)) {
    return incoming.updated_at_ms > existing.updated_at_ms;
  }
  return true;
}

export function markJobFilesExpired(job: ApiJob, nowMs = Date.now()): ApiJob {
  return {
    ...job,
    output_files: [],
    updated_at_ms: nowMs,
  };
}

export function sanitizeReturnPath(raw: string | null | undefined): string {
  const value = (raw ?? "").trim();
  if (
    !value ||
    !value.startsWith("/") ||
    value.startsWith("//") ||
    value.includes("\\") ||
    /[\u0000-\u001f\u007f]/.test(value)
  ) {
    return "/";
  }
  if (value.startsWith("/login") || value.startsWith("/api/")) {
    return "/";
  }
  return value;
}
