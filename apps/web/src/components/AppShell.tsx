import type { ReactNode } from "react";
import {
  ArrowsLeftRight,
  ChartLineUp,
  Gear,
  MagnifyingGlass,
  Translate,
  type Icon,
} from "@phosphor-icons/react";

import { t, type MessageKey } from "../i18n";
import { Link, ROUTES, useRouter } from "../router";
import { useLocale } from "../state";

const NAV_ITEMS: readonly { to: string; labelKey: MessageKey; icon: Icon }[] = [
  { to: ROUTES.etf11, labelKey: "nav.etf11", icon: ChartLineUp },
  { to: ROUTES.execution, labelKey: "nav.execution", icon: ArrowsLeftRight },
  { to: ROUTES.stocks, labelKey: "nav.stocks", icon: MagnifyingGlass },
  { to: ROUTES.ops, labelKey: "nav.ops", icon: Gear },
];

function BrandMark() {
  return (
    <svg className="brand-mark" viewBox="0 0 32 32" aria-hidden="true">
      <circle cx="9" cy="16" r="6" fill="currentColor" opacity="0.9" />
      <circle cx="23" cy="10" r="3" fill="currentColor" opacity="0.55" />
      <circle cx="20" cy="21" r="2.2" fill="#f2b45c" />
      <path
        d="M9 16 L23 10 L20 21 Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1"
        opacity="0.35"
      />
    </svg>
  );
}

export function AppShell({ children }: { children: ReactNode }) {
  const { locale, toggleLocale } = useLocale();
  const { location } = useRouter();

  return (
    <div className="app-shell">
      <header className="app-header">
        <div className="app-header-inner">
          <Link to={ROUTES.etf11} className="brand">
            <BrandMark />
            <span className="brand-text">
              <span className="brand-name">{t(locale, "app.name")}</span>
              <span className="brand-tagline">{t(locale, "app.tagline")}</span>
            </span>
          </Link>
          <nav className="top-nav" aria-label={t(locale, "nav.label")}>
            {NAV_ITEMS.map((item) => {
              const IconComponent = item.icon;
              const active = location.pathname === item.to;
              return (
                <Link
                  key={item.to}
                  to={item.to}
                  className={active ? "nav-link is-active" : "nav-link"}
                  aria-current={active ? "page" : undefined}
                >
                  <IconComponent size={17} weight={active ? "bold" : "regular"} aria-hidden="true" />
                  <span>{t(locale, item.labelKey)}</span>
                </Link>
              );
            })}
          </nav>
          <div className="header-tools">
            <button
              type="button"
              className="btn btn-ghost btn-sm locale-toggle"
              onClick={toggleLocale}
              aria-label={t(locale, "locale.label")}
            >
              <Translate size={16} aria-hidden="true" />
              <span>{t(locale, "locale.switch")}</span>
            </button>
          </div>
        </div>
      </header>
      <main id="main-content" className="main-content">
        {children}
      </main>
    </div>
  );
}
