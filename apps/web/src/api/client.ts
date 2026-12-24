import { z } from "zod";

import {
  apiErrorSchema,
  auditEventSchema,
  backupRunSchema,
  collectorRunSchema,
  etf11RecommendationResponseSchema,
  journalListResponseSchema,
  journalPlanRequestSchema,
  journalPlanResponseSchema,
  journalReconcileRequestSchema,
  journalReconcileResponseSchema,
  loginResponseSchema,
  logoutResponseSchema,
  opsStatusResponseSchema,
  sessionResponseSchema,
  simulationRequestSchema,
  simulationResponseSchema,
  stockActionRequestSchema,
  stockBarsResponseSchema,
  stockMutationResponseSchema,
  stockRegisterRequestSchema,
  stocksResponseSchema,
  strategiesResponseSchema,
  strategyCompareRequestSchema,
  strategyCompareResponseSchema,
  vtsCancelResponseSchema,
  vtsControlPatchSchema,
  vtsControlResponseSchema,
  vtsIntentRequestSchema,
  vtsIntentResponseSchema,
  vtsPreviewRequestSchema,
  vtsPreviewResponseSchema,
  vtsStateResponseSchema,
  type ApiErrorBody,
  type BackupRun,
  type CollectorRun,
  type Etf11Recommendation,
  type JournalEntry,
  type JournalPlanRequest,
  type JournalReconcileRequest,
  type LoginResponse,
  type OpsStatus,
  type Reconciliation,
  type SessionInfo,
  type SimulationRequest,
  type SimulationResponse,
  type StockActionRequest,
  type StockBarsResponse,
  type StockMutationResponse,
  type StockRegisterRequest,
  type StocksResponse,
  type StrategyCompareRequest,
  type StrategyCompareResponse,
  type StrategyDefinition,
  type VtsControlPatch,
  type VtsIntentResponse,
  type VtsPreview,
  type VtsPreviewRequest,
  type VtsState,
} from "./schemas";

const API_BASE = "/api/v1";
const UNAUTHORIZED_EVENT = "lagrange:unauthorized";

type HttpMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

let csrfToken: string | null = null;

export function setCsrfToken(token: string | null): void {
  csrfToken = token;
}

export function getCsrfToken(): string | null {
  return csrfToken;
}

export function clearCsrfToken(): void {
  csrfToken = null;
}

export class ApiError extends Error {
  readonly code: string;
  readonly status: number;

  constructor(code: string, message: string, status: number) {
    super(message);
    this.name = "ApiError";
    this.code = code;
    this.status = status;
  }
}

export class ApiContractError extends Error {
  readonly issues: readonly string[];

  constructor(message: string, issues: readonly string[] = []) {
    super(message);
    this.name = "ApiContractError";
    this.issues = issues;
  }
}

function notifyUnauthorized(): void {
  if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
    window.dispatchEvent(new CustomEvent(UNAUTHORIZED_EVENT));
  }
}

type QueryValue = string | number | undefined | null;

function buildQuery(query?: Record<string, QueryValue>): string {
  if (!query) {
    return "";
  }
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== null && value !== "") {
      params.set(key, String(value));
    }
  }
  const serialized = params.toString();
  return serialized.length > 0 ? `?${serialized}` : "";
}

interface RequestOptions<T> {
  method?: HttpMethod;
  query?: Record<string, QueryValue>;
  body?: unknown;
  schema: z.ZodType<T>;
  /** Defaults to true for every mutating method; login opts out explicitly. */
  csrf?: boolean;
}

