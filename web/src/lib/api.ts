import type {
  ApiErrorResponse,
  ApiJob,
  CreateJobPayload,
  DeleteJobResponse,
  DownloadLinkResponse,
  InspectResult,
  VerifyAuthResponse,
} from "../types/api.ts";
import { getStoredToken } from "./auth-storage.ts";

export interface ApiErrorOptions {
  detailCode?: string | null;
  userMessage?: string | null;
  requiresCookie?: boolean;
}

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly detailCode: string | null;
  readonly userMessage: string | null;
  readonly requiresCookie: boolean;

  constructor(
    status: number,
    code: string,
    message: string,
    { detailCode = null, userMessage = null, requiresCookie = false }: ApiErrorOptions = {},
  ) {
    super(message || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = code || "http_error";
    this.detailCode = detailCode;
    this.userMessage = userMessage;
    this.requiresCookie = requiresCookie;
  }
}

export interface ApiRequestOptions {
  method?: string;
  body?: unknown;
  token?: string;
}

export async function apiRequest<T>(
  path: string,
  { method = "GET", body, token }: ApiRequestOptions = {},
): Promise<T> {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  const headers: Record<string, string> = {
    Authorization: `Bearer ${resolvedToken}`,
  };

  let serializedBody: string | undefined;
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    serializedBody = JSON.stringify(body);
  }

  let res: Response;
  try {
    res = await fetch(path, {
      method,
      headers,
      body: serializedBody,
    });
  } catch (err) {
    const message = err instanceof Error ? err.message : "Network error";
    throw new ApiError(0, "network_error", message, {
      detailCode: "network_error",
      userMessage: "Không thể kết nối tới máy chủ. Vui lòng kiểm tra mạng và thử lại.",
    });
  }

  let data: unknown = null;
  const text = await res.text();
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }

  if (!res.ok) {
    const errorObj = (data as Partial<ApiErrorResponse> | null)?.error;
    const code = errorObj?.code || "http_error";
    const message = errorObj?.message || text || `HTTP ${res.status}`;
    const detailCode = errorObj?.detail_code || null;
    const userMessage =
      typeof errorObj?.user_message === "string" && errorObj.user_message.trim()
        ? errorObj.user_message.trim()
        : null;
    const requiresCookie = Boolean(errorObj?.requires_cookie);
    throw new ApiError(res.status, code, message, {
      detailCode,
      userMessage,
      requiresCookie,
    });
  }

  return data as T;
}

export function verifyAuth(token: string): Promise<VerifyAuthResponse> {
  return apiRequest<VerifyAuthResponse>("/api/auth/verify", { token });
}

export function getJob(token: string, id: string): Promise<ApiJob> {
  return apiRequest<ApiJob>(`/api/jobs/${encodeURIComponent(id)}`, { token });
}

export interface InspectMediaParams {
  source_url: string;
  cookie_code?: string;
}

export function inspectMedia(
  token: string,
  { source_url, cookie_code }: InspectMediaParams,
): Promise<InspectResult> {
  const payload: InspectMediaParams = { source_url };
  if (typeof cookie_code === "string" && cookie_code.trim() !== "") {
    payload.cookie_code = cookie_code.trim();
  }
  return apiRequest<InspectResult>("/api/inspect", {
    method: "POST",
    body: payload,
    token,
  });
}

export function createJob(token: string, payload: CreateJobPayload): Promise<ApiJob> {
  const body: CreateJobPayload = { source_url: payload.source_url };
  if (payload.title && payload.title.trim() !== "") {
    body.title = payload.title.trim();
  }
  if (typeof payload.referer === "string" && payload.referer.trim() !== "") {
    body.referer = payload.referer.trim();
  }
  if (typeof payload.origin === "string" && payload.origin.trim() !== "") {
    body.origin = payload.origin.trim();
  }
  if (typeof payload.video_format_id === "string" && payload.video_format_id.trim() !== "") {
    body.video_format_id = payload.video_format_id.trim();
  }
  if (typeof payload.audio_format_id === "string" && payload.audio_format_id.trim() !== "") {
    body.audio_format_id = payload.audio_format_id.trim();
  }
  if (typeof payload.download_mode === "string" && payload.download_mode.trim() !== "") {
    body.download_mode = payload.download_mode;
  }
  if (typeof payload.cookie_code === "string" && payload.cookie_code.trim() !== "") {
    body.cookie_code = payload.cookie_code.trim();
  }
  return apiRequest<ApiJob>("/api/jobs", { method: "POST", body, token });
}

export function cancelJob(token: string, id: string): Promise<ApiJob> {
  return apiRequest<ApiJob>(`/api/jobs/${encodeURIComponent(id)}/cancel`, {
    method: "POST",
    token,
  });
}

export function retryJob(token: string, id: string, cookieCode?: string): Promise<ApiJob> {
  const cleanedCookie = typeof cookieCode === "string" ? cookieCode.trim() : "";
  return apiRequest<ApiJob>(`/api/jobs/${encodeURIComponent(id)}/retry`, {
    method: "POST",
    ...(cleanedCookie ? { body: { cookie_code: cleanedCookie } } : {}),
    token,
  });
}

export function deleteJob(token: string, id: string): Promise<DeleteJobResponse> {
  return apiRequest<DeleteJobResponse>(`/api/jobs/${encodeURIComponent(id)}`, {
    method: "DELETE",
    token,
  });
}

export function fetchJobFileLink(
  token: string,
  id: string,
  index: number,
): Promise<DownloadLinkResponse> {
  return apiRequest<DownloadLinkResponse>(
    `/api/jobs/${encodeURIComponent(id)}/files/${index}/link`,
    { token },
  );
}

export function fetchJobArchiveLink(token: string, id: string): Promise<DownloadLinkResponse> {
  return apiRequest<DownloadLinkResponse>(`/api/jobs/${encodeURIComponent(id)}/archive/link`, {
    token,
  });
}

export function buildWsUrl(token?: string): string {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${window.location.host}/api/ws?token=${encodeURIComponent(resolvedToken)}`;
}
