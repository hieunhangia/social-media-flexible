import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, buildWsUrl, getJob } from "../lib/api.ts";
import { ACTIVE_STATUSES, formatClientError } from "../lib/format.ts";
import {
  markJobFilesExpired,
  reconcileMissingJob,
  upsertHistoryJob,
} from "../lib/history-storage.ts";
import type { ApiJob, WsClientMessage, WsEvent } from "../types/api.ts";

const FALLBACK_POLL_MS = 2000;
const PERSIST_THROTTLE_MS = 1000;

function sendWsMessage(socket: WebSocket | null, message: WsClientMessage): void {
  if (!socket || socket.readyState !== WebSocket.OPEN || typeof socket.send !== "function") {
    return;
  }
  try {
    socket.send(JSON.stringify(message));
  } catch {
    // Ignore transient send errors; fallback poll continues.
  }
}

export interface UseSingleJobTrackerOptions {
  token: string;
  onAuthFailure: (message?: string) => void;
  onJobCompleted?: (job: ApiJob) => void;
  onActiveJobNeedsCookie?: (job: ApiJob) => void;
}

export interface UseSingleJobTrackerResult {
  currentJob: ApiJob | null;
  applyJobUpdate: (job: ApiJob) => void;
  markCurrentJobExpired: () => void;
  trackJob: (jobId: string) => void;
  resetJob: () => void;
}

