import { z } from "zod";
import { ApiError } from "@/lib/api-error";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";

export const date = z.string().datetime({ offset: true });
const grant = z.object({
  state: z.enum(["active", "ended"]), expires_at: date,
  daily_limit: z.number().nullable(), total_limit: z.number().nullable(),
  used_today: z.number(), used_total: z.number(), resets_at: date,
  end: z.object({
    reason: z.enum(["expired", "revoked", "share_changed", "exhausted"]),
    phase: z.enum(["stopping", "done"]),
  }).nullable(),
});
export const result = z.object({
  share: z.object({ state: z.enum(["active", "cancelled", "closed"]) }).nullable(),
  grant: grant.nullable(),
});
export function when(time: string) {
  return new Date(time).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
}

export function feedback(error: unknown) {
  if (error instanceof ApiError) {
    if (error.errorResponse.error === "cma_not_available" || error.status === 404) return t("Linking CMA agents isn’t available yet.");
    if (error.errorResponse.error === "cma_replaced") return t("Replaced by another agent in this workspace.");
    if (error.errorResponse.error === "workspace_stopped") return t("This workspace is stopped.");
    if (error.status === 403) return t("You don’t have access to this workspace or action.");
    if (error.status === 412) return t("The agent or its permission changed. Refresh and check again.");
    if (error.errorResponse.error === "cma_refused") return t("CMA couldn’t complete the request. Try again later.");
  }
  return t("Couldn’t confirm the status with CMA. Refresh before trying again.");
}

export function actions() {
  return { link: t("Link agent"), renew: t("Renew"), stop: t("Stop taking work"), unlink: t("Unlink") };
}
