import { useEffect, useMemo } from "react";
import { useLocation, useSearch } from "wouter";
import { BrandIcon, GoogleIcon } from "../components/Icons.tsx";
import { useAuth } from "../context/AuthContext.tsx";
import { sanitizeReturnPath } from "../lib/job-merge.ts";

export function LoginPage() {
  const { status } = useAuth();
  const [, setLocation] = useLocation();
  const search = useSearch();

  const { errorCode, nextPath } = useMemo(() => {
    // Read raw window.location.search (keyed on wouter's `search` for reactivity)
    // because wouter's sanitizeSearch decodes nested percent-encoded URLs.
    const params = new URLSearchParams(window.location.search || search);
    return {
      errorCode: (params.get("error") ?? "").trim(),
      nextPath: sanitizeReturnPath(params.get("next")),
    };
  }, [search]);

  useEffect(() => {
    if (status === "authenticated" && errorCode !== "access_denied") {
      setLocation(nextPath, { replace: true });
    }
  }, [errorCode, nextPath, setLocation, status]);

  const loginHref =
    nextPath === "/"
      ? "/api/auth/google/login"
      : `/api/auth/google/login?next=${encodeURIComponent(nextPath)}`;

  return (
    <div className="login-page">
      <div className="card login-card">
        <div className="login-brand">
          <span className="brand-mark" aria-hidden="true">
            <BrandIcon />
          </span>
          <h1>Tải Media</h1>
        </div>

        {errorCode === "access_denied" && (
          <p className="inline-error login-error" role="alert">
            Không có quyền truy cập.
          </p>
        )}

        {errorCode === "auth_failed" && (
          <p className="inline-error login-error" role="alert">
            Đăng nhập thất bại. Vui lòng thử lại.
          </p>
        )}

        <a href={loginHref} className="btn btn-google">
          <GoogleIcon />
          <span>Đăng nhập với Google</span>
        </a>
      </div>
    </div>
  );
}
