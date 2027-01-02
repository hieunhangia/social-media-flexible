import { useEffect, useRef, useState } from "react";
import { Link } from "wouter";
import { useAuth } from "../context/AuthContext.tsx";
import type { ConnectionState } from "../hooks/useJobsRealtime.ts";
import {
  BrandIcon,
  ChevronDownIcon,
  LogOutIcon,
  SettingsIcon,
  ShieldIcon,
} from "./Icons.tsx";

export interface HeaderProps {
  connectionState?: ConnectionState;
  showSettings?: boolean;
}

const CONNECTION_META: Record<ConnectionState, { text: string; className: string }> = {
  connecting: { text: "Đang kết nối", className: "warn" },
  ready: { text: "Sẵn sàng", className: "ok" },
  error: { text: "Mất kết nối", className: "err" },
};

export function Header({ connectionState, showSettings = true }: HeaderProps) {
  const { user, settingsOpen, toggleSettings, signOut } = useAuth();
  const statusMeta = connectionState ? CONNECTION_META[connectionState] : null;
  const [adminMenuOpen, setAdminMenuOpen] = useState(false);
  const adminMenuRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!adminMenuOpen) return;
    const handlePointerDown = (event: MouseEvent) => {
      if (adminMenuRef.current && !adminMenuRef.current.contains(event.target as Node)) {
        setAdminMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setAdminMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [adminMenuOpen]);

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
          <span className={`status-pill ${statusMeta.className}`} aria-live="polite">
            <span className="status-dot" aria-hidden="true" />
            <span className="status-text">{statusMeta.text}</span>
          </span>
        )}

        {user?.is_admin && (
          <div className="admin-menu-wrap" ref={adminMenuRef}>
            <button
              type="button"
              className="btn btn-ghost btn-sm"
              aria-expanded={adminMenuOpen}
              aria-haspopup="menu"
              onClick={() => setAdminMenuOpen((prev) => !prev)}
            >
              <ShieldIcon />
              <span>Quản lý</span>
              <ChevronDownIcon />
            </button>
            {adminMenuOpen && (
              <div className="admin-dropdown" role="menu" aria-label="Quản lý hệ thống">
                <Link
                  href="/admin/white-list-email"
                  className="admin-dropdown-item"
                  role="menuitem"
                  onClick={() => setAdminMenuOpen(false)}
                >
                  Whitelist Email
                </Link>
              </div>
            )}
          </div>
        )}

        {showSettings && user && (
          <button
            type="button"
            className="btn btn-ghost btn-sm"
            aria-expanded={settingsOpen}
            aria-controls="settings-panel"
            onClick={toggleSettings}
          >
            <SettingsIcon />
            <span>Cài đặt</span>
          </button>
        )}

        {user && (
          <>
            <span className="user-chip" title={user.email}>
              {user.avatar_url && (
                <img
                  src={user.avatar_url}
                  alt=""
                  className="user-avatar"
                  referrerPolicy="no-referrer"
                />
              )}
              <span className="user-email">{user.email}</span>
            </span>
            <button
              type="button"
              className="btn btn-ghost btn-sm"
              onClick={() => void signOut()}
            >
              <LogOutIcon />
              <span>Đăng xuất</span>
            </button>
          </>
        )}
      </div>
    </header>
  );
}
