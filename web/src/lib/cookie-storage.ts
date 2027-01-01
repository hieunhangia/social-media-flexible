export const COOKIE_STORAGE_KEY = "smf_cookie_code";

function decodeBase64Url(encoded: string): string {
  if (!encoded) {
    throw new Error("Thiếu thông tin nội dung cần tải.");
  }
  if (!/^[A-Za-z0-9\-_]+$/.test(encoded)) {
    throw new Error("Liên kết không hợp lệ. Vui lòng mở lại từ trình duyệt.");
  }
  const padded = encoded.replace(/-/g, "+").replace(/_/g, "/");
  const mod = padded.length % 4;
  if (mod === 1) {
    throw new Error("Liên kết không hợp lệ. Vui lòng mở lại từ trình duyệt.");
  }
  const base64 = mod === 0 ? padded : padded + "=".repeat(4 - mod);
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

export interface CookieCodeSummary {
  domains: string[];
  count: number;
}

export function getStoredCookieCode(): string {
  try {
    const raw = window.localStorage.getItem(COOKIE_STORAGE_KEY);
    if (raw === null || raw.trim() === "") {
      return "";
    }
    return raw.trim();
  } catch {
    return "";
  }
}

export function setStoredCookieCode(code: string): string {
  const cleaned = code.trim();
  try {
    if (cleaned) {
      window.localStorage.setItem(COOKIE_STORAGE_KEY, cleaned);
    } else {
      window.localStorage.removeItem(COOKIE_STORAGE_KEY);
    }
  } catch {
    // Ignore storage quota or privacy mode failures.
  }
  return cleaned;
}

export function clearStoredCookieCode(): void {
  try {
    window.localStorage.removeItem(COOKIE_STORAGE_KEY);
  } catch {
    // Ignore storage quota or privacy mode failures.
  }
}

export function isValidCookieCodeFormat(code: string): boolean {
  return code.trim().startsWith("smfc1:");
}

export function decodeCookieCodeSummary(code: string): CookieCodeSummary | null {
  const trimmed = code.trim();
  if (!isValidCookieCodeFormat(trimmed)) {
    return null;
  }

  const encoded = trimmed.slice("smfc1:".length).trim();
  if (!encoded) {
    return null;
  }

  try {
    const text = decodeBase64Url(encoded);
    const parsed = JSON.parse(text) as {
      domains?: unknown;
      cookies?: unknown;
    } | null;
    if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.cookies)) {
      return null;
    }

    const domainSet = new Set<string>();
    if (Array.isArray(parsed.domains)) {
      for (const item of parsed.domains) {
        if (typeof item === "string" && item.trim()) {
          domainSet.add(item.trim());
        }
      }
    }
    if (domainSet.size === 0) {
      for (const rawCookie of parsed.cookies) {
        if (rawCookie && typeof rawCookie === "object") {
          const dom = (rawCookie as { domain?: unknown }).domain;
          if (typeof dom === "string" && dom.trim()) {
            domainSet.add(dom.trim().replace(/^\.+/, ""));
          }
        }
      }
    }

    return {
      domains: Array.from(domainSet),
      count: parsed.cookies.length,
    };
  } catch {
    return null;
  }
}
