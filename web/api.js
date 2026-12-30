const TOKEN_STORAGE_KEY = "fsdl_api_token";

export class ApiError extends Error {
  constructor(status, code, message) {
    super(message || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = code || "http_error";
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
    throw new ApiError(0, "network_error", err?.message || "Không thể kết nối tới máy chủ");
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
    throw new ApiError(res.status, code, message);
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

export function createJob(token, { source_url, title }) {
  const payload = { source_url };
  if (title && title.trim() !== "") {
    payload.title = title.trim();
  }
  return apiRequest("/api/jobs", { method: "POST", body: payload, token });
}

export function cancelJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/cancel`, { method: "POST", token });
}

export function retryJob(token, id) {
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}/retry`, { method: "POST", token });
}

export function deleteJob(token, id, deleteFiles = false) {
  const suffix = deleteFiles ? "?delete_files=true" : "";
  return apiRequest(`/api/jobs/${encodeURIComponent(id)}${suffix}`, {
    method: "DELETE",
    token,
  });
}

export function buildJobFileUrl(id, index, token) {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  return `/api/jobs/${encodeURIComponent(id)}/files/${index}?token=${encodeURIComponent(resolvedToken)}`;
}

export function buildJobArchiveUrl(id, token) {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  return `/api/jobs/${encodeURIComponent(id)}/archive?token=${encodeURIComponent(resolvedToken)}`;
}

export function buildWsUrl(token) {
  const resolvedToken = token !== undefined ? token : getStoredToken();
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${window.location.host}/api/ws?token=${encodeURIComponent(resolvedToken)}`;
}
