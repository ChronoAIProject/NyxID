import { ApiError, apiErrorBody, responseApiError, networkApiError } from "./api-error";
import type { ApiErrorResponse } from "@/types/api";
import { useAuthStore } from "@/stores/auth-store";
import { getAuthRevision } from "@/lib/auth-revision";
import { isTelemetryActive } from "@/lib/telemetry";
import {
  currentCreditsActor,
  reportCreditsDenialHttp,
  type CreditsDenialRequest,
} from "@/lib/credits-denial";

export function apiUrl(endpoint: string, apiBaseUrl = ""): string {
  return `${apiBaseUrl.replace(/\/+$/, "")}/api/v1${endpoint}`;
}

export { ApiError } from "./api-error";

interface RequestOptions {
  /** CMA adapters alone opt into CMA problem/Responses error documents. */
  readonly errorFormat?: "cma";
  /** Opt-in fence for requests bound to a captured account or local CLI session. */
  readonly authorityGuard?: () => void;
  readonly apiBaseUrl?: string;
  readonly credentials?: RequestCredentials;
  readonly referrerPolicy?: ReferrerPolicy;
  readonly method?: string;
  readonly body?: unknown;
  readonly headers?: Record<string, string>;
  readonly signal?: AbortSignal;
  readonly onResponse?: (response: Response) => void;
  /**
   * Opt this request out of the global sign-out on 401. For page-scoped
   * integrations (e.g. the /assistant transports calling a downstream through
   * the proxy) a 401 means that integration rejected the request — it says
   * nothing about the NyxID session, so it must surface as a page-level error
   * instead of clearing auth state and bouncing the user to /login. Requests
   * that authenticate against NyxID itself must NOT set this.
   */
  readonly preserveSessionOn401?: boolean;
  /** Optional analytics requests surface errors only to their caller. */
  readonly analyticsOnly?: boolean;
  /**
   * Foreground operations only: an HTTP 402 `insufficient_credits` opens the
   * out-of-credits dialog for this operation key. The `ApiError` is still
   * thrown so callers keep their inline error handling.
   */
  readonly creditsDenial?: CreditsDenialRequest;
}

// Endpoints that should not clear the global auth state on 401 because they
// are part of the auth flow itself.
const NO_AUTH_STATE_CLEAR_ENDPOINTS = new Set([
  "/auth/login",
  "/auth/register",
  "/auth/refresh",
  "/auth/forgot-password",
  "/auth/reset-password",
  "/auth/verify-email",
  "/auth/resend-verification",
  "/auth/setup",
  "/auth/mfa/verify",
  "/auth/mfa/cancel",
]);

let sessionConfirmation: Promise<boolean> | null = null;
let lastSessionConfirmation: { at: number; valid: boolean; user: unknown } | null = null;

async function confirmSessionStillValid(): Promise<boolean> {
  const now = Date.now();
  const user = useAuthStore.getState().user;
  if (lastSessionConfirmation && lastSessionConfirmation.user === user && now - lastSessionConfirmation.at < 500) {
    return lastSessionConfirmation.valid;
  }
  if (!sessionConfirmation) {
    sessionConfirmation = fetch(apiUrl("/users/me"), {
      ...buildFetchConfig({ preserveSessionOn401: true }),
      method: "GET",
    })
      // Only a confirmed identity 401 proves that the NyxID session is gone.
      // A 2xx, another HTTP status, or a transient network failure must keep
      // the browser session intact.
      .then((response) => response.status !== 401 || useAuthStore.getState().user !== user)
      .catch(() => true)
      .then((valid) => {
        lastSessionConfirmation = { at: Date.now(), valid, user };
        return valid;
      })
      .finally(() => {
        sessionConfirmation = null;
      });
  }
  return sessionConfirmation;
}

export function buildFetchConfig(options: RequestOptions): RequestInit {
  const { method = "GET", body, headers = {}, signal } = options;

  // This device header only narrows the persisted account permission. The
  // backend rechecks it and consent revisions at admission and dispatch.
  const telemetryHeaders: Record<string, string> = isTelemetryActive()
    ? { "X-NyxID-Client": "ui", "X-NyxID-Analytics": "enabled", "X-NyxID-Analytics-Account": useAuthStore.getState().user?.id ?? "" }
    : {};

  const config: RequestInit = {
    method,
    headers: {
      "Content-Type": "application/json",
      ...telemetryHeaders,
      ...headers,
    },
    credentials: options.credentials ?? "include",
    ...(options.analyticsOnly && { redirect: "error" }),
    ...(options.referrerPolicy && { referrerPolicy: options.referrerPolicy }),
    signal,
  };

  if (body !== undefined) {
    config.body = JSON.stringify(body);
  }

  return config;
}

