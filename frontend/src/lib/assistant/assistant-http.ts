import { afterPress } from "@/lib/app-access-after-press";
import { apiErrorBody } from "@/lib/api-error";
import { markConnectionLost, markConnectionOk } from "@/lib/assistant/connection-state";
import { ApiError, apiUrl, buildFetchConfig } from "@/lib/api-client";
import {
  currentCreditsActor,
  reportCreditsDenialHttp,
  type CreditsDenialRequest,
} from "@/lib/credits-denial";
import type { ApiErrorResponse } from "@/types/api";
import { useAuthStore } from "@/stores/auth-store";
import { assistantRequestErrorMessage } from "./request-error";
import { billingError } from "./billing-error";
import { captureNyxbotError, httpErrorCode, responseCorrelation, type ErrorCorrelation } from "./error-telemetry";
import { getAssistantIdentityRevision } from "./identity";

const DEAD_SESSION_CODES = new Set([1001, 2000, 2001, 2002]);

type AssistantMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface AssistantHttpRequest {
  /** Only the person's explicit app approval can start foreground access retries. */
  readonly appApproval?: boolean | ((delivered: boolean) => void);
  /** Explicit CMA adapter opt-in; never inferred from a response body. */
  readonly errorFormat?: "cma";
  readonly apiBaseUrl?: string;
  readonly body?: unknown;
  readonly headers?: Readonly<Record<string, string>>;
  readonly method?: AssistantMethod;
  readonly signal?: AbortSignal;
  /** Revalidate the account that authorized a foreground management request. */
  readonly authorityGuard?: () => void;
  /** Foreground sends only; see `RequestOptions.creditsDenial`. */
  readonly creditsDenial?: CreditsDenialRequest;
  /** A streaming turn's owner reports one terminal event. */
  readonly reportErrors?: boolean;
  readonly onError?: (error: unknown) => void;
  /** Preserve the server message for owner-facing machine capability diagnostics. */
  readonly preserveErrorMessage?: boolean;
}

export class AssistantHttpError extends ApiError {
  readonly correlation: ErrorCorrelation;
  readonly retryAt?: number;
  constructor(response: Response, body: ApiErrorResponse) {
    super(response.status, body, response.headers);
    this.correlation = responseCorrelation(response);
    const after = response.headers.get("Retry-After");
    if (after === "0") this.retryAt = Date.now();
    else if (after?.endsWith("GMT")) {
      const date = Date.parse(after);
      if (Number.isFinite(date)) this.retryAt = date;
    }
  }
}

export interface AssistantHttpMockRequest {
  readonly endpoint: string;
  readonly init: RequestInit;
}

export type AssistantHttpMockHandler = (
  request: AssistantHttpMockRequest,
) => Response | Promise<Response | undefined> | undefined;

declare global {
  // Installed by the dev/e2e assistant fixture world. Production never sets it.
  var __nyxidAssistantHttpMock: AssistantHttpMockHandler | undefined;
}

function isMockMode(): boolean {
  if (import.meta.env.MODE === "test") return true;
  if (!import.meta.env.DEV || typeof window === "undefined") return false;
  return (
    globalThis.__nyxidAssistantHttpMock !== undefined ||
    new URLSearchParams(window.location.search).get("mock") === "1"
  );
}


async function parseError(response: Response, format?: "cma"): Promise<{ parsed: ApiErrorResponse; raw: unknown }> {
  const raw: unknown = await response.json().catch(() => null);
  return { parsed: apiErrorBody(raw, response.status, format), raw };
}

function redirectToConsent(error: ApiErrorResponse): void {
  if (
    error.error !== "consent_required" ||
    !error.consent_url ||
    typeof window === "undefined"
  ) {
    return;
  }
  const url = error.consent_url;
  void import("@/lib/navigation").then(({ openExternal }) => openExternal(url));
}

async function mockResponse(
  endpoint: string,
  init: RequestInit,
): Promise<Response | undefined> {
  if (!isMockMode()) return undefined;
  // Admin skill search also uses this transport before the assistant page mounts.
  if (import.meta.env.DEV && !globalThis.__nyxidAssistantHttpMock &&
      new URLSearchParams(window.location.search).get("mock") === "1") {
    const { installAssistantHttpFixtures } = await import("./assistant-http-fixtures");
    installAssistantHttpFixtures();
  }
  return globalThis.__nyxidAssistantHttpMock?.({ endpoint, init });
}

