import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import { useAuth } from "../context/AuthContext.tsx";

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
  const { token, authAlert, settingsOpen, saveToken, handleAuthFailure, clearAuthFailure, setSettingsOpen } =
    useAuth();
  const [draft, setDraft] = useState(token);
  const [visible, setVisible] = useState(false);

  useEffect(() => {
    setDraft(token);
  }, [token]);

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
    </section>
  );
}
