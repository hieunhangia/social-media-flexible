import { createContext, useCallback, useContext, useEffect, useState } from "react";
import type { ReactNode } from "react";
import {
  COOKIE_STORAGE_KEY,
  clearStoredCookieCode,
  getStoredCookieCode,
  setStoredCookieCode,
} from "../lib/cookie-storage.ts";

export interface CookieModalConfig {
  message: string;
  onSubmit: (cookieCode: string) => Promise<void>;
}

interface CookieModalContextValue {
  cookieCode: string;
  saveCookieCode: (rawCode: string) => string;
  clearCookieCode: () => void;
  modalConfig: CookieModalConfig | null;
  openCookieModal: (config: CookieModalConfig) => void;
  closeCookieModal: () => void;
}

const CookieModalContext = createContext<CookieModalContextValue | null>(null);

export function CookieModalProvider({ children }: { children: ReactNode }) {
  const [cookieCode, setCookieCode] = useState<string>(() => getStoredCookieCode());
  const [modalConfig, setModalConfig] = useState<CookieModalConfig | null>(null);

  useEffect(() => {
    const handleStorage = (event: StorageEvent) => {
      if (event.key === COOKIE_STORAGE_KEY || event.key === null) {
        setCookieCode(getStoredCookieCode());
      }
    };
    window.addEventListener("storage", handleStorage);
    return () => window.removeEventListener("storage", handleStorage);
  }, []);

  const saveCookieCode = useCallback((rawCode: string) => {
    const saved = setStoredCookieCode(rawCode);
    setCookieCode(saved);
    return saved;
  }, []);

  const clearCookieCode = useCallback(() => {
    clearStoredCookieCode();
    setCookieCode("");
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
        cookieCode,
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
