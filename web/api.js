const TOKEN_STORAGE_KEY = "smf_api_token";

export class ApiError extends Error {
  constructor(status, code, message, { detailCode = null, userMessage = null } = {}) {
    super(message || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = code || "http_error";
    this.detailCode = detailCode;
    this.userMessage = userMessage;
  }
}

export function getStoredToken() {
  try {
    const raw = window.localStorage.getItem(TOKEN_STORAGE_KEY);
    if (raw === null || raw.trim() === "") {
      return "";
    }
    return raw.trim();
  } catch {
    return "";
  }
}

export function setStoredToken(token) {
  const cleaned = typeof token === "string" ? token.trim() : "";
  try {
    if (cleaned) {
      window.localStorage.setItem(TOKEN_STORAGE_KEY, cleaned);
    } else {
      window.localStorage.removeItem(TOKEN_STORAGE_KEY);
    }
  } catch {
    // Ignore storage quota / privacy mode failures.
  }
  return cleaned;
}

export async function apiRequest(path, { method = "GET", body, token } = {}) {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  const headers = {
    Authorization: `Bearer ${resolvedToken}`,
  };
  let serializedBody;
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    serializedBody = JSON.stringify(body);
  }

  let res;
  try {
    res = await fetch(path, {
      method,
      headers,
      body: serializedBody,
    });
  } catch (err) {
    throw new ApiError(0, "network_error", err?.message || "Network error", {
      detailCode: "network_error",
      userMessage: "Không thể kết nối tới máy chủ. Vui lòng kiểm tra mạng và thử lại.",
    });
  }

  let data = null;
  const text = await res.text();
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }

  if (!res.ok) {
    const code = data?.error?.code || "http_error";
    const message = data?.error?.message || text || `HTTP ${res.status}`;
    const detailCode = data?.error?.detail_code || null;
    const userMessage =
      typeof data?.error?.user_message === "string" && data.error.user_message.trim()
        ? data.error.user_message.trim()
        : null;
    throw new ApiError(res.status, code, message, { detailCode, userMessage });
  }

  return data;
}

export function fetchSystemStatus(token) {
  return apiRequest("/api/system/status", { token });
}

export function updateYtdlp(token) {
  return apiRequest("/api/system/update-ytdlp", { method: "POST", token });
}

export function listJobs(token, limit = 100) {
  const params = new URLSearchParams({ limit: String(limit) });
  return apiRequest(`/api/jobs?${params.toString()}`, { token });
}

export function getJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}`, { token });
}

export function inspectMedia(token, { source_url, cookie_code } = {}) {
  const payload = { source_url };
  if (typeof cookie_code === "string" && cookie_code.trim() !== "") {
    payload.cookie_code = cookie_code.trim();
  }
  return apiRequest("/api/inspect", {
    method: "POST",
    body: payload,
    token,
  });
}

export function createJob(
  token,
  { source_url, title, direct_items, video_format_id, audio_format_id, download_mode, cookie_code },
) {
  const payload = { source_url };
  if (title && title.trim() !== "") {
    payload.title = title.trim();
  }
  if (Array.isArray(direct_items) && direct_items.length > 0) {
    payload.direct_items = direct_items;
  }
  if (typeof video_format_id === "string" && video_format_id.trim() !== "") {
    payload.video_format_id = video_format_id.trim();
  }
  if (typeof audio_format_id === "string" && audio_format_id.trim() !== "") {
    payload.audio_format_id = audio_format_id.trim();
  }
  if (typeof download_mode === "string" && download_mode.trim() !== "") {
    payload.download_mode = download_mode.trim();
  }
  if (typeof cookie_code === "string" && cookie_code.trim() !== "") {
    payload.cookie_code = cookie_code.trim();
  }
  return apiRequest("/api/jobs", { method: "POST", body: payload, token });
}

export function cancelJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/cancel`, { method: "POST", token });
}

export function retryJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/retry`, { method: "POST", token });
}

export function deleteJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}`, {
    method: "DELETE",
    token,
  });
}

export function fetchJobFileLink(token, id, index) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/files/${index}/link`, { token });
}

export function fetchJobArchiveLink(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/archive/link`, { token });
}

export function buildWsUrl(token) {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${window.location.host}/api/ws?token=${encodeURIComponent(resolvedToken)}`;
}
