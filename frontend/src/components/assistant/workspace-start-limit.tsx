import { useContext, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { useWorkspaceRead, useWorkspaceChange, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { unlimitedStarts } from "@/hooks/use-workspace-starts";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { workspaceId } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { useCardTranslation } from "./card-language";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";

const preview = z.object({
  workspace: workspaceId, name: z.string(), conversation: z.string(), button: z.boolean(),
  previous: z.number().int().nonnegative(), starts: z.number().int().positive(), seconds: z.number().int().positive(),
});
type Props = { onResult?: (text: string) => void; proposal: string; conversation?: string; disabled?: boolean; deny?: () => Promise<unknown> };

function Review({ session, proposal, conversation, deny, disabled, onResult }: Props & { session: Session }) {
  const { t } = useCardTranslation();
  const client = useQueryClient();
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const query = useWorkspaceRead({ ...session, view: "start_limit", filters: { proposal } }, preview, { staleTime: Infinity });
  const submit = useWorkspaceChange(session, { onConfirmed: () => onResult?.(t("Start limit changed.")) });
  const busy = useContext(DecisionCardInteractionBlocked) || disabled || declining || submit.isPending || query.isFetching;
  const row = query.data;
  if (submit.isSuccess) return <p role="status">{t("Start limit changed.")}</p>;
  if (query.isPending) return <p role="status">{t("Loading…")}</p>;
  const cancel = deny && <Button variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  if (query.isError || !row || row.button !== !deny || (row.button && row.conversation !== conversation) || submit.isError) {
    return <><p role="alert">{t("Check the current start limit in Workspace settings before trying again.")}</p>{cancel}</>;
  }
  return <section className="space-y-2">
    <p className="type-body-strong"><bdi>{row.name}</bdi></p>
    <p>{row.seconds === 86400 ? t("Starts in 24 hours") : t("Starts in {{seconds}} seconds", { seconds: row.seconds })} · {[row.previous, row.starts].map(n => n < unlimitedStarts ? n : t("No limit")).join(" → ")}</p>
    <p>{t("Each run and each question to an agent counts as one start. Raising this limit can increase costs.")}</p>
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
      })}>{t("Change start limit")}</Button>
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
