import { createContext, useCallback, useContext, useState } from "react";
import type { ReactNode } from "react";
import { getStoredToken, setStoredToken } from "../lib/auth-storage.ts";

interface AuthContextValue {
  token: string;
  authError: boolean;
  authAlert: string;
  settingsOpen: boolean;
  setSettingsOpen: (open: boolean) => void;
  toggleSettings: () => void;
  handleAuthFailure: (message?: string) => void;
  clearAuthFailure: () => void;
  saveToken: (rawToken: string) => string;
}

const AuthContext = createContext<AuthContextValue | null>(null);

export function AuthProvider({ children }: { children: ReactNode }) {
  const [token, setToken] = useState<string>(() => getStoredToken());
  const [authError, setAuthError] = useState(false);
  const [authAlert, setAuthAlert] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);

  const toggleSettings = useCallback(() => {
    setSettingsOpen((prev) => !prev);
  }, []);

  const handleAuthFailure = useCallback((message?: string) => {
    setAuthError(true);
    setAuthAlert(message || "Mã truy cập chưa đúng. Vui lòng kiểm tra và nhập lại.");
    setSettingsOpen(true);
  }, []);

  const clearAuthFailure = useCallback(() => {
    setAuthError(false);
    setAuthAlert("");
  }, []);

  const saveToken = useCallback((rawToken: string) => {
    const saved = setStoredToken(rawToken);
    setToken(saved);
    return saved;
  }, []);

  return (
    <AuthContext.Provider
      value={{
        token,
        authError,
        authAlert,
        settingsOpen,
        setSettingsOpen,
        toggleSettings,
        handleAuthFailure,
        clearAuthFailure,
        saveToken,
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
