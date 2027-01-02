import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, buildWsUrl, listJobs } from "../lib/api.ts";
import { ACTIVE_STATUSES, formatClientError } from "../lib/format.ts";
import { markJobFilesExpired, shouldMergeIncomingJob } from "../lib/job-merge.ts";
import type { ApiJob, WsEvent } from "../types/api.ts";

export type ConnectionState = "connecting" | "ready" | "error";

const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 10000;

function jobsListToMap(jobs: ApiJob[]): Map<string, ApiJob> {
  const map = new Map<string, ApiJob>();
  for (const job of jobs) {
    if (job?.id) map.set(job.id, job);
  }
  return map;
}

export interface UseJobsRealtimeOptions {
  enabled: boolean;
  userId: string | null;
  onAuthError: (status: 401 | 403) => void;
  onErrorToast: (message: string) => void;
  onActiveJobNeedsCookie?: (job: ApiJob) => void;
}

export interface UseJobsRealtimeResult {
  jobsById: Map<string, ApiJob>;
  loadingJobs: boolean;
  connectionState: ConnectionState;
  upsertJob: (job: ApiJob) => void;
  removeJob: (id: string) => void;
  markJobExpired: (id: string) => void;
  clearTerminalJobsLocal: () => void;
  syncJobs: () => Promise<boolean>;
  reconnectNow: () => void;
}

