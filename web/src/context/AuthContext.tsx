import { createContext, useCallback, useContext, useEffect, useState } from "react";
import type { ReactNode } from "react";
import { useLocation } from "wouter";
import { fetchAuthMe, logout } from "../lib/api.ts";
import { sanitizeReturnPath } from "../lib/job-merge.ts";
import type { AuthUser } from "../types/api.ts";

export type AuthStatus = "loading" | "authenticated" | "unauthenticated";

interface AuthContextValue {
  status: AuthStatus;
  user: AuthUser | null;
  settingsOpen: boolean;
  setSettingsOpen: (open: boolean) => void;
  toggleSettings: () => void;
  refreshAuth: () => Promise<AuthUser | null>;
  signOut: () => Promise<void>;
  handleAuthError: (statusCode: 401 | 403) => void;
}

const AuthContext = createContext<AuthContextValue | null>(null);

export function buildLoginRedirectUrl(currentPathWithSearch: string): string {
  const safe = sanitizeReturnPath(currentPathWithSearch);
  if (safe === "/") {
    return "/login";
  }
  return `/login?next=${encodeURIComponent(safe)}`;
}

export function AuthProvider({ children }: { children: ReactNode }) {
  const [, setLocation] = useLocation();
  const [status, setStatus] = useState<AuthStatus>("loading");
  const [user, setUser] = useState<AuthUser | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);

  const toggleSettings = useCallback(() => {
    setSettingsOpen((prev) => !prev);
  }, []);

  const refreshAuth = useCallback(async (): Promise<AuthUser | null> => {
    try {
      const res = await fetchAuthMe();
      if (res.authenticated && res.user) {
        setUser(res.user);
        setStatus("authenticated");
        return res.user;
      }
      setUser(null);
      setStatus("unauthenticated");
      setSettingsOpen(false);
      if (res.access_denied) {
        setLocation("/login?error=access_denied", { replace: true });
      }
      return null;
    } catch {
      setUser(null);
      setStatus("unauthenticated");
      setSettingsOpen(false);
      return null;
    }
  }, [setLocation]);

  useEffect(() => {
    void refreshAuth();
  }, [refreshAuth]);

  const handleAuthError = useCallback(
    (statusCode: 401 | 403) => {
      setUser(null);
      setStatus("unauthenticated");
      setSettingsOpen(false);
      if (statusCode === 403) {
        setLocation("/login?error=access_denied", { replace: true });
        return;
      }
      const next = `${window.location.pathname}${window.location.search}`;
      setLocation(buildLoginRedirectUrl(next), { replace: true });
    },
    [setLocation],
  );

  const signOut = useCallback(async () => {
    try {
      await logout();
    } catch {
      // Clear local client state even if network logout failed.
    }
    setUser(null);
    setStatus("unauthenticated");
    setSettingsOpen(false);
    setLocation("/login", { replace: true });
  }, [setLocation]);

  return (
    <AuthContext.Provider
      value={{
        status,
        user,
        settingsOpen,
        setSettingsOpen,
        toggleSettings,
        refreshAuth,
        signOut,
        handleAuthError,
      }}
    >
      {children}
    </AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) {
    throw new Error("useAuth must be used within AuthProvider");
  }
  return ctx;
}
