import { useEffect } from "react";

import { AppShell } from "./components/AppShell";
import { t } from "./i18n";
import { ExecutionPage } from "./pages/ExecutionPage";
import { HomePage } from "./pages/HomePage";
import { LoginPage } from "./pages/LoginPage";
import { OpsPage } from "./pages/OpsPage";
import { StocksPage } from "./pages/StocksPage";
import { AUTHENTICATED_PATHS, ROUTES, RouterProvider, useRouter } from "./router";
import { AuthProvider, LocaleProvider, useAuth, useLocale } from "./state";

function AppRoutes() {
  const { location, navigate } = useRouter();
  const { status } = useAuth();
  const { locale } = useLocale();
  const path = location.pathname;

  useEffect(() => {
    if (status === "unauthenticated" && path !== ROUTES.login) {
      navigate(ROUTES.login, { replace: true });
      return;
    }
    if (status === "authenticated") {
      if (path === ROUTES.login || !AUTHENTICATED_PATHS.includes(path)) {
        navigate(ROUTES.etf11, { replace: true });
      }
    }
  }, [navigate, path, status]);

  if (status === "loading") {
    return (
      <div className="boot-screen" role="status">
        <span className="spinner" aria-hidden="true" />
        <span>{t(locale, "common.loading")}</span>
      </div>
    );
  }

  if (path === ROUTES.login) {
    if (status === "authenticated") {
      return null;
    }
    return <LoginPage />;
  }

  if (status !== "authenticated") {
    return (
      <div className="boot-screen" role="status">
        <span className="spinner" aria-hidden="true" />
        <span>{t(locale, "common.sessionExpired")}</span>
      </div>
    );
  }

  return (
    <AppShell>
      {path === ROUTES.etf11 && <HomePage />}
      {path === ROUTES.execution && <ExecutionPage />}
      {path === ROUTES.stocks && <StocksPage />}
      {path === ROUTES.ops && <OpsPage />}
    </AppShell>
  );
}

export function App() {
  return (
    <LocaleProvider>
      <AuthProvider>
        <RouterProvider>
          <AppRoutes />
        </RouterProvider>
      </AuthProvider>
    </LocaleProvider>
  );
}
