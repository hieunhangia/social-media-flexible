import type { ApiJob, JobLane, JobStatus, MediaKind, Platform, StoredFile } from "../types/api.ts";
import { ACTIVE_STATUSES } from "./format.ts";

export const HISTORY_STORAGE_KEY = "smf_download_history_v1";
export const MAX_HISTORY_ITEMS = 200;

const VALID_PLATFORMS = new Set<Platform>([
  "facebook",
  "instagram",
  "tiktok",
  "youtube",
  "unknown",
]);
const VALID_LANES = new Set<JobLane>(["direct", "server"]);
const VALID_MEDIA_KINDS = new Set<MediaKind>(["image", "video", "album", "audio", "unknown"]);
const VALID_STATUSES = new Set<JobStatus>([
  "queued",
  "extracting",
  "downloading",
  "remuxing",
  "completed",
  "failed",
  "canceled",
]);

interface StoredHistoryEnvelope {
  version: 1;
  jobs: ApiJob[];
}

function toFiniteNumber(value: unknown, fallback = 0): number {
  const num = Number(value);
  return Number.isFinite(num) ? num : fallback;
}

function toNonNegNumber(value: unknown, fallback = 0): number {
  const num = toFiniteNumber(value, fallback);
  return num >= 0 ? num : fallback;
}

function toNullableNumber(value: unknown): number | null {
  if (value === null || value === undefined || value === "") return null;
  const num = Number(value);
  return Number.isFinite(num) ? num : null;
}

function toNullableString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function normalizeStoredFile(raw: unknown): StoredFile | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const filename = typeof obj.filename === "string" ? obj.filename : "";
  const storageKey = typeof obj.storage_key === "string" ? obj.storage_key : "";
  if (!filename && !storageKey) return null;
  return {
    storage_key: storageKey,
    filename: filename || storageKey,
    content_type:
      typeof obj.content_type === "string" && obj.content_type.trim()
        ? obj.content_type
        : "application/octet-stream",
    size_bytes: toNonNegNumber(obj.size_bytes, 0),
    crc32: toNullableNumber(obj.crc32),
  };
}

function normalizeJob(raw: unknown): ApiJob | null {
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const id = typeof obj.id === "string" ? obj.id.trim() : "";
  const sourceUrl = typeof obj.source_url === "string" ? obj.source_url : "";
  if (!id || !sourceUrl) return null;

  const platform =
    typeof obj.platform === "string" && VALID_PLATFORMS.has(obj.platform as Platform)
      ? (obj.platform as Platform)
      : "unknown";
  const lane =
    typeof obj.lane === "string" && VALID_LANES.has(obj.lane as JobLane)
      ? (obj.lane as JobLane)
      : "server";
  const mediaKind =
    typeof obj.media_kind === "string" && VALID_MEDIA_KINDS.has(obj.media_kind as MediaKind)
      ? (obj.media_kind as MediaKind)
      : "unknown";
  const status =
    typeof obj.status === "string" && VALID_STATUSES.has(obj.status as JobStatus)
      ? (obj.status as JobStatus)
      : "failed";

  const rawFiles = Array.isArray(obj.output_files) ? obj.output_files : [];
  const outputFiles: StoredFile[] = [];
  for (const item of rawFiles) {
    const normalized = normalizeStoredFile(item);
    if (normalized) outputFiles.push(normalized);
  }

  const rawPct = toFiniteNumber(obj.progress_percent, 0);
  const progressPercent = Math.min(100, Math.max(0, rawPct));
  const createdAtMs = toNonNegNumber(obj.created_at_ms, 0);
  const updatedAtMs = toNonNegNumber(obj.updated_at_ms, createdAtMs);

  return {
    id,
    source_url: sourceUrl,
    platform,
    lane,
    media_kind: mediaKind,
    title: toNullableString(obj.title),
    status,
    progress_percent: progressPercent,
    downloaded_bytes: toNonNegNumber(obj.downloaded_bytes, 0),
    total_bytes: toNullableNumber(obj.total_bytes),
    speed_bps: toNonNegNumber(obj.speed_bps, 0),
    output_files: outputFiles,
    expires_at_ms: toNullableNumber(obj.expires_at_ms),
    error_message: toNullableString(obj.error_message),
    created_at_ms: createdAtMs,
    updated_at_ms: updatedAtMs,
    error_code: toNullableString(obj.error_code),
    user_error_message: toNullableString(obj.user_error_message),
    requires_cookie: Boolean(obj.requires_cookie),
  };
}

