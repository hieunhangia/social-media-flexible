import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";
import { Link, useLocation } from "wouter";
import { Badge } from "../components/Badge.tsx";
import { Header } from "../components/Header.tsx";
import { buildLoginRedirectUrl, useAuth } from "../context/AuthContext.tsx";
import { useToast } from "../context/ToastContext.tsx";
import {
  ApiError,
  addAdminWhitelistEmail,
  deleteAdminWhitelistEmail,
  fetchAdminWhitelist,
} from "../lib/api.ts";
import { formatClientError, formatRelativeTime } from "../lib/format.ts";
import type { WhitelistEntry } from "../types/api.ts";

export function AdminWhitelistPage() {
  const { status, user, handleAuthError } = useAuth();
  const [, setLocation] = useLocation();
  const { showToast } = useToast();

  const [entries, setEntries] = useState<WhitelistEntry[]>([]);
  const [adminEmails, setAdminEmails] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [forbidden, setForbidden] = useState(false);
  const [emailInput, setEmailInput] = useState("");
  const [formError, setFormError] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [deletingIds, setDeletingIds] = useState<ReadonlySet<string>>(() => new Set());

  useEffect(() => {
    if (status === "unauthenticated") {
      setLocation(buildLoginRedirectUrl("/admin/white-list-email"), { replace: true });
    }
  }, [setLocation, status]);

  const loadWhitelist = useCallback(async () => {
    if (status !== "authenticated" || !user?.is_admin) {
      setLoading(false);
      return;
    }
    setLoading(true);
    setForbidden(false);
    try {
      const res = await fetchAdminWhitelist();
      setEntries(Array.isArray(res.entries) ? res.entries : []);
      setAdminEmails(Array.isArray(res.admin_emails) ? res.admin_emails : []);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleAuthError(401);
        return;
      }
      if (err instanceof ApiError && err.status === 403) {
        setForbidden(true);
        return;
      }
      showToast(
        formatClientError(err, "Không thể tải danh sách email. Vui lòng thử lại."),
        "err",
      );
    } finally {
      setLoading(false);
    }
  }, [handleAuthError, showToast, status, user?.is_admin]);

  useEffect(() => {
    void loadWhitelist();
  }, [loadWhitelist]);

  const handleAddEmail = async (event: FormEvent) => {
    event.preventDefault();
    if (submitting) return;
    setFormError("");

    const trimmed = emailInput.trim().toLowerCase();
    if (!trimmed || !trimmed.includes("@")) {
      setFormError("Địa chỉ email không hợp lệ.");
      return;
    }

    setSubmitting(true);
    try {
      const created = await addAdminWhitelistEmail(trimmed);
      setEntries((prev) => [created, ...prev]);
      setEmailInput("");
      showToast("Đã thêm email vào danh sách.", "ok");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        if (err.status === 403) {
          setForbidden(true);
        } else {
          handleAuthError(401);
        }
        return;
      }
      setFormError(formatClientError(err, "Không thể thêm email. Vui lòng thử lại."));
    } finally {
      setSubmitting(false);
    }
  };

  const handleDeleteEmail = async (entry: WhitelistEntry) => {
    if (deletingIds.has(entry.id)) return;
    setDeletingIds((prev) => new Set(prev).add(entry.id));
    try {
      await deleteAdminWhitelistEmail(entry.id);
      setEntries((prev) => prev.filter((item) => item.id !== entry.id));
      showToast("Đã xóa email khỏi danh sách.", "info");
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        if (err.status === 403) {
          setForbidden(true);
        } else {
          handleAuthError(401);
        }
        return;
      }
      showToast(formatClientError(err, "Không thể xóa email. Vui lòng thử lại."), "err");
    } finally {
      setDeletingIds((prev) => {
        const next = new Set(prev);
        next.delete(entry.id);
        return next;
      });
    }
  };

  if (status === "loading" || status === "unauthenticated") {
    return (
      <div className="container">
        <div className="empty-state">Đang kiểm tra đăng nhập...</div>
      </div>
    );
  }

  if (!user?.is_admin || forbidden) {
    return (
      <div className="container">
        <Header showSettings={false} />
        <section className="card">
          <p className="inline-error" role="alert">
            Không có quyền truy cập.
          </p>
          <div className="admin-back-row">
            <Link href="/" className="btn btn-secondary btn-sm">
              Quay lại trang chủ
            </Link>
          </div>
        </section>
      </div>
    );
  }

  return (
    <div className="container">
      <Header showSettings={false} />

      <section className="card" aria-labelledby="whitelist-heading">
        <div className="section-heading-row">
          <div>
            <h1 id="whitelist-heading">Whitelist Email</h1>
            <p className="section-subtitle">Quản lý các địa chỉ email Google được phép sử dụng.</p>
          </div>
          <Link href="/" className="btn btn-secondary btn-sm">
            Trang chủ
          </Link>
        </div>

        <form className="whitelist-form" onSubmit={(event) => void handleAddEmail(event)} noValidate>
          <label htmlFor="whitelist-email-input" className="sr-only">
            Địa chỉ email
          </label>
          <div className="inline-input-row">
            <input
              id="whitelist-email-input"
              type="email"
              required
              autoComplete="off"
              placeholder="name@example.com"
              value={emailInput}
              disabled={submitting}
              onChange={(event) => {
                setEmailInput(event.target.value);
                if (formError) setFormError("");
              }}
            />
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "Đang thêm..." : "Thêm email"}
            </button>
          </div>
          {formError && (
            <p className="inline-error" role="alert">
              {formError}
            </p>
          )}
        </form>

        {adminEmails.length > 0 && (
          <div className="admin-emails-box">
            <div className="admin-emails-title">Quản trị viên (ADMIN_EMAILS)</div>
            <div className="admin-emails-list">
              {adminEmails.map((email) => (
                <Badge key={email} className="ok">
                  {email}
                </Badge>
              ))}
            </div>
          </div>
        )}

        <div className="whitelist-section">
          <h2>Email được phép ({entries.length})</h2>

          {loading ? (
            <div className="empty-state">Đang tải danh sách...</div>
          ) : entries.length === 0 ? (
            <div className="empty-state">Chưa có email nào trong whitelist.</div>
          ) : (
            <ul className="whitelist-list">
              {entries.map((entry) => (
                <li key={entry.id} className="whitelist-row">
                  <div className="whitelist-info">
                    <span className="whitelist-email">{entry.email}</span>
                    <span className="whitelist-meta">
                      {entry.added_by_email ? `Thêm bởi ${entry.added_by_email}` : "Đã thêm"}
                      {entry.created_at_ms > 0
                        ? ` · ${formatRelativeTime(entry.created_at_ms)}`
                        : ""}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="btn btn-danger-ghost btn-sm"
                    disabled={deletingIds.has(entry.id)}
                    onClick={() => void handleDeleteEmail(entry)}
                  >
                    Xóa
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </section>
    </div>
  );
}
