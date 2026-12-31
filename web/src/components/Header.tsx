import { Link } from "wouter";
import { useAuth } from "../context/AuthContext.tsx";
import type { ConnectionState } from "../hooks/useJobsRealtime.ts";
import { BrandIcon, KeyIcon } from "./Icons.tsx";

export interface HeaderProps {
  connectionState?: ConnectionState;
  showBackLink?: boolean;
}

const CONNECTION_META: Record<ConnectionState, { text: string; className: string }> = {
  connecting: { text: "Đang kết nối", className: "warn" },
  ready: { text: "Sẵn sàng", className: "ok" },
  error: { text: "Mất kết nối", className: "err" },
  auth_required: { text: "Cần mã truy cập", className: "err" },
};

export function Header({ connectionState, showBackLink = false }: HeaderProps) {
  const { settingsOpen, toggleSettings } = useAuth();
  const statusMeta = connectionState ? CONNECTION_META[connectionState] : null;

  return (
    <header className="header">
      <Link href="/" className="brand" aria-label="Tải Media — Trang chủ">
        <span className="brand-mark" aria-hidden="true">
          <BrandIcon />
        </span>
        <span className="brand-name">Tải Media</span>
      </Link>

      <div className="header-actions">
        {statusMeta && (
          <span
            className={`status-pill ${statusMeta.className}`}
            aria-live="polite"
          >
            <span className="status-dot" aria-hidden="true" />
            <span className="status-text">{statusMeta.text}</span>
          </span>
        )}
        <button
          type="button"
          className="btn btn-ghost btn-sm"
          aria-expanded={settingsOpen}
          aria-controls="settings-panel"
          onClick={toggleSettings}
        >
          <KeyIcon />
          <span>Mã truy cập</span>
        </button>
        {showBackLink && (
          <Link href="/" className="btn btn-secondary btn-sm">
            ← Quay lại
          </Link>
        )}
      </div>
    </header>
  );
}
