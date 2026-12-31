import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, buildWsUrl, listJobs } from "../lib/api.ts";
import { ACTIVE_STATUSES, formatClientError } from "../lib/format.ts";
import type { ApiJob, WsEvent } from "../types/api.ts";

export type ConnectionState = "connecting" | "ready" | "error" | "auth_required";

const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 10000;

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
  upsertJob: (job: ApiJob) => void;
  removeJob: (id: string) => void;
  loadJobs: (overrideToken?: string) => Promise<boolean>;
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
  const [jobsById, setJobsById] = useState<Map<string, ApiJob>>(() => new Map());
  const [connectionState, setConnectionState] = useState<ConnectionState>(
    token ? "connecting" : "auth_required",
  );

  const wsRef = useRef<WebSocket | null>(null);
  const reconnectAttemptRef = useRef(0);
  const reconnectTimerRef = useRef<number | null>(null);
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
  jobsRef.current = jobsById;
  onNeedsCookieRef.current = onActiveJobNeedsCookie;
  onAuthFailureRef.current = onAuthFailure;
  onClearAuthFailureRef.current = onClearAuthFailure;
  onErrorToastRef.current = onErrorToast;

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
    setJobsById((prev) => {
      const next = new Map(prev);
      next.set(job.id, job);
      return next;
    });
  }, []);

  const removeJob = useCallback((id: string) => {
    setJobsById((prev) => {
      if (!prev.has(id)) return prev;
      const next = new Map(prev);
      next.delete(id);
      return next;
    });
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
          const next = new Map<string, ApiJob>();
          for (const job of msg.jobs) {
            if (job?.id) next.set(job.id, job);
          }
          setJobsById(next);
        } else if ((msg.type === "job_created" || msg.type === "job_updated") && msg.job?.id) {
          const prevJob = jobsRef.current.get(msg.job.id);
          upsertJob(msg.job);
          if (
            msg.type === "job_updated" &&
            msg.job.status === "failed" &&
            msg.job.requires_cookie &&
            prevJob &&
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

  const loadJobs = useCallback(
    async (overrideToken?: string): Promise<boolean> => {
      const activeToken = overrideToken !== undefined ? overrideToken : tokenRef.current;
      if (!activeToken) {
        closeSocket();
        setConnectionState("auth_required");
        onAuthFailureRef.current("Vui lòng nhập mã truy cập để bắt đầu sử dụng.");
        return false;
      }

      try {
        const data = await listJobs(activeToken, 100);
        if (unmountedRef.current) return false;
        onClearAuthFailureRef.current();
        const next = new Map<string, ApiJob>();
        if (Array.isArray(data?.jobs)) {
          for (const job of data.jobs) {
            if (job?.id) next.set(job.id, job);
          }
        }
        setJobsById(next);
        return true;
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
          formatClientError(err, "Không tải được danh sách. Vui lòng thử lại sau."),
        );
        return false;
      }
    },
    [closeSocket],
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
      const ok = await loadJobs(token);
      if (!cancelled && ok && !authErrorRef.current) {
        connectSocket(token);
      }
    })();

    return () => {
      cancelled = true;
      unmountedRef.current = true;
      closeSocket();
    };
  }, [closeSocket, connectSocket, loadJobs, token]);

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
    loadJobs,
    reconnectNow,
  };
}