export function useJobsRealtime({
  enabled,
  userId,
  onAuthError,
  onErrorToast,
  onActiveJobNeedsCookie,
}: UseJobsRealtimeOptions): UseJobsRealtimeResult {
  const [jobsById, setJobsById] = useState<Map<string, ApiJob>>(() => new Map());
  const [loadingJobs, setLoadingJobs] = useState(false);
  const [connectionState, setConnectionState] = useState<ConnectionState>("connecting");

  const wsRef = useRef<WebSocket | null>(null);
  const reconnectAttemptRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
  const jobsRef = useRef<Map<string, ApiJob>>(jobsById);
  const enabledRef = useRef(enabled);
  const userIdRef = useRef(userId);
  const onAuthErrorRef = useRef(onAuthError);
  const onErrorToastRef = useRef(onErrorToast);
  const onNeedsCookieRef = useRef(onActiveJobNeedsCookie);
  const unmountedRef = useRef(false);

  enabledRef.current = enabled;
  userIdRef.current = userId;
  onAuthErrorRef.current = onAuthError;
  onErrorToastRef.current = onErrorToast;
  onNeedsCookieRef.current = onActiveJobNeedsCookie;

  const clearReconnectTimer = useCallback(() => {
    if (reconnectTimerRef.current !== null) {
      window.clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }
  }, []);

  const closeSocket = useCallback(() => {
    clearReconnectTimer();
    const socket = wsRef.current;
    if (socket) {
      wsRef.current = null;
      socket.onopen = null;
      socket.onmessage = null;
      socket.onerror = null;
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        // Ignore close errors.
      }
    }
  }, [clearReconnectTimer]);

  const upsertJob = useCallback((job: ApiJob) => {
    if (!job?.id) return;
    const existing = jobsRef.current.get(job.id);
    if (!shouldMergeIncomingJob(existing, job)) {
      return;
    }
    const next = new Map(jobsRef.current);
    next.set(job.id, job);
    jobsRef.current = next;
    setJobsById(next);
  }, []);

  const removeJob = useCallback((id: string) => {
    const next = new Map(jobsRef.current);
    if (next.delete(id)) {
      jobsRef.current = next;
      setJobsById(next);
    }
  }, []);

  const markJobExpired = useCallback((id: string) => {
    const existing = jobsRef.current.get(id);
    if (!existing) return;
    const updated = markJobFilesExpired(existing);
    const next = new Map(jobsRef.current);
    next.set(id, updated);
    jobsRef.current = next;
    setJobsById(next);
  }, []);

  const clearTerminalJobsLocal = useCallback(() => {
    const next = new Map<string, ApiJob>();
    for (const [id, job] of jobsRef.current.entries()) {
      if (ACTIVE_STATUSES.has(job.status)) {
        next.set(id, job);
      }
    }
    jobsRef.current = next;
    setJobsById(next);
  }, []);

  const connectSocket = useCallback(() => {
    if (unmountedRef.current || !enabledRef.current || !userIdRef.current) {
      return;
    }

    closeSocket();
    setConnectionState("connecting");

    let socket: WebSocket;
    try {
      socket = new WebSocket(buildWsUrl());
    } catch {
      setConnectionState("error");
      const delay = Math.min(RECONNECT_BASE_MS * 2 ** reconnectAttemptRef.current, RECONNECT_MAX_MS);
      reconnectAttemptRef.current += 1;
      reconnectTimerRef.current = window.setTimeout(() => {
        reconnectTimerRef.current = null;
        connectSocket();
      }, delay);
      return;
    }

    wsRef.current = socket;

    socket.onopen = () => {
      if (wsRef.current !== socket) return;
      reconnectAttemptRef.current = 0;
      setConnectionState("ready");
    };

    socket.onmessage = (event) => {
      if (wsRef.current !== socket) return;
      let msg: WsEvent;
      try {
        msg = JSON.parse(String(event.data)) as WsEvent;
      } catch {
        return;
      }
      if (!msg || typeof msg !== "object") return;

      if (msg.type === "snapshot" && Array.isArray(msg.jobs)) {
        const next = jobsListToMap(msg.jobs);
        jobsRef.current = next;
        setJobsById(next);
      } else if (msg.type === "job_created" && msg.job?.id) {
        upsertJob(msg.job);
      } else if (msg.type === "job_updated" && msg.job?.id) {
        const prevJob = jobsRef.current.get(msg.job.id);
        upsertJob(msg.job);
        if (
          prevJob &&
          msg.job.status === "failed" &&
          msg.job.requires_cookie &&
          ACTIVE_STATUSES.has(prevJob.status)
        ) {
          onNeedsCookieRef.current?.(msg.job);
        }
      } else if (msg.type === "job_deleted" && msg.id) {
        removeJob(msg.id);
      }
    };

    socket.onerror = () => {
      if (wsRef.current !== socket) return;
      setConnectionState("error");
    };

    socket.onclose = () => {
      if (wsRef.current !== socket) return;
      wsRef.current = null;
      if (unmountedRef.current || !enabledRef.current || !userIdRef.current) {
        return;
      }
      setConnectionState("error");
      const delay = Math.min(RECONNECT_BASE_MS * 2 ** reconnectAttemptRef.current, RECONNECT_MAX_MS);
      reconnectAttemptRef.current += 1;
      reconnectTimerRef.current = window.setTimeout(() => {
        reconnectTimerRef.current = null;
        connectSocket();
      }, delay);
    };
  }, [closeSocket, removeJob, upsertJob]);

  const syncJobs = useCallback(async (): Promise<boolean> => {
    if (!enabledRef.current || !userIdRef.current) {
      closeSocket();
      return false;
    }

    setLoadingJobs(true);
    try {
      const jobs = await listJobs();
      if (unmountedRef.current || !enabledRef.current) return false;
      const next = jobsListToMap(Array.isArray(jobs) ? jobs : []);
      jobsRef.current = next;
      setJobsById(next);
      return true;
    } catch (err) {
      if (unmountedRef.current) return false;
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        closeSocket();
        onAuthErrorRef.current(err.status);
        return false;
      }
      if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) {
        setConnectionState("error");
      }
      onErrorToastRef.current(
        formatClientError(err, "Không thể tải lịch sử từ máy chủ. Vui lòng thử lại."),
      );
      return false;
    } finally {
      if (!unmountedRef.current) {
        setLoadingJobs(false);
      }
    }
  }, [closeSocket]);

  const reconnectNow = useCallback(() => {
    if (!enabledRef.current || !userIdRef.current) {
      closeSocket();
      return;
    }
    reconnectAttemptRef.current = 0;
    connectSocket();
  }, [closeSocket, connectSocket]);

  useEffect(() => {
    unmountedRef.current = false;
    if (!enabled || !userId) {
      closeSocket();
      const empty = new Map<string, ApiJob>();
      jobsRef.current = empty;
      setJobsById(empty);
      setLoadingJobs(false);
      setConnectionState("connecting");
      return () => {
        unmountedRef.current = true;
        closeSocket();
      };
    }

    let cancelled = false;
    void (async () => {
      const ok = await syncJobs();
      if (!cancelled && ok && enabledRef.current) {
        connectSocket();
      }
    })();

    return () => {
      cancelled = true;
      unmountedRef.current = true;
      closeSocket();
    };
  }, [closeSocket, connectSocket, enabled, syncJobs, userId]);

  return {
    jobsById,
    loadingJobs,
    connectionState,
    upsertJob,
    removeJob,
    markJobExpired,
    clearTerminalJobsLocal,
    syncJobs,
    reconnectNow,
  };
}
