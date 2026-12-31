import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, buildWsUrl, getJob, verifyAuth } from "../lib/api.ts";
import { ACTIVE_STATUSES, formatClientError } from "../lib/format.ts";
import {
  HISTORY_STORAGE_KEY,
  clearTerminalHistoryJobs,
  loadJobHistory,
  markJobFilesExpired,
  needsServerSync,
  reconcileMissingJob,
  removeHistoryJob,
  shouldMergeIncomingJob,
  upsertHistoryJob,
} from "../lib/history-storage.ts";
import type { ApiJob, WsClientMessage, WsEvent } from "../types/api.ts";

export type ConnectionState = "connecting" | "ready" | "error" | "auth_required";

const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 10000;
const PERSIST_THROTTLE_MS = 1000;

function jobsListToMap(jobs: ApiJob[]): Map<string, ApiJob> {
  const map = new Map<string, ApiJob>();
  for (const job of jobs) {
    if (job?.id) map.set(job.id, job);
  }
  return map;
}

function sendWsMessage(socket: WebSocket | null, message: WsClientMessage): void {
  if (!socket || socket.readyState !== WebSocket.OPEN || typeof socket.send !== "function") {
    return;
  }
  try {
    socket.send(JSON.stringify(message));
  } catch {
    // Ignore transient send errors; reconnect will re-subscribe.
  }
}

export interface UpsertJobOptions {
  subscribe?: boolean;
  immediatePersist?: boolean;
}

export interface UseJobsRealtimeOptions {
  token: string;
  authError: boolean;
  onAuthFailure: (message?: string) => void;
  onClearAuthFailure: () => void;
  onErrorToast: (message: string) => void;
  onActiveJobNeedsCookie?: (job: ApiJob) => void;
}

export interface UseJobsRealtimeResult {
  jobsById: Map<string, ApiJob>;
  connectionState: ConnectionState;
  upsertJob: (job: ApiJob, options?: UpsertJobOptions) => void;
  removeJob: (id: string) => void;
  markJobExpired: (id: string) => void;
  clearTerminalJobs: () => void;
  syncJobs: (overrideToken?: string) => Promise<boolean>;
  reconnectNow: (overrideToken?: string) => void;
}

