import { useContext, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { useWorkspaceRead, useWorkspaceChange, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { ApiError } from "@/lib/api-error";
import { creditsFromMicros, refusedMaximum } from "@/lib/assistant/workspace-spend";
import { unlimitedStarts } from "@/hooks/use-workspace-starts";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { workspaceId } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { useCardTranslation } from "./card-language";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";

const amount = z.string().regex(/^[0-9]{1,10}(?:[.][0-9]{1,6})?$/);
const settings = z.object({ starts: z.number().int().nonnegative(), spend: z.object({ goal: amount, period: amount }) });
const base = z.object({
  workspace: workspaceId, name: z.string(), conversation: z.string(), button: z.boolean(),
  seconds: z.number().int().positive(),
});
const count = z.number().int().nonnegative();
const split = z.object({ max_depth: count, max_children: count });
const usage = z.union([
  z.object({ before: settings, after: settings }),
  z.object({ previous: count, starts: count }),
]);
const preview = base.and(z.union([
  z.object({ split_before: split, split_after: split, agent_limits: split, usage }),
  usage,
]));
type Props = { onResult?: (text: string) => void; proposal: string; conversation?: string; disabled?: boolean; deny?: () => Promise<unknown> };

function Review({ session, proposal, conversation, deny, disabled, onResult }: Props & { session: Session }) {
  const { t } = useCardTranslation();
  const client = useQueryClient();
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const query = useWorkspaceRead({ ...session, view: "start_limit", filters: { proposal } }, preview, { staleTime: Infinity });
  const row = query.data;
  const multiple = row && !("previous" in row);
  const success = multiple ? t("Workspace limits changed.") : t("Start limit changed.");
  const submit = useWorkspaceChange(session, { onConfirmed: () => onResult?.(success) });
  const busy = useContext(DecisionCardInteractionBlocked) || disabled || declining || submit.isPending || query.isFetching;
  if (submit.isSuccess) return <p role="status">{success}</p>;
  if (query.isPending) return <p role="status">{t("Loading…")}</p>;
  const cancel = deny && <Button variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  if (query.isError || !row || row.button !== !deny || (row.button && row.conversation !== conversation) || submit.isError) {
    const error = submit.error instanceof ApiError ? submit.error.errorResponse : undefined;
    const maximum = error && refusedMaximum(error);
    return <><p role="alert">{error?.error === "limit_spend_ceiling"
      ? <>{t("The spending limit for this period is too high. Choose a lower amount.")}{" "}
        {maximum != null && t("Maximum for this period is {{amount}} credits.", { amount: creditsFromMicros(maximum) })}</>
      : t("Check the current limits in Workspace settings before trying again.")}</p>{cancel}</>;
  }
  const changes = "usage" in row ? row.usage : row;
  const spending = "before" in changes ? changes : undefined;
  const starts = "before" in changes ? [changes.before.starts, changes.after.starts] : [changes.previous, changes.starts];
  return <section className="space-y-2">
    <p className="type-body-strong"><bdi>{row.name}</bdi></p>
    {"usage" in row && (["max_depth", "max_children"] as const).map(field => {
      const before = row.split_before[field];
      const after = row.split_after[field];
      if (before === after) return null;
      const limit = row.agent_limits[field];
      return <div key={field}>
        <p>{field === "max_depth" ? t("Levels below a goal") : t("Parts of one step")} · {before} → {after}</p>
        {after > limit && <p>{field === "max_depth"
          ? t("NyxID agents can split work into at most {{limit}} levels below a goal.", { limit })
          : t("NyxID agents can create at most {{limit}} parts per step.", { limit })}</p>}
      </div>;
    })}
    {starts[0] !== starts[1] && <>
      <p>{row.seconds === 86400 ? t("Starts in 24 hours") : t("Starts in {{seconds}} seconds", { seconds: row.seconds })} · {starts.map(n => n < unlimitedStarts ? n : t("No limit")).join(" → ")}</p>
      <p>{t("Each run and each question to an agent counts as one start. Raising this limit can increase costs.")}</p>
    </>}
    {spending && <>
      {spending.before.spend.goal !== spending.after.spend.goal &&
        <p>{t("Credits per goal")} · {spending.before.spend.goal} → {spending.after.spend.goal}</p>}
      {spending.before.spend.period !== spending.after.spend.period &&
        <p>{row.seconds === 86400 ? t("Credits in 24 hours") : t("Credits in {{seconds}} seconds", { seconds: row.seconds })} · {spending.before.spend.period} → {spending.after.spend.period}</p>}
      <p>{t("These limits pause new starts. Costs reported later can take the total higher.")}</p>
    </>}
    {failed && <p role="alert">{t("Try again")}</p>}
    <div className="flex flex-wrap gap-2">
      {cancel}
      <Button disabled={busy} onClick={() => submit.mutate({ kind: "start_limit", proposal }, {
        onSuccess: () => {
          if (deny) {
            void client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(session.user, row.conversation) });
            void client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(session.user) });
          }
        },
      })}>{multiple ? t("Change workspace limits") : t("Change start limit")}</Button>
    </div>
  </section>;
}

export function StartLimitDecision(props: Props) {
  const { language } = useCardTranslation();
  const user = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  if (!user) return null;
  return <div lang={language} className="space-y-3 rounded-xl border border-line bg-box p-4 type-body">
    <Review key={JSON.stringify([user, revision, props.proposal])} session={{ user, revision }} {...props} />
  </div>;
}