async function withNetworkError<T>(
  request: () => Promise<T>,
  signal?: AbortSignal,
  report?: (error: unknown) => void,
): Promise<T> {
  try {
    return await request();
  } catch (error) {
    if (signal?.aborted || (error instanceof Error && error.name === "AbortError")) {
      throw error;
    }
    const failure = new ApiError(0, {
      error: "network_error",
      error_code: -1,
      message: assistantRequestErrorMessage(0),
    });
    markConnectionLost();
    report?.(failure);
    throw failure;
  }
}

export function assistantHttp(
  endpoint: string,
  options: AssistantHttpRequest = {},
): Promise<Response> {
  const identityRevision = getAssistantIdentityRevision();
  const request = sendAssistantRequest(endpoint, options, identityRevision);
  if (options.appApproval && !options.apiBaseUrl) {
    const approval = request.then(response => identityRevision === getAssistantIdentityRevision() ? response : undefined);
    const delivery = afterPress(approval, options.signal);
    if (typeof options.appApproval === "function") void delivery.then(options.appApproval);
  }
  return request;
}

async function sendAssistantRequest(
  endpoint: string,
  options: AssistantHttpRequest,
  identityRevision: number,
): Promise<Response> {
  options.authorityGuard?.();
  const method = options.method ?? "GET";
  const startedAt = Date.now();
  const engine = endpoint.startsWith("/assistant/direct/") ? "direct" : endpoint.startsWith("/assistant/nyxagent/") ? "nyxagent" : "unknown";
  const reportError = (error: unknown) => {
    if (options.signal?.aborted || getAssistantIdentityRevision() !== identityRevision) return;
    try { options.onError?.(error); } catch { /* Reporting cannot change the request. */ }
    if (options.reportErrors === false) return;
    const http = error instanceof ApiError ? error : undefined;
    captureNyxbotError({
      code: http ? httpErrorCode(http.status) : "NYXBOT_UNKNOWN_ERROR",
      engine, stage: "request", endpoint, status: http?.status || undefined,
      upstreamCode: http?.errorCode,
      ...(error instanceof AssistantHttpError ? error.correlation : {}),
      durationMs: Date.now() - startedAt,
    }, error);
  };
  const actorId = options.creditsDenial ? currentCreditsActor() : null;
  const init = buildFetchConfig({
    ...options,
    method,
  });
  const mocked = await withNetworkError(
    () => mockResponse(endpoint, init),
    options.signal,
    reportError,
  );
  // Account changes are authority failures, not transport failures.
  options.authorityGuard?.();
  const response = mocked ?? (await withNetworkError(
    () => fetch(apiUrl(endpoint, options.apiBaseUrl), init),
    options.signal,
    reportError,
  ));
  options.authorityGuard?.();
  markConnectionOk();

  if (response.ok) return response;

  const { parsed: errorBody, raw } = await parseError(response, options.errorFormat);
  options.authorityGuard?.();
  // Classify the raw envelope: the parsed shape defaults a missing symbol.
  reportCreditsDenialHttp(options.creditsDenial, response.status, raw, actorId);
  const failure = new AssistantHttpError(response, {
    ...errorBody,
    message: (response.status === 402 ? billingError(errorBody.error)?.message : undefined)
      ?? (options.preserveErrorMessage &&
        errorBody.error !== "security_readiness_unavailable" &&
        response.status !== 401 &&
        response.status !== 429
        ? errorBody.message
        : assistantRequestErrorMessage(
            response.status,
            errorBody.message,
            errorBody.error,
          )),
  });
  reportError(failure);
  if (response.status === 401 && DEAD_SESSION_CODES.has(errorBody.error_code)) {
    useAuthStore.getState().setUser(null);
  }
  redirectToConsent(errorBody);
  throw failure;
}

export async function assistantJson<T>(
  endpoint: string,
  options: AssistantHttpRequest = {},
): Promise<T> {
  const identityRevision = getAssistantIdentityRevision();
  const response = await assistantHttp(endpoint, options);
  options.authorityGuard?.();
  if (response.status === 204) return undefined as T;
  let result: T;
  try {
    result = (await response.json()) as T;
  } catch {
    options.authorityGuard?.();
    const error = new AssistantHttpError(response, apiErrorBody(null, response.status));
    if (!options.signal?.aborted && getAssistantIdentityRevision() === identityRevision) {
      try { options.onError?.(error); } catch { /* Reporting cannot change the request. */ }
      if (options.reportErrors !== false) captureNyxbotError({
        code: "NYXBOT_PROTOCOL_ERROR",
        engine: endpoint.startsWith("/assistant/nyxagent/") ? "nyxagent" : endpoint.startsWith("/assistant/direct/") ? "direct" : "unknown",
        stage: "request", endpoint, status: response.status,
        ...responseCorrelation(response),
      }, error);
    }
    throw error;
  }
  options.authorityGuard?.();
  return result;
}