export function useJobsRealtime({
  token,
  authError,
  onAuthFailure,
  onClearAuthFailure,
  onErrorToast,
  onActiveJobNeedsCookie,
}: UseJobsRealtimeOptions): UseJobsRealtimeResult {
  const [jobsById, setJobsById] = useState<Map<string, ApiJob>>(() =>
    jobsListToMap(loadJobHistory()),
  );
  const [connectionState, setConnectionState] = useState<ConnectionState>(
    token ? "connecting" : "auth_required",
  );

  const wsRef = useRef<WebSocket | null>(null);
  const reconnectAttemptRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
  const pendingPersistRef = useRef<Map<string, ApiJob>>(new Map());
  const persistTimerRef = useRef<number | null>(null);
  const authErrorRef = useRef(authError);
  const tokenRef = useRef(token);
  const jobsRef = useRef<Map<string, ApiJob>>(jobsById);
  const onNeedsCookieRef = useRef(onActiveJobNeedsCookie);
  const onAuthFailureRef = useRef(onAuthFailure);
  const onClearAuthFailureRef = useRef(onClearAuthFailure);
  const onErrorToastRef = useRef(onErrorToast);
  const unmountedRef = useRef(false);

  authErrorRef.current = authError;
  tokenRef.current = token;
  onNeedsCookieRef.current = onActiveJobNeedsCookie;
  onAuthFailureRef.current = onAuthFailure;
  onClearAuthFailureRef.current = onClearAuthFailure;
  onErrorToastRef.current = onErrorToast;

  const flushPendingPersists = useCallback(() => {
    if (persistTimerRef.current !== null) {
      window.clearTimeout(persistTimerRef.current);
      persistTimerRef.current = null;
    }
    if (pendingPersistRef.current.size === 0) return;
    const toFlush = Array.from(pendingPersistRef.current.values());
    pendingPersistRef.current.clear();
    for (const job of toFlush) {
      upsertHistoryJob(job);
    }
  }, []);

  const schedulePersist = useCallback(
    (job: ApiJob, immediate: boolean) => {
      if (immediate) {
        pendingPersistRef.current.delete(job.id);
        upsertHistoryJob(job);
        return;
      }
      pendingPersistRef.current.set(job.id, job);
      if (persistTimerRef.current === null) {
        persistTimerRef.current = window.setTimeout(() => {
          persistTimerRef.current = null;
          flushPendingPersists();
        }, PERSIST_THROTTLE_MS);
      }
    },
    [flushPendingPersists],
  );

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

  const upsertJob = useCallback(
    (job: ApiJob, options?: UpsertJobOptions) => {
      if (!job?.id) return;
      const existing = jobsRef.current.get(job.id);
      if (!shouldMergeIncomingJob(existing, job)) {
        return;
      }

      const next = new Map(jobsRef.current);
      next.set(job.id, job);
      jobsRef.current = next;
      setJobsById(next);

      const statusChanged = !existing || existing.status !== job.status;
      const filesChanged =
        (existing?.output_files?.length ?? 0) !== (job.output_files?.length ?? 0);
      const isTerminal = !ACTIVE_STATUSES.has(job.status);
      const immediate = Boolean(
        options?.immediatePersist || statusChanged || filesChanged || isTerminal,
      );
      schedulePersist(job, immediate);

      if (options?.subscribe) {
        sendWsMessage(wsRef.current, { type: "subscribe", ids: [job.id] });
      }
    },
    [schedulePersist],
  );

  const removeJob = useCallback((id: string) => {
    pendingPersistRef.current.delete(id);
    const next = new Map(jobsRef.current);
    const hadJob = next.delete(id);
    if (hadJob) {
      jobsRef.current = next;
      setJobsById(next);
    }
    removeHistoryJob(id);
    sendWsMessage(wsRef.current, { type: "unsubscribe", ids: [id] });
  }, []);

  const markJobExpired = useCallback(
    (id: string) => {
      const existing = jobsRef.current.get(id);
      if (!existing) return;
      const updated = markJobFilesExpired(existing);
      const next = new Map(jobsRef.current);
      next.set(id, updated);
      jobsRef.current = next;
      setJobsById(next);
      schedulePersist(updated, true);
    },
    [schedulePersist],
  );

  const clearTerminalJobs = useCallback(() => {
    for (const [id, job] of pendingPersistRef.current.entries()) {
      if (!ACTIVE_STATUSES.has(job.status)) {
        pendingPersistRef.current.delete(id);
      }
    }
    const remaining = clearTerminalHistoryJobs();
    const next = jobsListToMap(remaining);
    jobsRef.current = next;
    setJobsById(next);
  }, []);

  const connectSocket = useCallback(
    (overrideToken?: string) => {
      const activeToken = overrideToken !== undefined ? overrideToken : tokenRef.current;
      if (unmountedRef.current || !activeToken || authErrorRef.current) {
        return;
      }

      closeSocket();
      setConnectionState("connecting");

      let socket: WebSocket;
      try {
        socket = new WebSocket(buildWsUrl(activeToken));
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

        const idsToSubscribe = Array.from(jobsRef.current.values())
          .filter((job) => needsServerSync(job))
          .map((job) => job.id);
        if (idsToSubscribe.length > 0) {
          sendWsMessage(socket, { type: "subscribe", ids: idsToSubscribe });
        }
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

        if (msg.type === "job_updated" && msg.job?.id) {
          const prevJob = jobsRef.current.get(msg.job.id);
          if (!prevJob) return;
          upsertJob(msg.job);
          if (
            msg.job.status === "failed" &&
            msg.job.requires_cookie &&
            ACTIVE_STATUSES.has(prevJob.status)
          ) {
            onNeedsCookieRef.current?.(msg.job);
          }
        } else if (msg.type === "job_deleted" && msg.id) {
          removeJob(msg.id);
        } else if (msg.type === "job_not_found" && msg.id) {
          const existing = jobsRef.current.get(msg.id);
          if (existing) {
            const reconciled = reconcileMissingJob(existing);
            if (reconciled !== existing) {
              upsertJob(reconciled, { immediatePersist: true });
            }
          }
        }
      };

      socket.onerror = () => {
        if (wsRef.current !== socket) return;
        if (!authErrorRef.current) {
          setConnectionState("error");
        }
      };

      socket.onclose = () => {
        if (wsRef.current !== socket) return;
        wsRef.current = null;
        if (unmountedRef.current || authErrorRef.current || !tokenRef.current) {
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
    },
    [closeSocket, removeJob, upsertJob],
  );

  const syncJobs = useCallback(
    async (overrideToken?: string): Promise<boolean> => {
      const activeToken = overrideToken !== undefined ? overrideToken : tokenRef.current;
      if (!activeToken) {
        closeSocket();
        setConnectionState("auth_required");
        onAuthFailureRef.current("Vui lòng nhập mã truy cập để bắt đầu sử dụng.");
        return false;
      }

      try {
        await verifyAuth(activeToken);
        if (unmountedRef.current) return false;
        onClearAuthFailureRef.current();
      } catch (err) {
        if (unmountedRef.current) return false;
        if (err instanceof ApiError && err.status === 401) {
          closeSocket();
          setConnectionState("auth_required");
          onAuthFailureRef.current(formatClientError(err));
          return false;
        }
        if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) {
          setConnectionState("error");
        }
        onErrorToastRef.current(
          formatClientError(err, "Không thể kết nối tới máy chủ. Vui lòng thử lại sau."),
        );
        return false;
      }

      const stored = loadJobHistory();
      const storedMap = jobsListToMap(stored);
      jobsRef.current = storedMap;
      setJobsById(storedMap);

      const toSync = stored.filter((job) => needsServerSync(job));
      if (toSync.length === 0) {
        return true;
      }

      const results = await Promise.allSettled(
        toSync.map(async (job) => ({
          job,
          fresh: await getJob(activeToken, job.id),
        })),
      );

      if (unmountedRef.current) return false;

      let sawUnauthorized = false;
      for (let i = 0; i < results.length; i += 1) {
        const result = results[i];
        const target = toSync[i];
        if (!result || !target) continue;

        if (result.status === "fulfilled") {
          upsertJob(result.value.fresh, { immediatePersist: true });
        } else {
          const reason = result.reason;
          if (reason instanceof ApiError && reason.status === 401) {
            sawUnauthorized = true;
            closeSocket();
            setConnectionState("auth_required");
            onAuthFailureRef.current(formatClientError(reason));
            break;
          }
          if (reason instanceof ApiError && reason.status === 404) {
            const current = jobsRef.current.get(target.id) ?? target;
            const reconciled = reconcileMissingJob(current);
            if (reconciled !== current) {
              upsertJob(reconciled, { immediatePersist: true });
            }
          }
        }
      }

      return !sawUnauthorized;
    },
    [closeSocket, upsertJob],
  );

  const reconnectNow = useCallback(
    (overrideToken?: string) => {
      const activeToken = overrideToken !== undefined ? overrideToken : tokenRef.current;
      if (!activeToken) {
        closeSocket();
        setConnectionState("auth_required");
        return;
      }
      reconnectAttemptRef.current = 0;
      authErrorRef.current = false;
      connectSocket(activeToken);
    },
    [closeSocket, connectSocket],
  );

  useEffect(() => {
    const handleStorage = (event: StorageEvent) => {
      if (event.key !== HISTORY_STORAGE_KEY && event.key !== null) {
        return;
      }
      const prevMap = jobsRef.current;
      const loaded = loadJobHistory();
      const nextMap = jobsListToMap(loaded);
      jobsRef.current = nextMap;
      setJobsById(nextMap);

      const newSyncIds = loaded
        .filter((job) => !prevMap.has(job.id) && needsServerSync(job))
        .map((job) => job.id);
      if (newSyncIds.length > 0) {
        sendWsMessage(wsRef.current, { type: "subscribe", ids: newSyncIds });
      }
    };

    const handleBeforeUnload = () => {
      flushPendingPersists();
    };

    window.addEventListener("storage", handleStorage);
    window.addEventListener("beforeunload", handleBeforeUnload);
    window.addEventListener("pagehide", handleBeforeUnload);
    return () => {
      window.removeEventListener("storage", handleStorage);
      window.removeEventListener("beforeunload", handleBeforeUnload);
      window.removeEventListener("pagehide", handleBeforeUnload);
      flushPendingPersists();
    };
  }, [flushPendingPersists]);

  useEffect(() => {
    unmountedRef.current = false;
    if (!token) {
      closeSocket();
      setConnectionState("auth_required");
      onAuthFailureRef.current("Vui lòng nhập mã truy cập để bắt đầu sử dụng.");
      return () => {
        unmountedRef.current = true;
        closeSocket();
      };
    }

    let cancelled = false;
    void (async () => {
      const ok = await syncJobs(token);
      if (!cancelled && ok && !authErrorRef.current) {
        connectSocket(token);
      }
    })();

    return () => {
      cancelled = true;
      unmountedRef.current = true;
      closeSocket();
    };
  }, [closeSocket, connectSocket, syncJobs, token]);

  useEffect(() => {
    if (authError) {
      closeSocket();
      setConnectionState("auth_required");
    }
  }, [authError, closeSocket]);

  return {
    jobsById,
    connectionState,
    upsertJob,
    removeJob,
    markJobExpired,
    clearTerminalJobs,
    syncJobs,
    reconnectNow,
  };
}
