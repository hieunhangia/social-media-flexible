import { createContext, useCallback, useContext, useState } from "react";
import type { ReactNode } from "react";

export interface CookieModalConfig {
  message: string;
  onSubmit: (cookieCode: string) => Promise<void>;
}

interface CookieModalContextValue {
  modalConfig: CookieModalConfig | null;
  openCookieModal: (config: CookieModalConfig) => void;
  closeCookieModal: () => void;
}

const CookieModalContext = createContext<CookieModalContextValue | null>(null);

export function CookieModalProvider({ children }: { children: ReactNode }) {
  const [modalConfig, setModalConfig] = useState<CookieModalConfig | null>(null);

  const openCookieModal = useCallback((config: CookieModalConfig) => {
    setModalConfig(config);
  }, []);

  const closeCookieModal = useCallback(() => {
    setModalConfig(null);
  }, []);

  return (
    <CookieModalContext.Provider value={{ modalConfig, openCookieModal, closeCookieModal }}>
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
