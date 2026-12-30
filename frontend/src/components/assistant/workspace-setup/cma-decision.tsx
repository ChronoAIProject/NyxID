import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Label } from "@/components/ui/label";
import { Checkbox } from "@/components/ui/checkbox";
import { Button } from "@/components/ui/button";
import { useAuthStore } from "@/stores/auth-store";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { CmaTerms } from "../workspace-cma-agents";
import { actions, feedback, result, when, knownLink, ending } from "../workspace-cma-link";

const preview = z.object({
  conversation: z.string().max(128),
  agent_name: z.string().max(256), workspace_name: z.string().max(256),
  agent: z.string().max(256), workspace: z.string().max(64),
  preset: z.enum(["guarded", "autonomous"]).nullable(),
  action: z.enum(["link", "renew", "stop", "unlink"]),
  expires_at: z.string().datetime({ offset: true }).nullable(),
  closed: z.boolean().optional(), stopping: z.boolean().optional(), unavailable: z.boolean().optional(),
  connects: z.boolean().optional(),
  active_until: z.string().datetime({ offset: true }).nullable(),
  review: z.string().length(64), button: z.boolean(), can_confirm: z.boolean(),
});

function outcome(data: z.infer<typeof result>) {
  return data.share?.state === "cancelled" ? t("Not linked")
    : data.grant?.state === "ended" && data.grant.end?.phase === "stopping" ? t("Being stopped")
    : data.grant?.state === "ended" && data.grant.end?.phase === "done" ? ending(data) ?? t("Stopped taking work")
    : knownLink(data) && data.grant?.state === "active" ? t("Permission ends {{date}}.", { date: when(data.grant.expires_at) })
    : t("Unavailable");
}

type Props = {
  onResult?: (text: string) => void;
  id: string; conversation?: string; deny?: () => Promise<unknown>; disabled?: boolean;
};

// This view is mounted only in the owner's authenticated UI. Neither the
// chat tool nor a continuation can resolve or submit this live review.
export function CmaDecision({ id, conversation, deny, disabled, onResult }: Props) {
  const owner = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  const client = useQueryClient();
  const [declining, decline] = useState(false);
  const [accepted, accept] = useState<string>();
  const [failed, fail] = useState(false);
  const path = "/assistant/nyxagent/workspaces/cma-agents/" + encodeURIComponent(id);
  const authorityGuard = () => {
    if (!owner || owner !== useAuthStore.getState().user?.id || revision !== getAssistantIdentityRevision())
      throw new Error("403");
  };
  const review = useQuery({
    queryKey: ["workspace-cma-review", owner, conversation, revision, id],
    enabled: !!owner, retry: false, gcTime: 0, staleTime: Infinity,
    refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: async ({ signal }) => {
      const data = preview.parse(await assistantJson(path, { signal, authorityGuard, reportErrors: false }));
      if (data.button !== !deny || (conversation && data.conversation !== conversation)) throw new Error("403");
      return data;
    },
  });
  const submit = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (digest: string) => result.parse(await assistantJson(path, {
      method: "POST", body: { review: digest }, authorityGuard, reportErrors: false,
    })),
    onSuccess: data => onResult?.(outcome(data)),
    onSettled: async () => {
      if (owner && deny && review.data) {
        await client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(owner, review.data.conversation) });
        await client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(owner) });
      }
    },
  });
  const row = review.data;
  const busy = declining || disabled || submit.isPending;
  const declineButton = deny && <Button variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  if (submit.isError) return <p role="alert" className="type-body">{feedback(submit.error)}</p>;
  if (submit.isSuccess) return <p role="status" className="type-body">
    {outcome(submit.data)}
  </p>;
  if (review.isError || failed) return <div role="alert" className="space-y-2 type-body">
    <p>{feedback(review.error)}</p>{declineButton}
    <Button disabled={busy} onClick={() => { fail(false); void review.refetch(); }}>{t("Refresh")}</Button>
  </div>;
  if (!row) return <p role="status">{t("Loading…")}</p>;
  const giving = row.action === "link" || row.action === "renew";
  return <section className="space-y-3 rounded-xl border border-line bg-box p-4 type-body [overflow-wrap:anywhere]">
    <h3 className="type-section-heading"><bdi>{row.agent_name}</bdi> · <bdi>{row.workspace_name}</bdi></h3>
    {giving && row.expires_at && row.can_confirm ? <>
      <CmaTerms preset={row.preset} connects={row.connects} />
      {row.can_confirm && <Label className="flex items-start gap-2">
        <Checkbox disabled={busy || !row.preset} checked={accepted === row.review}
          onCheckedChange={value => accept(value === true ? row.review : undefined)} />
        <span>{t("Use these rules in this workspace.")}</span>
      </Label>}
      <p>{t("Permission ends {{date}}.", { date: when(row.expires_at) })}</p>
    </> : !giving && deny && <p>{row.action === "unlink" ? t("Unlinking stops current work and removes the link to this workspace. The agent stays in CMA.")
        : t("This stops current work. The agent stays linked until you unlink it.")}</p>}
    {row.unavailable ? <p>{t("Unavailable")}</p> : !row.can_confirm && <p>{row.stopping ? t("Being stopped")
      : row.closed ? t("This agent can’t be linked to this workspace again. Choose another agent.")
      : giving && row.active_until
      ? t("Permission ends {{date}}. You can renew after it ends or after you choose Stop taking work. Stopping interrupts ongoing work.", { date: when(row.active_until) })
      : t("The agent or its permission changed. Refresh and check again.")}</p>}
    <div className="flex flex-wrap gap-2">
      {row.can_confirm && <Button disabled={busy || (giving && (!row.preset || accepted !== row.review))} variant={giving ? "primary" : "destructive"}
        onClick={() => submit.mutate(row.review)}>{actions()[row.action]}</Button>}
      {declineButton}
    </div>
  </section>;
}
