import { useState } from "react";
import {
  ArrowClockwise,
  CheckCircle,
  SignOut,
  Warning,
  XCircle,
} from "@phosphor-icons/react";

import { fetchOpsStatus } from "../api/client";
import type { BackupRun, CollectorRun } from "../api/schemas";
import {
  Badge,
  EmptyState,
  ErrorNotice,
  KeyValue,
  LoadingBlock,
  Panel,
  type BadgeTone,
} from "../components/ui";
import {
  BACKUP_CAP_BYTES,
  FREE_DISK_FLOOR_BYTES,
  describeError,
  formatBytes,
  formatDate,
  formatDateTime,
  formatNumber,
} from "../format";
import { useAsync } from "../hooks/useAsync";
import { t } from "../i18n";
import { ROUTES, useRouter } from "../router";
import { useAuth, useLocale } from "../state";

function collectorStatusTone(status: CollectorRun["status"]): BadgeTone {
  switch (status) {
    case "SUCCEEDED":
      return "success";
    case "RUNNING":
      return "info";
    case "HALTED_KSD":
      return "warning";
    case "FAILED":
      return "danger";
    default:
      return "neutral";
  }
}

function backupStatusTone(status: BackupRun["status"]): BadgeTone {
  return status === "SUCCEEDED" ? "success" : "danger";
}

function outcomeTone(outcome: string): BadgeTone {
  if (outcome === "OK") {
    return "success";
  }
  if (outcome === "DENIED") {
    return "warning";
  }
  return "danger";
}