async function requestJson<T>(path: string, options: RequestOptions<T>): Promise<T> {
  const method = options.method ?? "GET";
  const mutating = method !== "GET";
  const attachCsrf = options.csrf ?? mutating;

  const headers: Record<string, string> = {
    Accept: "application/json",
  };
  if (options.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  if (attachCsrf) {
    headers["X-CSRF-Token"] = csrfToken ?? "";
  }

  let response: Response;
  try {
    response = await fetch(`${API_BASE}${path}${buildQuery(options.query)}`, {
      method,
      credentials: "include",
      headers,
      body: options.body === undefined ? undefined : JSON.stringify(options.body),
    });
  } catch (error) {
    throw new ApiError(
      "NETWORK_ERROR",
      error instanceof Error ? error.message : "Network request failed",
      0,
    );
  }

  if (!response.ok) {
    let errorBody: ApiErrorBody | null = null;
    try {
      const payload: unknown = await response.json();
      const parsed = apiErrorSchema.safeParse(payload);
      if (parsed.success) {
        errorBody = parsed.data;
      }
    } catch {
      // Non-JSON error body; fall back to a status-derived error below.
    }
    if (response.status === 401 && path !== "/auth/login") {
      clearCsrfToken();
      notifyUnauthorized();
    }
    throw new ApiError(
      errorBody?.code ?? `HTTP_${response.status}`,
      errorBody?.message ?? (response.statusText || "Request failed"),
      response.status,
    );
  }

  let payload: unknown;
  if (response.status === 204) {
    payload = null;
  } else {
    const text = await response.text();
    if (text.length === 0) {
      payload = null;
    } else {
      try {
        payload = JSON.parse(text) as unknown;
      } catch {
        throw new ApiContractError(`Response from ${path} is not valid JSON`);
      }
    }
  }

  try {
    return options.schema.parse(payload);
  } catch (error) {
    if (error instanceof z.ZodError) {
      const issues = error.issues.map(
        (issue) => `${issue.path.join(".") || "(root)"}: ${issue.message}`,
      );
      throw new ApiContractError(
        `Response from ${path} failed contract validation`,
        issues,
      );
    }
    throw error;
  }
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

export async function login(
  password: string,
  totpCode: string,
): Promise<LoginResponse> {
  const response = await requestJson("/auth/login", {
    method: "POST",
    body: { password, totp_code: totpCode },
    schema: loginResponseSchema,
    csrf: false,
  });
  setCsrfToken(response.csrf_token);
  return response;
}

export async function fetchSession(): Promise<SessionInfo> {
  const session = await requestJson("/auth/session", {
    schema: sessionResponseSchema,
  });
  setCsrfToken(session.csrf_token);
  return session;
}

export async function logout(): Promise<void> {
  try {
    await requestJson("/auth/logout", {
      method: "POST",
      schema: logoutResponseSchema,
    });
  } finally {
    clearCsrfToken();
  }
}

// ---------------------------------------------------------------------------
// Strategies and ETF11
// ---------------------------------------------------------------------------

export async function fetchStrategies(): Promise<StrategyDefinition[]> {
  const response = await requestJson("/strategies", {
    schema: strategiesResponseSchema,
  });
  return response.strategies;
}

export async function fetchRecommendation(
  strategy: string,
  asOf?: string,
): Promise<Etf11Recommendation> {
  return requestJson("/etf11/recommendations", {
    query: {
      strategy,
      as_of: asOf,
    },
    schema: etf11RecommendationResponseSchema,
  });
}

export async function runSimulation(
  request: SimulationRequest,
): Promise<SimulationResponse> {
  return requestJson("/etf11/simulations", {
    method: "POST",
    body: simulationRequestSchema.parse(request),
    schema: simulationResponseSchema,
  });
}

export async function compareStrategies(
  request: StrategyCompareRequest,
): Promise<StrategyCompareResponse> {
  return requestJson("/strategies/compare", {
    method: "POST",
    body: strategyCompareRequestSchema.parse(request),
    schema: strategyCompareResponseSchema,
  });
}

// ---------------------------------------------------------------------------
// Stock V2
// ---------------------------------------------------------------------------

export async function fetchStocks(): Promise<StocksResponse> {
  return requestJson("/stocks", {
    schema: stocksResponseSchema,
  });
}

export async function registerStock(
  request: StockRegisterRequest,
): Promise<StockMutationResponse> {
  return requestJson("/stocks", {
    method: "POST",
    body: stockRegisterRequestSchema.parse(request),
    schema: stockMutationResponseSchema,
  });
}

export async function stockAction(
  instrumentId: string,
  action: StockActionRequest["action"],
): Promise<StockMutationResponse> {
  const body = stockActionRequestSchema.parse({ action });
  return requestJson(`/stocks/${encodeURIComponent(instrumentId)}/action`, {
    method: "POST",
    body,
    schema: stockMutationResponseSchema,
  });
}

export async function fetchStockBars(
  instrumentId: string,
  limit = 261,
): Promise<StockBarsResponse> {
  return requestJson(`/stocks/${encodeURIComponent(instrumentId)}/bars`, {
    query: { limit },
    schema: stockBarsResponseSchema,
  });
}

// ---------------------------------------------------------------------------
// VTS
// ---------------------------------------------------------------------------

export async function fetchVtsState(): Promise<VtsState> {
  return requestJson("/vts/state", {
    schema: vtsStateResponseSchema,
  });
}

export async function previewVts(
  request: VtsPreviewRequest,
): Promise<VtsPreview> {
  return requestJson("/vts/preview", {
    method: "POST",
    body: vtsPreviewRequestSchema.parse(request),
    schema: vtsPreviewResponseSchema,
  });
}

export async function createVtsIntent(
  request: { publication_id: string; execution_date: string; totp_code: string },
): Promise<VtsIntentResponse> {
  return requestJson("/vts/intents", {
    method: "POST",
    body: vtsIntentRequestSchema.parse(request),
    schema: vtsIntentResponseSchema,
  });
}

export async function cancelVtsIntent(
  intentId: string,
): Promise<{ ok?: boolean; intent_id?: string; cancel_requested?: boolean }> {
  return requestJson(`/vts/intents/${encodeURIComponent(intentId)}/cancel`, {
    method: "POST",
    schema: vtsCancelResponseSchema,
  });
}

export async function patchVtsControl(
  patch: VtsControlPatch,
): Promise<unknown> {
  return requestJson("/vts/control", {
    method: "PATCH",
    body: vtsControlPatchSchema.parse(patch),
    schema: vtsControlResponseSchema,
  });
}

// ---------------------------------------------------------------------------
// Manual live_journal
// ---------------------------------------------------------------------------

export async function planJournal(
  request: JournalPlanRequest,
): Promise<JournalEntry> {
  return requestJson("/journal/plan", {
    method: "POST",
    body: journalPlanRequestSchema.parse(request),
    schema: journalPlanResponseSchema,
  });
}

export async function reconcileJournal(
  journalId: string,
  request: JournalReconcileRequest,
): Promise<Reconciliation> {
  return requestJson(
    `/journal/${encodeURIComponent(journalId)}/reconcile`,
    {
      method: "POST",
      body: journalReconcileRequestSchema.parse(request),
      schema: journalReconcileResponseSchema,
    },
  );
}

export async function fetchJournal(): Promise<JournalEntry[]> {
  return requestJson("/journal", {
    schema: journalListResponseSchema,
  });
}

// ---------------------------------------------------------------------------
// Ops
// ---------------------------------------------------------------------------

export async function fetchOpsStatus(): Promise<OpsStatus> {
  return requestJson("/ops/status", {
    schema: opsStatusResponseSchema,
  });
}

// Keep schema imports referenced for consumers that import types via client.
export type {
  BackupRun,
  CollectorRun,
  Etf11Recommendation,
  JournalEntry,
  OpsStatus,
  Reconciliation,
  SessionInfo,
  SimulationResponse,
  StockBarsResponse,
  StocksResponse,
  StrategyCompareRequest,
  StrategyCompareResponse,
  StrategyDefinition,
  VtsPreview,
  VtsState,
};
export { auditEventSchema, backupRunSchema, collectorRunSchema };
