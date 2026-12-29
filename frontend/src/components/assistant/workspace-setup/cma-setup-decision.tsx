import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { useAppForm } from "@/components/ui/form";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { guard, cardKey, pendingKey, type Scope } from "@/hooks/use-workspace-setup";
import type { Proposal } from "@/schemas/workspace-setup";
import { CmaTerms } from "../workspace-cma-agents";
import { date, feedback, when } from "../workspace-cma-link";

const review = z.object({
  workspace: z.string(), agent: z.string(), agent_name: z.string().max(256), workspace_name: z.string().max(256),
  preset: z.enum(["guarded", "autonomous"]), review: z.string().length(64), can_confirm: z.boolean(),
  connects: z.boolean().optional(), closed: z.boolean(), stopping: z.boolean(), now: date, active_until: date.nullable(), digest: z.string(), version: z.number(),
});
const done = z.object({ linked: z.literal(true), until: date });
type Props = { card: Proposal; scope: Scope; index: number };

export function CmaSetupDecision({ card, scope, index }: Props) {
  const client = useQueryClient();
  const { register, watch, setValue, handleSubmit } = useAppForm({ defaultValues: { consent: "", days: "30" } });
  const path = "/assistant/nyxagent/workspaces/proposals/" + encodeURIComponent(card.proposal_id) + "/cma/" + index;
  const authorityGuard = () => guard(scope);
  const current = cardKey(scope, card.proposal_id);
  const query = useQuery({
    queryKey: [...current, card.digest, "cma", index], retry: false, gcTime: 0, staleTime: Infinity,
    refetchOnWindowFocus: false, refetchOnReconnect: false,
    queryFn: async ({ signal }) => {
      const view = review.parse(await assistantJson(path, { signal, authorityGuard, reportErrors: false }));
      if (view.workspace !== card.progress?.workspace_id || view.agent !== card.agents[index]?.id ||
          view.digest !== card.digest || view.version !== card.version || view.preset !== card.agents[index]?.cma_preset)
        throw new Error("412");
      return view;
    },
  });
  const confirm = useMutation({
    retry: false, gcTime: 0,
    mutationFn: async (body: object) => done.parse(await assistantJson(path, { method: "POST", body, authorityGuard, reportErrors: false })),
    onSettled: async () => {
      await Promise.all([current, pendingKey(scope)].map(queryKey => client.invalidateQueries({ queryKey })));
    },
  });
  const row = query.data;
  if (query.isError || confirm.isError) return <div role="alert" className="space-y-2 type-body">
    <p>{feedback(query.error ?? confirm.error)}</p>
    <Button variant="secondary" onClick={() => { confirm.reset(); setValue("consent", ""); void query.refetch(); }}>{t("Refresh")}</Button>
  </div>;
  if (confirm.isSuccess) return <p role="status">{t("Linked, waiting for CMA")}</p>;
  if (!row) return <p role="status">{t("Loading…")}</p>;
  const expires = row.active_until ?? new Date(Date.parse(row.now) + Number(watch("days")) * 86_400_000).toISOString();
  const busy = confirm.isPending || query.isFetching;
  return <form className="space-y-3 rounded-xl border border-line bg-box p-4 type-body" onSubmit={handleSubmit(({ consent }) => {
    if (row.can_confirm && consent === row.review && !busy)
      confirm.mutate({ review: row.review, ...(!row.active_until && { expires_at: expires }) });
  })}>
    <h3 className="type-section-heading"><bdi>{row.agent_name}</bdi> · <bdi>{row.workspace_name}</bdi></h3>
    <CmaTerms preset={row.preset} connects={row.can_confirm && row.connects} />
    {row.can_confirm ? <>
      {!row.active_until && <Label className="block space-y-1">
        <span>{t("Permission lasts for")}</span>
        <NativeSelect {...register("days")} disabled={busy}>
          <option value="30">{t("30 days")}</option><option value="14">{t("14 days")}</option>
          <option value="7">{t("7 days")}</option><option value="1">{t("1 day")}</option>
        </NativeSelect>
      </Label>}
      <p>{t("Permission ends {{date}}.", { date: when(expires) })}</p>
      <Label className="flex items-start gap-2">
        <Checkbox checked={watch("consent") === row.review} disabled={busy}
          onCheckedChange={value => setValue("consent", value === true ? row.review : "")} />
        <span>{t("Use these rules in this workspace.")}</span>
      </Label>
      <Button type="submit" disabled={watch("consent") !== row.review || busy}>
        {row.active_until ? t("Use existing permission") : t("Link agent")}
      </Button>
    </> : <p>{row.stopping ? t("Being stopped") : row.closed
      ? t("This agent can’t be linked to this workspace again. Choose another agent.")
      : t("The agent or its permission changed. Refresh and check again.")}</p>}
  </form>;
}
