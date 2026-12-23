import { ArrowClockwise } from "@phosphor-icons/react";

import type { OpsStatus } from "../api/client";
import { formatDate } from "../format";
import { t } from "../i18n";
import { useLocale } from "../state";
import { Badge } from "./ui";

export function FreshnessStrip({
  ops,
  loading,
  error,
  onRefresh,
  vtsKillSwitch,
}: {
  ops: OpsStatus | null;
  loading: boolean;
  error: string | null;
  onRefresh?: () => void;
  vtsKillSwitch?: boolean | null;
}) {
  const { locale } = useLocale();

  const backupTone =
    ops?.backup_status === "SUCCEEDED"
      ? "success"
      : ops?.backup_status === "FAILED"
        ? "danger"
        : "neutral";
  const backupText =
    ops?.backup_status === "SUCCEEDED"
      ? t(locale, "freshness.pass")
      : ops?.backup_status === "FAILED"
        ? t(locale, "freshness.fail")
        : ops?.backup_status ?? t(locale, "freshness.unknown");

  const effectiveKillSwitch =
    vtsKillSwitch ?? ops?.vts_kill_switch ?? null;
  const killTone =
    effectiveKillSwitch === true
      ? "warning"
      : effectiveKillSwitch === false
        ? "success"
        : "neutral";
  const killText =
    effectiveKillSwitch === true
      ? t(locale, "freshness.on")
      : effectiveKillSwitch === false
        ? t(locale, "freshness.off")
        : t(locale, "freshness.unknown");

  return (
    <section className="freshness-strip" aria-label={t(locale, "freshness.title")}>
      <div className="freshness-heading">
        <span className="eyebrow">{t(locale, "freshness.title")}</span>
        {onRefresh && (
          <button
            type="button"
            className="icon-btn"
            onClick={onRefresh}
            disabled={loading}
            aria-label={t(locale, "common.refresh")}
            title={t(locale, "common.refresh")}
          >
            <ArrowClockwise size={15} aria-hidden="true" />
          </button>
        )}
      </div>
      <div className="freshness-items">
        <div className="freshness-item">
          <span className="freshness-label">{t(locale, "freshness.etf11")}</span>
          <span className="freshness-value mono">
            {loading && !ops
              ? "…"
              : formatDate(ops?.etf11_latest_date)}
          </span>
        </div>
        <div className="freshness-item">
          <span className="freshness-label">{t(locale, "freshness.stockV2")}</span>
          <span className="freshness-value mono">
            {loading && !ops
              ? "…"
              : formatDate(ops?.stock_v2_latest_date)}
          </span>
        </div>
        <div className="freshness-item">
          <span className="freshness-label">{t(locale, "freshness.backup")}</span>
          <Badge tone={backupTone}>{backupText}</Badge>
        </div>
        <div className="freshness-item">
          <span className="freshness-label">{t(locale, "freshness.vts")}</span>
          <Badge tone={killTone}>{killText}</Badge>
        </div>
      </div>
      {error && !ops && (
        <span className="freshness-error" title={error}>
          {t(locale, "common.unavailable")}
        </span>
      )}
    </section>
  );
}