function redirectToConsentIfRequired(error: ApiErrorResponse): void {
  if (error.error !== "consent_required" || !error.consent_url) {
    return;
  }

  if (typeof window !== "undefined") {
    const url = error.consent_url;
    void import("./navigation").then(({ openExternal }) => openExternal(url));
  }
}

export async function apiClient<T>(
  endpoint: string,
  options: RequestOptions = {},
): Promise<T> {
  if (import.meta.env.DEV) {
    const { isMockMode, getMockResponse } = await import("./mock-data");
    options.authorityGuard?.();
    if (isMockMode()) {
      const mock = getMockResponse(
        endpoint,
        options.method ?? "GET",
        options.body,
      );
      if (mock !== undefined) return mock as T;
    }
  }

  const response = await apiFetch(endpoint, options);
  options.authorityGuard?.();
  if (response.status === 204) return undefined as T;
  const body = (await response.json().catch(() => {
    options.authorityGuard?.();
    throw new ApiError(response.status, apiErrorBody(null, response.status), response.headers);
  })) as T;
  options.authorityGuard?.();
  return body;
}

/** Authenticated transport shared by JSON and streaming API requests. */
export async function apiFetch(
  endpoint: string,
  options: RequestOptions = {},
): Promise<Response> {
  const userAtRequest = useAuthStore.getState().user;
  const authRevision = getAuthRevision();
  const actorId = options.creditsDenial && !options.analyticsOnly ? currentCreditsActor() : null;
  options.authorityGuard?.();
  const response = await fetch(
    apiUrl(endpoint, options.apiBaseUrl),
    buildFetchConfig(options),
  ).catch((cause: unknown) => { throw networkApiError(cause); });
  // A late response belongs to its original authority, including any 401.
  options.authorityGuard?.();
  try {
    options.onResponse?.(response);
  } catch {
    // Response observers are diagnostic-only and must not affect the request.
  }

  if (
    response.status === 401 &&
    !options.analyticsOnly &&
    !options.preserveSessionOn401 &&
    !NO_AUTH_STATE_CLEAR_ENDPOINTS.has(endpoint)
  ) {
    // The identity endpoint is authoritative and can clear immediately. A
    // downstream/provider endpoint gets one debounced, single-flight session
    // check so an unrelated 401 cannot make the SPA appear logged out.
    if (endpoint === "/users/me" && authRevision === getAuthRevision()
      && useAuthStore.getState().user === userAtRequest) {
      useAuthStore.getState().setUser(null);
    } else if (endpoint !== "/users/me") {
      const sessionStillValid = await confirmSessionStillValid();
      // The original request may have crossed an account switch while the
      // identity check was in flight. Re-run the caller's fence immediately
      // before mutating global auth state.
      options.authorityGuard?.();
      if (!sessionStillValid && authRevision === getAuthRevision()
        && useAuthStore.getState().user === userAtRequest) {
        useAuthStore.getState().setUser(null);
      }
    }
  }

  if (!response.ok) {
    const error = await responseApiError(response, options.errorFormat);
    options.authorityGuard?.();
    if (!options.analyticsOnly) {
      redirectToConsentIfRequired(error.errorResponse);
      reportCreditsDenialHttp(options.creditsDenial, response.status, error.errorResponse, actorId);
    }
    throw error;
  }

  return response;
}

/** Authenticated binary response helper used by attachment-style downloads. */
export async function apiBlobClient(
  endpoint: string,
  options: RequestOptions = {},
): Promise<{ blob: Blob; filename?: string }> {
  const response = await apiFetch(endpoint, options);
  const disposition = response.headers.get("Content-Disposition") ?? "";
  const match = disposition.match(/filename="([^"]+)"/i);
  return { blob: await response.blob(), filename: match?.[1] };
}

export const api = {
  get<T>(
    endpoint: string,
    options?: Pick<RequestOptions, "authorityGuard" | "signal" | "preserveSessionOn401">,
  ): Promise<T> {
    return apiClient<T>(endpoint, options);
  },

  post<T>(endpoint: string, body?: unknown, options?: Pick<RequestOptions, "authorityGuard">): Promise<T> {
    return apiClient<T>(endpoint, { ...options, method: "POST", body });
  },

  put<T>(
    endpoint: string,
    body?: unknown,
    options?: Pick<RequestOptions, "authorityGuard">,
  ): Promise<T> {
    return apiClient<T>(endpoint, { ...options, method: "PUT", body });
  },

  patch<T>(
    endpoint: string,
    body?: unknown,
    options?: { signal?: AbortSignal },
  ): Promise<T> {
    return apiClient<T>(endpoint, {
      method: "PATCH",
      body,
      signal: options?.signal,
    });
  },

  delete<T>(endpoint: string): Promise<T> {
    return apiClient<T>(endpoint, { method: "DELETE" });
  },
} as const;
