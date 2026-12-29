import { z } from "zod";
import { ApiError } from "@/lib/api-error";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";

export const date = z.string().datetime({ offset: true });
const grant = z.object({
  state: z.string().pipe(z.enum(["active", "ended", "unknown"]).catch("unknown")),
  access: z.string().pipe(z.enum(["owner", "unknown"]).catch("unknown")),
  expires_at: date,
  daily_limit: z.number().nullable(), total_limit: z.number().nullable(),
  used_today: z.number(), used_total: z.number(), resets_at: date,
  end: z.object({
    reason: z.string().pipe(z.enum(["expired", "revoked", "share_changed", "exhausted", "removed_from_workspace", "unknown"]).catch("unknown")),
    phase: z.string().pipe(z.enum(["stopping", "done", "unknown"]).catch("unknown")),
  }).nullable(),
});
export const result = z.object({
  share: z.object({ state: z.string().pipe(z.enum(["active", "cancelled", "closed", "unknown"]).catch("unknown")) }).nullable(),
  grant: grant.nullable(),
});

export function knownLink({ share, grant }: z.infer<typeof result>) {
  if (share?.state === "unknown") return false;
  if (!grant) return true;
  if (grant.access !== "owner") return false;
  return grant.state === "active" ? share?.state === "active" && !grant.end
    : grant.state === "ended" && !!grant.end && grant.end.phase !== "unknown";
}

export function ending({ grant }: z.infer<typeof result>) {
  if (grant?.end?.reason === "unknown") return t("Ended");
  if (grant?.end?.reason === "removed_from_workspace" && grant.end.phase === "done")
    return t("This agent is no longer in the workspace. Share it again to continue.");
}

export function when(time: string) {
  return new Date(time).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
}

export function connectionNotice(reason: string) {
  switch (reason) {
    case "connection_admin": return t("An administrator has to connect CMA to this workspace first.");
    case "connection_disabled": return t("The CMA connection to this workspace is disabled.");
    case "connection_failed": return t("Couldn’t connect CMA to this workspace. Refresh and try again.");
    case "cma_not_available": return t("Linking CMA agents isn’t available yet.");
    case "workspace_stopped": return t("This workspace is stopped.");
  }
}

export function feedback(error: unknown) {
  if (error instanceof ApiError) {
    const notice = connectionNotice(error.errorResponse.error);
    if (notice) return notice;
    if (error.status === 404) return t("Linking CMA agents isn’t available yet.");
    if (error.errorResponse.error === "cma_replaced") return t("Replaced by another agent in this workspace.");
    if (error.status === 403) return t("You don’t have access to this workspace or action.");
    if (error.status === 412) return t("The agent or its permission changed. Refresh and check again.");
    if (error.errorResponse.error === "cma_refused") return t("CMA couldn’t complete the request. Try again later.");
  }
  return t("Couldn’t confirm the status with CMA. Refresh before trying again.");
}

export function actions() {
  return { link: t("Link agent"), renew: t("Renew"), stop: t("Stop taking work"), unlink: t("Unlink") };
}
