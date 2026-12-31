import { useEffect, useRef, useState } from "react";
import type { FormEvent, MouseEvent } from "react";
import { useAuth } from "../context/AuthContext.tsx";
import { useCookieModal } from "../context/CookieModalContext.tsx";
import { ApiError } from "../lib/api.ts";
import { isValidCookieCodeFormat } from "../lib/cookie-storage.ts";
import { formatClientError } from "../lib/format.ts";

export function CookieModal() {
  const { cookieCode: savedCookieCode, saveCookieCode, modalConfig, closeCookieModal } =
    useCookieModal();
  const { handleAuthFailure } = useAuth();
  const [cookieCode, setCookieCode] = useState("");
  const [visible, setVisible] = useState(false);
  const [error, setError] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!modalConfig) {
      return;
    }
    setCookieCode("");
    setVisible(false);
    setError("");
    setSubmitting(false);
    const timer = window.setTimeout(() => {
      inputRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [modalConfig]);

  useEffect(() => {
    if (!modalConfig) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        closeCookieModal();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [modalConfig, closeCookieModal]);

  if (!modalConfig) {
    return null;
  }

  const handleBackdropClick = (event: MouseEvent<HTMLDivElement>) => {
    if (event.target === event.currentTarget && !submitting) {
      closeCookieModal();
    }
  };

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;
    setError("");

    const trimmed = cookieCode.trim();
    if (!trimmed) {
      setError("Vui lòng dán chuỗi cookie smfc1:... sao chép từ extension.");
      inputRef.current?.focus();
      return;
    }
    if (!isValidCookieCodeFormat(trimmed)) {
      setError('Chuỗi cookie không đúng định dạng. Hãy nhấn "Copy cookie tải video" trên extension.');
      inputRef.current?.focus();
      return;
    }

    setSubmitting(true);
    try {
      await modalConfig.onSubmit(trimmed);
      saveCookieCode(trimmed);
      closeCookieModal();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        closeCookieModal();
        handleAuthFailure(formatClientError(err));
        return;
      }
      setError(formatClientError(err, "Không thể sử dụng chuỗi cookie này. Vui lòng thử lại."));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={handleBackdropClick}>
      <div
        className="modal-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="cookie-modal-title"
        aria-describedby="cookie-modal-message"
      >
        <div className="modal-header">
          <h2 id="cookie-modal-title">Video này cần đăng nhập</h2>
          <button
            type="button"
            className="btn btn-ghost btn-sm"
            aria-label="Đóng hộp thoại"
            disabled={submitting}
            onClick={closeCookieModal}
          >
            ✕
          </button>
        </div>
        <p id="cookie-modal-message" className="modal-message">
          {modalConfig.message || "Nội dung này yêu cầu đăng nhập để tiếp tục tải."}
        </p>
        <p className="modal-hint">
          Mở extension trên trình duyệt, nhấn <strong>Copy cookie tải video</strong> rồi dán chuỗi{" "}
          <code>smfc1:...</code> vào ô bên dưới. Cookie sẽ được lưu lâu dài trên trình duyệt này
          (không lưu trên máy chủ) để dùng cho các lần tải sau.
        </p>
        {savedCookieCode && (
          <p className="modal-hint">
            Cookie đang lưu trên trình duyệt có thể đã hết hạn hoặc thiếu tên miền này. Dán chuỗi{" "}
            <code>smfc1:...</code> mới để cập nhật.
          </p>
        )}
        <form className="modal-form" onSubmit={(event) => void handleSubmit(event)} noValidate>
          <label htmlFor="cookie-modal-input" className="sr-only">
            Chuỗi cookie từ extension
          </label>
          <div className="token-row">
            <input
              ref={inputRef}
              id="cookie-modal-input"
              type={visible ? "text" : "password"}
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              placeholder="Dán chuỗi smfc1:... từ extension"
              value={cookieCode}
              onChange={(event) => setCookieCode(event.target.value)}
            />
            <button
              type="button"
              className="btn btn-secondary"
              aria-label="Hiện hoặc ẩn chuỗi cookie"
              onClick={() => setVisible((prev) => !prev)}
            >
              {visible ? "Ẩn" : "Hiện"}
            </button>
          </div>
          {error && (
            <p className="inline-error" role="alert">
              {error}
            </p>
          )}
          <div className="modal-actions">
            <button
              type="button"
              className="btn btn-ghost"
              disabled={submitting}
              onClick={closeCookieModal}
            >
              Hủy
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "Đang xử lý..." : "Tiếp tục"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
