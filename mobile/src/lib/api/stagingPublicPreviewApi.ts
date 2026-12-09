import { parseAuthDevicePreview } from "./authDeviceSchema";
import { agentKeyPreviewSchema } from "./agentKeyLoginSchema";
import { buildApiError, networkApiError } from "./responseError";
import { readBoundedBytes } from "./readBoundedBytes";
import { normalizeAuthDeviceUserCode } from "../../features/auth/deviceUserCode";

export const STAGING_API_BASE_URL = "https://staging-api.nyxid.ai/api/v1";
export const STAGING_WEB_ORIGIN = "https://staging.nyxid.ai";
export type StagingLoginKind = "device" | "agent-key";

let cooldownUntil = 0;
export function stagingPreviewCooldownMs() {
  return Math.max(0, cooldownUntil - Date.now());
}
function recordStagingFailure(error: unknown) {
  const failure = error as { statusCode?: number; errorCode?: number; retryAfterMs?: number } | null;
  if (failure?.statusCode !== 429 && ![11206, 11906].includes(failure?.errorCode ?? 0)) return;
  const retry = failure?.retryAfterMs;
  const delay = typeof retry === "number" && Number.isFinite(retry)
    ? Math.min(300_000, Math.max(750, retry)) : 5000;
  cooldownUntil = Math.max(cooldownUntil, Date.now() + delay);
}

/** Public transport: no primary session, refresh, cookie or analytics authority. */
export function createStagingPublicPreviewApi(transport: typeof fetch) {
  return async (code: string, kind: StagingLoginKind, signal?: AbortSignal) => {
    const normalized = normalizeAuthDeviceUserCode(code);
    if (!normalized || !["device", "agent-key"].includes(kind)) throw buildApiError(null, 400);
    if (stagingPreviewCooldownMs()) throw buildApiError({ error: "rate_limited", error_code: 11206 }, 429);
    const controller = new AbortController();
    const cancel = () => controller.abort();
    signal?.addEventListener("abort", cancel);
    if (signal?.aborted) controller.abort();
    const timeout = setTimeout(cancel, 10_000);
    try {
      const response = await transport(`${STAGING_API_BASE_URL}/auth/${kind}/preview`, {
        method: "POST", credentials: "omit", redirect: "error",
        headers: { Accept: "application/json", "Content-Type": "application/json" },
        body: JSON.stringify({ user_code: normalized }), signal: controller.signal,
      }).catch((cause: unknown) => { throw networkApiError(cause); });
      if (!response.body) throw buildApiError(null, response.status >= 400 ? response.status : 502, response.headers);
      const bytes = await readBoundedBytes(response.body, 16 * 1024);
      let payload: unknown;
      try { payload = JSON.parse(new TextDecoder().decode(bytes)); }
      catch { throw buildApiError(null, response.status >= 400 ? response.status : 502); }
      if (!response.ok) throw buildApiError(payload, response.status, response.headers);
      const preview = kind === "device" ? parseAuthDevicePreview(payload) : agentKeyPreviewSchema.parse({ requested_profile: null, interval: 5, ...payload as object });
      return { ...preview, supports_grant_choice: false, staging: kind };
    } catch (error) {
      recordStagingFailure(error);
      throw error;
    } finally {
      clearTimeout(timeout);
      signal?.removeEventListener("abort", cancel);
    }
  };
}

export async function previewStagingRequest(code: string, kind: StagingLoginKind) {
  const { fetch: transport } = await import("expo/fetch");
  return createStagingPublicPreviewApi(transport)(code, kind);
}
