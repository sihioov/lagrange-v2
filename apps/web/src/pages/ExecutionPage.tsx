import { useState } from "react";

import { LiveJournalPanel } from "../components/LiveJournalPanel";
import { Tabs } from "../components/ui";
import { VtsPanel } from "../components/VtsPanel";
import { t } from "../i18n";
import { useLocale } from "../state";

type ExecutionTab = "vts" | "journal";

export function ExecutionPage() {
  const { locale } = useLocale();
  const [tab, setTab] = useState<ExecutionTab>("vts");

  return (
    <div className="page stack-lg">
      <header className="page-header">
        <div>
          <h1>{t(locale, "execution.title")}</h1>
          <p className="muted">{t(locale, "execution.subtitle")}</p>
        </div>
      </header>

      <div className="tabs-row">
        <Tabs<ExecutionTab>
          ariaLabel={t(locale, "execution.title")}
          active={tab}
          onChange={setTab}
          items={[
            { id: "vts", label: t(locale, "execution.tab.vts") },
            { id: "journal", label: t(locale, "execution.tab.journal") },
          ]}
        />
      </div>

      {tab === "vts" ? <VtsPanel /> : <LiveJournalPanel />}
    </div>
  );
}
