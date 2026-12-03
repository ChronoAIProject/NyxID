import { ApiError } from "@/lib/api-client";
import { assistantJson, type AssistantHttpRequest } from "./assistant-http";

export type TemplateFailure = "catalog" | "access" | "mismatch" | "different" | "full" | "revision" | "unavailable" | "timeout" | "retry" | "legacy";
export function templateFailure(error: unknown, kind?: "skill" | "skillset"): TemplateFailure {
  if (error instanceof Error && error.name === "TimeoutError") return "timeout";
  if (!(error instanceof ApiError)) return "retry";
  const reason = (error.errorResponse.details as { reason?: unknown } | undefined)?.reason;
  switch (reason) {
    case "template_catalog_changed": return "catalog";
    case "ornn_principal_denied": case "owner_connection_unavailable": case "skill_not_bound": return "access";
    case "pinned_version_mismatch": return "mismatch";
    case "skillset_different_pin": return "different";
    case "skillset_capacity_full": return "full";
    case "skills_revision_conflict": return "revision";
  }
  if (error.errorResponse.error === "security_readiness_unavailable" || error.status === 503) return "unavailable";
  if (kind === "skill" && error.status === 409 && reason === undefined) return "legacy";
  return "retry";
}

/** Abort covers both fetch and body reads; guards also fence fixture transports. */
export async function templateRequest<T>(endpoint: string, controller: AbortController, guard: () => void, options: AssistantHttpRequest = {}, budgetMs = 25_000): Promise<T> {
  const timeout = setTimeout(() => controller.abort(new DOMException("Template request timed out", "TimeoutError")), budgetMs);
  const authorityGuard = () => { guard(); controller.signal.throwIfAborted(); };
  try { return await assistantJson<T>(endpoint, { ...options, signal: controller.signal, authorityGuard }); }
  catch (error) { if (controller.signal.aborted) throw controller.signal.reason; throw error; }
  finally { clearTimeout(timeout); }
}