export function OpsPage() {
  const { locale } = useLocale();
  const { session, signOut } = useAuth();
  const { navigate } = useRouter();
  const ops = useAsync(() => fetchOpsStatus(), []);
  const [loggingOut, setLoggingOut] = useState(false);

  const handleLogout = async () => {
    setLoggingOut(true);
    try {
      await signOut();
      navigate(ROUTES.login, { replace: true });
    } finally {
      setLoggingOut(false);
    }
  };

  const status = ops.data;
  const collectorRuns = status?.collector_runs ?? [];
  const backupRuns = status?.backup_runs ?? [];
  const auditEvents = status?.audit_events ?? [];

  return (
    <div className="page stack-lg">
      <header className="page-header">
        <div>
          <h1>{t(locale, "ops.title")}</h1>
          <p className="muted">{t(locale, "ops.subtitle")}</p>
        </div>
        <button
          type="button"
          className="btn btn-secondary"
          onClick={ops.reload}
          disabled={ops.loading}
        >
          <ArrowClockwise size={15} aria-hidden="true" />
          {t(locale, "common.refresh")}
        </button>
      </header>

      <Panel title={t(locale, "ops.sessionTitle")}>
        <div className="session-row">
          <dl className="meta-grid">
            <KeyValue label={t(locale, "ops.sessionAuthenticated")}>
              <Badge tone="success">{t(locale, "common.yes")}</Badge>
            </KeyValue>
            <KeyValue label={t(locale, "ops.sessionExpires")} mono>
              {session ? formatDateTime(session.expires_at, locale) : "—"}
            </KeyValue>
            {status?.latest_trading_date && (
              <KeyValue label={t(locale, "ops.latestTradingDate")} mono>
                {formatDate(status.latest_trading_date)}
              </KeyValue>
            )}
          </dl>
          <button
            type="button"
            className="btn btn-danger"
            onClick={() => void handleLogout()}
            disabled={loggingOut}
          >
            <SignOut size={16} aria-hidden="true" />
            {loggingOut ? t(locale, "ops.loggingOut") : t(locale, "ops.logout")}
          </button>
        </div>
      </Panel>

      {ops.loading && <LoadingBlock label={t(locale, "common.loading")} />}
      {ops.error !== null && !ops.loading && (
        <ErrorNotice
          message={describeError(locale, ops.error)}
          onRetry={ops.reload}
          retryLabel={t(locale, "common.retry")}
        />
      )}

      {!ops.loading && !ops.error && status && (
        <>
          <Panel title={t(locale, "ops.collectorTitle")}>
            {collectorRuns.length === 0 ? (
              <EmptyState>{t(locale, "ops.collectorEmpty")}</EmptyState>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t(locale, "ops.colScope")}</th>
                      <th>{t(locale, "ops.colFrom")}</th>
                      <th>{t(locale, "ops.colTo")}</th>
                      <th>{t(locale, "ops.colStatus")}</th>
                      <th className="num">{t(locale, "ops.colKisGets")}</th>
                      <th>{t(locale, "ops.colKsdHalt")}</th>
                      <th>{t(locale, "ops.colError")}</th>
                      <th>{t(locale, "ops.colStarted")}</th>
                      <th>{t(locale, "ops.colFinished")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {collectorRuns.map((run) => (
                      <tr key={run.run_id}>
                        <td>{run.scope}</td>
                        <td className="mono">{formatDate(run.from_date)}</td>
                        <td className="mono">{formatDate(run.to_date)}</td>
                        <td>
                          <Badge tone={collectorStatusTone(run.status)}>{run.status}</Badge>
                        </td>
                        <td className="num">{formatNumber(run.kis_get_count)}</td>
                        <td className="mono">{run.ksd_halt_code ?? "—"}</td>
                        <td className="mono">{run.error_code ?? "—"}</td>
                        <td>{formatDateTime(run.started_at, locale)}</td>
                        <td>
                          {run.finished_at
                            ? formatDateTime(run.finished_at, locale)
                            : "—"}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            <div className="callout info">
              <strong>{t(locale, "ops.correctGenerationTitle")}</strong>
              <p className="small">{t(locale, "ops.correctGenerationBody")}</p>
              <code className="code-chip">{t(locale, "ops.correctGenerationCommand")}</code>
            </div>
          </Panel>

          <Panel
            title={t(locale, "ops.backupTitle")}
            subtitle={t(locale, "ops.backupCapHint")}
          >
            {backupRuns.length === 0 ? (
              <EmptyState>{t(locale, "ops.backupEmpty")}</EmptyState>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t(locale, "ops.colBackupDate")}</th>
                      <th>{t(locale, "ops.colStatus")}</th>
                      <th>{t(locale, "ops.colPgRestore")}</th>
                      <th>{t(locale, "ops.colFileSha")}</th>
                      <th>{t(locale, "ops.colTotalBytes")}</th>
                      <th>{t(locale, "ops.colFreeDisk")}</th>
                      <th className="num">{t(locale, "ops.colPruned")}</th>
                      <th>{t(locale, "ops.colError")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {backupRuns.map((run) => {
                      const capRatio = run.total_backup_bytes / BACKUP_CAP_BYTES;
                      const overCap = run.total_backup_bytes > BACKUP_CAP_BYTES;
                      const belowFloor = run.free_disk_bytes < FREE_DISK_FLOOR_BYTES;
                      return (
                        <tr key={run.backup_id}>
                          <td className="mono">{run.backup_date_kst}</td>
                          <td>
                            <Badge tone={backupStatusTone(run.status)}>{run.status}</Badge>
                          </td>
                          <td>
                            {run.pg_restore_verified ? (
                              <Badge tone="success">
                                <CheckCircle size={12} weight="fill" aria-hidden="true" />
                                {t(locale, "ops.verified")}
                              </Badge>
                            ) : (
                              <Badge tone="danger">
                                <XCircle size={12} weight="fill" aria-hidden="true" />
                                {t(locale, "ops.notVerified")}
                              </Badge>
                            )}
                          </td>
                          <td>
                            {run.files_sha256_verified ? (
                              <Badge tone="success">
                                <CheckCircle size={12} weight="fill" aria-hidden="true" />
                                {t(locale, "ops.verified")}
                              </Badge>
                            ) : (
                              <Badge tone="danger">
                                <XCircle size={12} weight="fill" aria-hidden="true" />
                                {t(locale, "ops.notVerified")}
                              </Badge>
                            )}
                          </td>
                          <td>
                            <div className="meter-cell">
                              <span className="mono">{formatBytes(run.total_backup_bytes, locale)}</span>
                              <div className="meter" aria-hidden="true">
                                <div
                                  className={overCap ? "meter-fill is-danger" : "meter-fill"}
                                  style={{ width: `${Math.min(100, Math.max(0, capRatio * 100))}%` }}
                                />
                              </div>
                              <span className="muted small">
                                {t(locale, "ops.backupCap")} · {(capRatio * 100).toFixed(1)}%
                              </span>
                            </div>
                          </td>
                          <td>
                            <div className="meter-cell">
                              <span className="mono">{formatBytes(run.free_disk_bytes, locale)}</span>
                              <div className="meter" aria-hidden="true">
                                <div
                                  className={belowFloor ? "meter-fill is-danger" : "meter-fill is-success"}
                                  style={{
                                    width: `${Math.min(
                                      100,
                                      (run.free_disk_bytes / FREE_DISK_FLOOR_BYTES) * 100,
                                    )}%`,
                                  }}
                                />
                              </div>
                              {belowFloor ? (
                                <Badge tone="warning">
                                  <Warning size={12} weight="fill" aria-hidden="true" />
                                  {t(locale, "ops.floorWarning")}
                                </Badge>
                              ) : (
                                <span className="muted small">{t(locale, "ops.backupFloor")}</span>
                              )}
                            </div>
                          </td>
                          <td className="num">{formatNumber(run.pruned_sets)}</td>
                          <td className="mono">{run.error_code ?? "—"}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
            <div className="callout info">
              <strong>{t(locale, "ops.backupCap")}</strong>
              <p className="small">{t(locale, "ops.backupCapHint")}</p>
              <p className="small">{t(locale, "ops.backupFloorHint")}</p>
            </div>
          </Panel>

          <Panel title={t(locale, "ops.auditTitle")}>
            {auditEvents.length === 0 ? (
              <EmptyState>{t(locale, "ops.auditEmpty")}</EmptyState>
            ) : (
              <div className="table-wrap">
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>{t(locale, "ops.colTime")}</th>
                      <th>{t(locale, "ops.colCategory")}</th>
                      <th>{t(locale, "ops.colAction")}</th>
                      <th>{t(locale, "ops.colOutcome")}</th>
                      <th>{t(locale, "ops.colDetail")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {auditEvents.map((event) => (
                      <tr key={String(event.event_id)}>
                        <td>{formatDateTime(event.created_at, locale)}</td>
                        <td>{event.category}</td>
                        <td className="mono">{event.action}</td>
                        <td>
                          <Badge tone={outcomeTone(event.outcome)}>{event.outcome}</Badge>
                        </td>
                        <td className="mono">{event.detail_code ?? "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </Panel>
        </>
      )}
    </div>
  );
}
