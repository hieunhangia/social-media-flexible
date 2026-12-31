import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, buildWsUrl, getJob } from "../lib/api.ts";
import { ACTIVE_STATUSES, formatClientError } from "../lib/format.ts";
import type { ApiJob, WsEvent } from "../types/api.ts";

const FALLBACK_POLL_MS = 2000;

export interface UseSingleJobTrackerOptions {
  token: string;
  onAuthFailure: (message?: string) => void;
  onJobCompleted?: (job: ApiJob) => void;
  onActiveJobNeedsCookie?: (job: ApiJob) => void;
}

export interface UseSingleJobTrackerResult {
  currentJob: ApiJob | null;
  applyJobUpdate: (job: ApiJob) => void;
  trackJob: (jobId: string) => void;
  stopTracking: () => void;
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
  const tokenRef = useRef(token);
  const onAuthFailureRef = useRef(onAuthFailure);
  const onJobCompletedRef = useRef(onJobCompleted);
  const onNeedsCookieRef = useRef(onActiveJobNeedsCookie);

  tokenRef.current = token;
  onAuthFailureRef.current = onAuthFailure;
  onJobCompletedRef.current = onJobCompleted;
  onNeedsCookieRef.current = onActiveJobNeedsCookie;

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

  const applyJobUpdate = useCallback((updated: ApiJob) => {
    if (!updated?.id) return;
    const prev = currentJobRef.current;
    currentJobRef.current = updated;
    setCurrentJob(updated);

    if (updated.status === "completed") {
      onJobCompletedRef.current?.(updated);
    } else if (
      updated.status === "failed" &&
      updated.requires_cookie &&
      prev &&
      ACTIVE_STATUSES.has(prev.status)
    ) {
      onNeedsCookieRef.current?.(updated);
    }

    if (!ACTIVE_STATUSES.has(updated.status) && pollTimerRef.current !== null) {
      window.clearInterval(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  const trackJob = useCallback(
    (jobId: string) => {
      stopTracking();
      const activeToken = tokenRef.current;
      if (!activeToken) return;

      try {
        const socket = new WebSocket(buildWsUrl(activeToken));
        wsRef.current = socket;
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
            const match = msg.jobs.find((j) => j?.id === jobId);
            if (match) applyJobUpdate(match);
          } else if (
            (msg.type === "job_created" || msg.type === "job_updated") &&
            msg.job?.id === jobId
          ) {
            applyJobUpdate(msg.job);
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
            }
          });
      }, FALLBACK_POLL_MS);
    },
    [applyJobUpdate, stopTracking],
  );

  const resetJob = useCallback(() => {
    stopTracking();
    currentJobRef.current = null;
    setCurrentJob(null);
  }, [stopTracking]);

  useEffect(() => {
    return () => stopTracking();
  }, [stopTracking]);

  return {
    currentJob,
    applyJobUpdate,
    trackJob,
    stopTracking,
    resetJob,
  };
}
