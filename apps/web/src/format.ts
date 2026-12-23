import { ApiContractError, ApiError } from "./api/client";
import { errorMessage, type Locale } from "./i18n";

export const GIB = 1024 ** 3;
export const BACKUP_CAP_BYTES = 80 * GIB;
export const FREE_DISK_FLOOR_BYTES = 30 * GIB;
export const LOT_DRAG_WARNING_THRESHOLD = 0.06;

function intlLocale(locale: Locale): string {
  return locale === "ko" ? "ko-KR" : "en-US";
}

export function formatNumber(
  value: number | null | undefined,
  digits = 0,
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—";
  }
  return new Intl.NumberFormat("en-US", {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  }).format(value);
}

export function formatKrw(
  value: number | null | undefined,
  locale: Locale,
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—";
  }
  return new Intl.NumberFormat(intlLocale(locale), {
    style: "currency",
    currency: "KRW",
    maximumFractionDigits: 0,
  }).format(value);
}

export function formatPercent(
  value: number | null | undefined,
  digits = 2,
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—";
  }
  return `${(value * 100).toFixed(digits)}%`;
}

export function formatPpm(ppm: number | null | undefined): string {
  if (ppm === null || ppm === undefined || !Number.isFinite(ppm)) {
    return "—";
  }
  return `${(ppm / 10_000).toFixed(2)}%`;
}

export function formatBps(
  value: number | null | undefined,
  digits = 2,
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—";
  }
  return `${value.toFixed(digits)}bp`;
}

export function formatDate(value: string | null | undefined): string {
  return value && value.length > 0 ? value : "—";
}

export function formatDateTime(
  value: string | null | undefined,
  locale: Locale,
): string {
  if (!value) {
    return "—";
  }
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) {
    return value;
  }
  return new Intl.DateTimeFormat(intlLocale(locale), {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(date);
}

export function formatBytes(
  value: number | null | undefined,
  locale: Locale,
): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—";
  }
  const gib = value / GIB;
  return `${new Intl.NumberFormat(intlLocale(locale), {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(gib)} GiB`;
}

export function shortHash(value: string | null | undefined): string {
  if (!value) {
    return "—";
  }
  const hex = value.startsWith("sha256:") ? value.slice(7) : value;
  const prefix = value.startsWith("sha256:") ? "sha256:" : "";
  return `${prefix}${hex.slice(0, 12)}…`;
}

export function formatRatioOrDash(
  value: number | null | undefined,
  digits = 2,
): string {
  return formatPercent(value, digits);
}

export function describeError(locale: Locale, error: unknown): string {
  if (error instanceof ApiError) {
    return errorMessage(locale, error.code, error.message);
  }
  if (error instanceof ApiContractError) {
    return error.message;
  }
  if (error instanceof Error) {
    return error.message;
  }
  return errorMessage(locale, null);
}

export function errorCode(error: unknown): string | null {
  return error instanceof ApiError ? error.code : null;
}
