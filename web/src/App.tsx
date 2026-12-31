import { Redirect, Route, Switch } from "wouter";
import { CookieModal } from "./components/CookieModal.tsx";
import { ToastViewport } from "./components/ToastViewport.tsx";
import { AuthProvider } from "./context/AuthContext.tsx";
import { CookieModalProvider } from "./context/CookieModalContext.tsx";
import { ToastProvider } from "./context/ToastContext.tsx";
import { CapturePage } from "./pages/CapturePage.tsx";
import { HomePage } from "./pages/HomePage.tsx";

export function App() {
  return (
    <ToastProvider>
      <AuthProvider>
        <CookieModalProvider>
          <Switch>
            <Route path="/" component={HomePage} />
            <Route path="/capture" component={CapturePage} />
            <Route>{() => <Redirect to="/" />}</Route>
          </Switch>
          <CookieModal />
          <ToastViewport />
        </CookieModalProvider>
      </AuthProvider>
    </ToastProvider>
  );
}