export function useSingleJobTracker({
  token,
  onAuthFailure,
  onJobCompleted,
  onActiveJobNeedsCookie,
}: UseSingleJobTrackerOptions): UseSingleJobTrackerResult {
  const [currentJob, setCurrentJob] = useState<ApiJob | null>(null);
  const currentJobRef = useRef<ApiJob | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const pollTimerRef = useRef<number | null>(null);
  const pendingPersistRef = useRef<ApiJob | null>(null);
  const persistTimerRef = useRef<number | null>(null);
  const tokenRef = useRef(token);
  const onAuthFailureRef = useRef(onAuthFailure);
  const onJobCompletedRef = useRef(onJobCompleted);
  const onNeedsCookieRef = useRef(onActiveJobNeedsCookie);

  tokenRef.current = token;
  onAuthFailureRef.current = onAuthFailure;
  onJobCompletedRef.current = onJobCompleted;
  onNeedsCookieRef.current = onActiveJobNeedsCookie;

  const flushPendingPersist = useCallback(() => {
    if (persistTimerRef.current !== null) {
      window.clearTimeout(persistTimerRef.current);
      persistTimerRef.current = null;
    }
    const job = pendingPersistRef.current;
    if (!job) return;
    pendingPersistRef.current = null;
    upsertHistoryJob(job);
  }, []);

  const persistJob = useCallback(
    (job: ApiJob, immediate: boolean) => {
      if (immediate) {
        if (pendingPersistRef.current?.id === job.id) {
          pendingPersistRef.current = null;
        }
        if (persistTimerRef.current !== null) {
          window.clearTimeout(persistTimerRef.current);
          persistTimerRef.current = null;
        }
        upsertHistoryJob(job);
        return;
      }
      pendingPersistRef.current = job;
      if (persistTimerRef.current === null) {
        persistTimerRef.current = window.setTimeout(() => {
          persistTimerRef.current = null;
          flushPendingPersist();
        }, PERSIST_THROTTLE_MS);
      }
    },
    [flushPendingPersist],
  );

  const stopTracking = useCallback(() => {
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
    if (pollTimerRef.current !== null) {
      window.clearInterval(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  const applyJobUpdate = useCallback(
    (updated: ApiJob) => {
      if (!updated?.id) return;
      const prev = currentJobRef.current;
      const statusChanged = !prev || prev.id !== updated.id || prev.status !== updated.status;
      const isTerminal = !ACTIVE_STATUSES.has(updated.status);

      currentJobRef.current = updated;
      setCurrentJob(updated);
      persistJob(updated, statusChanged || isTerminal);

      if (updated.status === "completed") {
        onJobCompletedRef.current?.(updated);
      } else if (
        updated.status === "failed" &&
        updated.requires_cookie &&
        prev &&
        prev.id === updated.id &&
        ACTIVE_STATUSES.has(prev.status)
      ) {
        onNeedsCookieRef.current?.(updated);
      }

      if (isTerminal && pollTimerRef.current !== null) {
        window.clearInterval(pollTimerRef.current);
        pollTimerRef.current = null;
      }
    },
    [persistJob],
  );

  const markCurrentJobExpired = useCallback(() => {
    const existing = currentJobRef.current;
    if (!existing) return;
    const updated = markJobFilesExpired(existing);
    currentJobRef.current = updated;
    setCurrentJob(updated);
    persistJob(updated, true);
  }, [persistJob]);

  const handleJobNotFound = useCallback(
    (jobId: string) => {
      const existing = currentJobRef.current;
      if (!existing || existing.id !== jobId) return;
      const reconciled = reconcileMissingJob(existing);
      currentJobRef.current = reconciled;
      setCurrentJob(reconciled);
      persistJob(reconciled, true);
      stopTracking();
    },
    [persistJob, stopTracking],
  );

  const trackJob = useCallback(
    (jobId: string) => {
      stopTracking();
      const activeToken = tokenRef.current;
      if (!activeToken) return;

      try {
        const socket = new WebSocket(buildWsUrl(activeToken));
        wsRef.current = socket;
        socket.onopen = () => {
          if (wsRef.current !== socket) return;
          sendWsMessage(socket, { type: "subscribe", ids: [jobId] });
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
          if (msg.type === "job_updated" && msg.job?.id === jobId) {
            applyJobUpdate(msg.job);
          } else if (msg.type === "job_not_found" && msg.id === jobId) {
            handleJobNotFound(jobId);
          }
        };
        socket.onclose = () => {
          if (wsRef.current === socket) {
            wsRef.current = null;
          }
        };
      } catch {
        wsRef.current = null;
      }

      pollTimerRef.current = window.setInterval(() => {
        const job = currentJobRef.current;
        if (!job || job.id !== jobId) return;
        if (!ACTIVE_STATUSES.has(job.status)) {
          if (pollTimerRef.current !== null) {
            window.clearInterval(pollTimerRef.current);
            pollTimerRef.current = null;
          }
          return;
        }
        if (wsRef.current && wsRef.current.readyState === WebSocket.OPEN) {
          return;
        }
        void getJob(tokenRef.current, jobId)
          .then((fresh) => {
            applyJobUpdate(fresh);
          })
          .catch((err: unknown) => {
            if (err instanceof ApiError && err.status === 401) {
              stopTracking();
              onAuthFailureRef.current(formatClientError(err));
            } else if (err instanceof ApiError && err.status === 404) {
              handleJobNotFound(jobId);
            }
          });
      }, FALLBACK_POLL_MS);
    },
    [applyJobUpdate, handleJobNotFound, stopTracking],
  );

  const resetJob = useCallback(() => {
    flushPendingPersist();
    stopTracking();
    currentJobRef.current = null;
    setCurrentJob(null);
  }, [flushPendingPersist, stopTracking]);

  useEffect(() => {
    const handleUnload = () => {
      flushPendingPersist();
    };
    window.addEventListener("beforeunload", handleUnload);
    window.addEventListener("pagehide", handleUnload);
    return () => {
      window.removeEventListener("beforeunload", handleUnload);
      window.removeEventListener("pagehide", handleUnload);
      flushPendingPersist();
      stopTracking();
    };
  }, [flushPendingPersist, stopTracking]);

  return {
    currentJob,
    applyJobUpdate,
    markCurrentJobExpired,
    trackJob,
    resetJob,
  };
}
