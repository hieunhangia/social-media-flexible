import { createContext, useCallback, useContext, useEffect, useState } from "react";
import type { ReactNode } from "react";
import {
  ApiError,
  deleteAccountCookie,
  fetchAccountCookie,
  saveAccountCookie,
} from "../lib/api.ts";
import { useAuth } from "./AuthContext.tsx";

export interface CookieModalConfig {
  message: string;
  onSubmit: (cookieCode: string) => Promise<void>;
}

interface CookieModalContextValue {
  hasCookie: boolean;
  domains: string[];
  updatedAtMs: number | null;
  loadingCookie: boolean;
  refreshCookieStatus: () => Promise<void>;
  saveCookieCode: (rawCode: string) => Promise<string[]>;
  clearCookieCode: () => Promise<void>;
  modalConfig: CookieModalConfig | null;
  openCookieModal: (config: CookieModalConfig) => void;
  closeCookieModal: () => void;
}

const CookieModalContext = createContext<CookieModalContextValue | null>(null);

export function CookieModalProvider({ children }: { children: ReactNode }) {
  const { user, handleAuthError } = useAuth();
  const userId = user?.id ?? null;

  const [hasCookie, setHasCookie] = useState(false);
  const [domains, setDomains] = useState<string[]>([]);
  const [updatedAtMs, setUpdatedAtMs] = useState<number | null>(null);
  const [loadingCookie, setLoadingCookie] = useState(false);
  const [modalConfig, setModalConfig] = useState<CookieModalConfig | null>(null);

  const refreshCookieStatus = useCallback(async () => {
    if (!userId) {
      setHasCookie(false);
      setDomains([]);
      setUpdatedAtMs(null);
      return;
    }
    setLoadingCookie(true);
    try {
      const status = await fetchAccountCookie();
      setHasCookie(Boolean(status.has_cookie));
      setDomains(Array.isArray(status.domains) ? status.domains : []);
      setUpdatedAtMs(status.updated_at_ms ?? null);
    } catch (err) {
      if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
        handleAuthError(err.status);
      }
    } finally {
      setLoadingCookie(false);
    }
  }, [handleAuthError, userId]);

  useEffect(() => {
    if (!userId) {
      setHasCookie(false);
      setDomains([]);
      setUpdatedAtMs(null);
      setModalConfig(null);
      return;
    }
    void refreshCookieStatus();
  }, [refreshCookieStatus, userId]);

  const saveCookieCode = useCallback(
    async (rawCode: string): Promise<string[]> => {
      const saved = await saveAccountCookie(rawCode);
      const nextDomains = Array.isArray(saved.domains) ? saved.domains : [];
      setHasCookie(Boolean(saved.has_cookie));
      setDomains(nextDomains);
      setUpdatedAtMs(saved.updated_at_ms ?? null);
      return nextDomains;
    },
    [],
  );

  const clearCookieCode = useCallback(async (): Promise<void> => {
    const res = await deleteAccountCookie();
    setHasCookie(Boolean(res.has_cookie));
    setDomains([]);
    setUpdatedAtMs(null);
  }, []);

  const openCookieModal = useCallback((config: CookieModalConfig) => {
    setModalConfig(config);
  }, []);

  const closeCookieModal = useCallback(() => {
    setModalConfig(null);
  }, []);

  return (
    <CookieModalContext.Provider
      value={{
        hasCookie,
        domains,
        updatedAtMs,
        loadingCookie,
        refreshCookieStatus,
        saveCookieCode,
        clearCookieCode,
        modalConfig,
        openCookieModal,
        closeCookieModal,
      }}
    >
      {children}
    </CookieModalContext.Provider>
  );
}

export function useCookieModal(): CookieModalContextValue {
  const ctx = useContext(CookieModalContext);
  if (!ctx) {
    throw new Error("useCookieModal must be used within CookieModalProvider");
  }
  return ctx;
}