function dedupeAndSortJobs(jobs: Iterable<ApiJob>, maxItems = MAX_HISTORY_ITEMS): ApiJob[] {
  const byId = new Map<string, ApiJob>();
  for (const job of jobs) {
    const normalized = normalizeJob(job);
    if (!normalized) continue;
    const prev = byId.get(normalized.id);
    if (!prev || normalized.updated_at_ms >= prev.updated_at_ms) {
      byId.set(normalized.id, normalized);
    }
  }
  return Array.from(byId.values())
    .sort((a, b) => {
      const diff = (Number(b.created_at_ms) || 0) - (Number(a.created_at_ms) || 0);
      if (diff !== 0) return diff;
      return b.id.localeCompare(a.id);
    })
    .slice(0, maxItems);
}

export function loadJobHistory(): ApiJob[] {
  try {
    const raw = window.localStorage.getItem(HISTORY_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (
      !parsed ||
      typeof parsed !== "object" ||
      Array.isArray(parsed) ||
      (parsed as { version?: unknown }).version !== 1 ||
      !Array.isArray((parsed as { jobs?: unknown }).jobs)
    ) {
      return [];
    }
    const candidateList = (parsed as { jobs: unknown[] }).jobs;

    const normalized: ApiJob[] = [];
    for (const item of candidateList) {
      const job = normalizeJob(item);
      if (job) normalized.push(job);
    }
    return dedupeAndSortJobs(normalized, MAX_HISTORY_ITEMS);
  } catch {
    return [];
  }
}

export function saveJobHistory(jobs: Iterable<ApiJob>): void {
  const sorted = dedupeAndSortJobs(jobs, MAX_HISTORY_ITEMS);
  const attempts = [MAX_HISTORY_ITEMS, 100, 50, 20];
  for (const limit of attempts) {
    try {
      const envelope: StoredHistoryEnvelope = {
        version: 1,
        jobs: sorted.slice(0, limit),
      };
      window.localStorage.setItem(HISTORY_STORAGE_KEY, JSON.stringify(envelope));
      return;
    } catch {
      // Retry with fewer entries if storage quota is exceeded.
    }
  }
}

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

export function upsertHistoryJob(job: ApiJob): ApiJob[] {
  const normalized = normalizeJob(job);
  if (!normalized) return loadJobHistory();
  const current = loadJobHistory();
  const map = new Map<string, ApiJob>(current.map((entry) => [entry.id, entry]));
  const existing = map.get(normalized.id);
  if (shouldMergeIncomingJob(existing, normalized)) {
    map.set(normalized.id, normalized);
    const next = dedupeAndSortJobs(map.values(), MAX_HISTORY_ITEMS);
    saveJobHistory(next);
    return next;
  }
  return current;
}

export function removeHistoryJob(id: string): ApiJob[] {
  const current = loadJobHistory();
  const next = current.filter((job) => job.id !== id);
  if (next.length !== current.length) {
    saveJobHistory(next);
  }
  return next;
}

export function clearTerminalHistoryJobs(): ApiJob[] {
  const current = loadJobHistory();
  const remaining = current.filter((job) => ACTIVE_STATUSES.has(job.status));
  saveJobHistory(remaining);
  return remaining;
}

export function needsServerSync(job: ApiJob, nowMs = Date.now()): boolean {
  if (ACTIVE_STATUSES.has(job.status)) {
    return true;
  }
  if (
    job.status === "completed" &&
    (job.output_files?.length ?? 0) > 0 &&
    (!job.expires_at_ms || job.expires_at_ms > nowMs)
  ) {
    return true;
  }
  return false;
}

export function reconcileMissingJob(job: ApiJob, nowMs = Date.now()): ApiJob {
  if (ACTIVE_STATUSES.has(job.status)) {
    return {
      ...job,
      status: "failed",
      speed_bps: 0,
      error_code: "server_interrupted",
      error_message: "Interrupted by server restart",
      user_error_message: "Tác vụ bị gián đoạn do máy chủ khởi động lại hoặc không còn tồn tại.",
      requires_cookie: false,
      updated_at_ms: nowMs,
    };
  }
  if (job.status === "completed" && (job.output_files?.length ?? 0) > 0) {
    return {
      ...job,
      output_files: [],
      updated_at_ms: nowMs,
    };
  }
  return job;
}

export function markJobFilesExpired(job: ApiJob, nowMs = Date.now()): ApiJob {
  return {
    ...job,
    output_files: [],
    updated_at_ms: nowMs,
  };
}
