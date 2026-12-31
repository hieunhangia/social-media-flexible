import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import { useAuth } from "../context/AuthContext.tsx";
import { useCookieModal } from "../context/CookieModalContext.tsx";
import { useToast } from "../context/ToastContext.tsx";
import {
  decodeCookieCodeSummary,
  isValidCookieCodeFormat,
} from "../lib/cookie-storage.ts";

export interface TokenPanelProps {
  subtitle?: string;
  onTokenSaved?: (savedToken: string) => Promise<void> | void;
  inputRef?: React.RefObject<HTMLInputElement | null>;
}

export function TokenPanel({
  subtitle = "Nhập một lần để lưu trên trình duyệt này.",
  onTokenSaved,
  inputRef,
}: TokenPanelProps) {
  const {
    token,
    authAlert,
    settingsOpen,
    saveToken,
    handleAuthFailure,
    clearAuthFailure,
    setSettingsOpen,
  } = useAuth();
  const { cookieCode, saveCookieCode, clearCookieCode } = useCookieModal();
  const { showToast } = useToast();

  const [draft, setDraft] = useState(token);
  const [visible, setVisible] = useState(false);

  const [cookieDraft, setCookieDraft] = useState(cookieCode);
  const [cookieVisible, setCookieVisible] = useState(false);
  const [cookieError, setCookieError] = useState("");

  useEffect(() => {
    setDraft(token);
  }, [token]);

  useEffect(() => {
    setCookieDraft(cookieCode);
    setCookieError("");
  }, [cookieCode]);

  if (!settingsOpen) {
    return null;
  }

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    const saved = saveToken(draft);
    setDraft(saved);
    if (!saved) {
      handleAuthFailure("Vui lòng nhập mã truy cập để bắt đầu.");
      return;
    }
    clearAuthFailure();
    if (onTokenSaved) {
      await onTokenSaved(saved);
    } else {
      setSettingsOpen(false);
    }
  };

  const handleCookieSubmit = (event: FormEvent) => {
    event.preventDefault();
    setCookieError("");
    const trimmed = cookieDraft.trim();
    if (!trimmed) {
      clearCookieCode();
      setCookieDraft("");
      showToast("Đã xóa cookie khỏi trình duyệt.", "info");
      return;
    }
    if (!isValidCookieCodeFormat(trimmed)) {
      setCookieError(
        'Chuỗi cookie không đúng định dạng. Hãy nhấn "Copy cookie tải video" trên extension.',
      );
      return;
    }
    const saved = saveCookieCode(trimmed);
    setCookieDraft(saved);
    showToast("Đã lưu cookie trên trình duyệt.", "ok");
  };

  const handleClearCookie = () => {
    clearCookieCode();
    setCookieDraft("");
    setCookieError("");
    showToast("Đã xóa cookie khỏi trình duyệt.", "info");
  };

  const cookieSummary = cookieCode ? decodeCookieCodeSummary(cookieCode) : null;
  const savedCookieStatus = cookieSummary
    ? cookieSummary.domains.length > 0
      ? `Đã lưu cookie trên trình duyệt (${cookieSummary.domains.join(", ")} — ${cookieSummary.count} cookie).`
      : `Đã lưu cookie trên trình duyệt (${cookieSummary.count} cookie).`
    : "Đã lưu chuỗi cookie trên trình duyệt này.";

  return (
    <section id="settings-panel" className="card settings-panel">
      <div className="settings-header">
        <div>
          <h2>Mã truy cập</h2>
          <p className="section-subtitle">{subtitle}</p>
        </div>
        {authAlert && (
          <p className="inline-error" role="alert">
            {authAlert}
          </p>
        )}
      </div>
      <form className="field" onSubmit={(event) => void handleSubmit(event)} noValidate>
        <label htmlFor="input-token" className="sr-only">
          Mã truy cập
        </label>
        <div className="token-row">
          <input
            ref={inputRef}
            id="input-token"
            type={visible ? "text" : "password"}
            autoComplete="off"
            spellCheck={false}
            placeholder="Nhập mã truy cập của bạn"
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
          />
          <button
            type="button"
            className="btn btn-secondary"
            aria-label="Hiện hoặc ẩn mã truy cập"
            onClick={() => setVisible((prev) => !prev)}
          >
            {visible ? "Ẩn" : "Hiện"}
          </button>
          <button type="submit" className="btn btn-primary">
            Lưu
          </button>
        </div>
      </form>

      <div className="settings-divider" />

      <div className="settings-header">
        <div>
          <h2>Cookie tải video</h2>
          <p className="section-subtitle">
            Tùy chọn. Dán chuỗi <code>smfc1:...</code> từ nút{" "}
            <strong>&quot;Copy cookie tải video&quot;</strong> trên extension để lưu lâu dài trên
            trình duyệt này (không lưu trên máy chủ).
          </p>
        </div>
      </div>
      <form className="field" onSubmit={handleCookieSubmit} noValidate>
        <label htmlFor="input-cookie-code" className="sr-only">
          Cookie tải video
        </label>
        <div className="token-row">
          <input
            id="input-cookie-code"
            type={cookieVisible ? "text" : "password"}
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            placeholder="Dán chuỗi smfc1:... từ extension"
            value={cookieDraft}
            onChange={(event) => {
              setCookieDraft(event.target.value);
              if (cookieError) setCookieError("");
            }}
          />
          <button
            type="button"
            className="btn btn-secondary"
            aria-label="Hiện hoặc ẩn cookie tải video"
            onClick={() => setCookieVisible((prev) => !prev)}
          >
            {cookieVisible ? "Ẩn" : "Hiện"}
          </button>
          <button type="submit" className="btn btn-primary">
            Lưu cookie
          </button>
          {cookieCode && (
            <button type="button" className="btn btn-danger-ghost" onClick={handleClearCookie}>
              Xóa cookie
            </button>
          )}
        </div>
        {cookieError && (
          <p className="inline-error" role="alert">
            {cookieError}
          </p>
        )}
        {cookieCode && <p className="settings-status">{savedCookieStatus}</p>}
      </form>
    </section>
  );
}
