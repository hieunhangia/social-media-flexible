const TOKEN_STORAGE_KEY = "smf_api_token";

export function getStoredToken(): string {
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

export function setStoredToken(token: string): string {
  const cleaned = token.trim();
  try {
    if (cleaned) {
      window.localStorage.setItem(TOKEN_STORAGE_KEY, cleaned);
    } else {
      window.localStorage.removeItem(TOKEN_STORAGE_KEY);
    }
  } catch {
    // Ignore storage quota or privacy mode failures.
  }
  return cleaned;
}
