import { useState } from "react";
import type { FormEvent } from "react";
import { useAuth } from "../context/AuthContext.tsx";
import { useCookieModal } from "../context/CookieModalContext.tsx";
import { useToast } from "../context/ToastContext.tsx";
import { ApiError } from "../lib/api.ts";
import { isValidCookieCodeFormat } from "../lib/cookie-format.ts";
import { formatClientError } from "../lib/format.ts";

export function SettingsPanel() {
  const { settingsOpen, handleAuthError } = useAuth();
  const { hasCookie, domains, loadingCookie, saveCookieCode, clearCookieCode } = useCookieModal();
  const { showToast } = useToast();

  const [cookieDraft, setCookieDraft] = useState("");
  const [cookieVisible, setCookieVisible] = useState(false);
  const [cookieError, setCookieError] = useState("");
  const [busy, setBusy] = useState(false);

  if (!settingsOpen) {
    return null;
  }

  const handleCookieSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setCookieError("");

    const trimmed = cookieDraft.trim();
    if (!trimmed) {
      setCookieError("Vui lòng dán chuỗi cookie smfc1:... sao chép từ extension.");
      return;
    }
    if (!isValidCookieCodeFormat(trimmed)) {
      setCookieError(
        'Chuỗi cookie không đúng định dạng. Hãy nhấn "Copy cookie tải video" trên extension.',
      );
      return;
    }

    setBusy(true);
    try {
      await saveCookieCode(trimmed);
      setCookieDraft("");
      setCookieVisible(false);
      showToast("Đã lưu cookie vào tài khoản.", "ok");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      setCookieError(formatClientError(err, "Không thể lưu chuỗi cookie này. Vui lòng thử lại."));
    } finally {
      setBusy(false);
    }
  };

  const handleClearCookie = async () => {
    if (busy) return;
    setBusy(true);
    setCookieError("");
    try {
      await clearCookieCode();
      setCookieDraft("");
      showToast("Đã xóa cookie khỏi tài khoản.", "info");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
        return;
      }
      setCookieError(formatClientError(err, "Không thể xóa cookie lúc này. Vui lòng thử lại."));
    } finally {
      setBusy(false);
    }
  };

  const savedCookieStatus =
    domains.length > 0
      ? `Đã lưu cookie cho tài khoản (${domains.join(", ")}).`
      : "Đã lưu chuỗi cookie cho tài khoản này.";

  return (
    <section id="settings-panel" className="card settings-panel">
      <div className="settings-header">
        <div>
          <h2>Cookie tải video</h2>
          <p className="section-subtitle">
            Tùy chọn. Dán chuỗi <code>smfc1:...</code> từ nút{" "}
            <strong>&quot;Copy cookie tải video&quot;</strong> trên extension để lưu theo tài khoản
            đăng nhập (mã hóa trên máy chủ).
          </p>
        </div>
      </div>
      <form className="field" onSubmit={(event) => void handleCookieSubmit(event)} noValidate>
        <label htmlFor="input-cookie-code" className="sr-only">
          Cookie tải video
        </label>
        <div className="inline-input-row">
          <input
            id="input-cookie-code"
            type={cookieVisible ? "text" : "password"}
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            placeholder="Dán chuỗi smfc1:... từ extension"
            value={cookieDraft}
            disabled={busy}
            onChange={(event) => {
              setCookieDraft(event.target.value);
              if (cookieError) setCookieError("");
            }}
          />
          <button
            type="button"
            className="btn btn-secondary"
            aria-label="Hiện hoặc ẩn cookie tải video"
            disabled={busy}
            onClick={() => setCookieVisible((prev) => !prev)}
          >
            {cookieVisible ? "Ẩn" : "Hiện"}
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? "Đang lưu..." : "Lưu cookie"}
          </button>
          {hasCookie && (
            <button
              type="button"
              className="btn btn-danger-ghost"
              disabled={busy}
              onClick={() => void handleClearCookie()}
            >
              Xóa cookie
            </button>
          )}
        </div>
        {cookieError && (
          <p className="inline-error" role="alert">
            {cookieError}
          </p>
        )}
        {loadingCookie && !hasCookie && (
          <p className="section-subtitle">Đang kiểm tra trạng thái cookie...</p>
        )}
        {hasCookie && <p className="settings-status">{savedCookieStatus}</p>}
      </form>
    </section>
  );
}
