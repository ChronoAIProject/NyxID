import { useState } from "react";
import { ShieldCheck } from "lucide-react";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { useInventory, useProposalChange, useReturnToApp, type Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { PlanAgent, Proposal } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { WorkspaceAssignment } from "../workspace-assignment";
import { DecisionButton } from "../workspace-decision-button";
import { Blocked, Problem } from "./common";
import { Additions, RoleInstructions } from "./edit";
import { reviewRetry } from "./labels";
import { Progress } from "./progress";
import { HireTools, TeamAccess } from "./review";

type Props = { card: Proposal; scope: Scope };

function AccessChoices({ card, scope, cancel }: Props & { cancel: () => void }) {
  const inventory = useInventory(scope);
  const change = useProposalChange(scope, card);
  const form = useAppForm({ defaultValues: { agents: card.plan.agents } });
  const agents = form.watch("agents");
  if (inventory.error) return <Problem error={inventory.error} retry={() => void inventory.refetch()} />;
  return <form className="space-y-3" onSubmit={form.handleSubmit(data => change.mutate({ plan: { ...card.plan, agents: data.agents } }))}>
    {agents.map((agent, i) => {
      if (agent.kind === "workspace_agent") return null;
      const update = (next: PlanAgent) => form.setValue(`agents.${i}`, next);
      return <fieldset className="min-w-0 space-y-2" key={agent.ref} disabled={change.isPending}>
        <Label asChild><legend>{agent.name ?? card.agents[i]?.name}</legend></Label>
        {agent.department_id && agent.access && <>
          <WorkspaceAssignment nyxbot={false} department={card.can_choose_department} value={agent.access}
            choose={access => update({ ...agent, access })} />
          <HireTools value={agent.tools ?? "off"} choose={tools => update({ ...agent, tools })} />
        </>}
        <RoleInstructions agent={agent} update={update} original={card.agents[i]?.template_instructions} />
        {agent.kind === "new_specialist" && inventory.data && <Additions agent={agent} inventory={inventory.data} update={update} roleSkills={card.agents[i]?.role_skills} />}
      </fieldset>;
    })}
    {change.error && <Problem error={change.error} />}
    <Button type="submit" disabled={!inventory.data || change.isPending}>{t("Refresh review")}</Button>
    <Button type="button" variant="quiet" disabled={change.isPending} onClick={cancel}>{t("Cancel")}</Button>
  </form>;
}

export function Hire({ card, scope, refresh }: Props & { refresh: () => void }) {
  const change = useProposalChange(scope, card);
  const returnTo = useReturnToApp(scope, card);
  const [editing, edit] = useState(false);
  const draft = card.status === "draft" && card.version === card.current_version && !card.progress;
  const pending = change.isPending;
  const individual = card.plan.agents.some(agent => agent.instructions);
  const canCreate = individual ? card.create_ready && card.can_approve : card.confirm_team;
  const appointOnly = card.plan.agents.every(a => a.kind === "workspace_agent");
  const title = card.plan.coordinator ? t("Appoint coordinator") : t("Add specialists");
  const retry = scope.review && reviewRetry(change.error, change.variables);
  if (scope.review && change.error && !retry) return <Problem error={change.error} retry={refresh} />;
  return <article aria-label={title} className="space-y-3 rounded-[20px] border border-line bg-box p-4 type-secondary shadow-box">
    <header className="space-y-1">
      <h2 className="type-section-heading">{title} · <bdi>{card.audience.name}</bdi></h2>
      {card.prepared_by && <p>{t("Prepared by")} · <bdi>{card.prepared_by}</bdi></p>}
      {card.prepared_by && draft && <p>{t("The connected app sees progress and gets the workspace agent IDs after setup.")}</p>}
    </header>
    {card.progress ? <details>
      <summary className="cursor-pointer type-secondary-emphasis">{t("Reviewed access")}</summary>
      <TeamAccess card={card} owner={scope.owner} />
    </details> : <TeamAccess card={card} owner={scope.owner} pending={pending} review={scope.review}
      confirm={individual && draft && !editing && !card.needs_review && !card.refresh_required && card.payer === scope.owner
        ? body => change.mutate(body) : undefined} />}
    {draft && editing && <AccessChoices card={card} scope={scope} cancel={() => edit(false)} />}
    {draft && !editing && <>
      {card.agents.filter(a => !a.ready).map(a => <Blocked key={a.ref} agent={a} />)}
      {card.needs_review && <p role="alert" className="text-ask">{t("The reviewed settings or access changed. Check them before finishing this step.")}</p>}
      {retry && <p role="alert" className="text-ask">{retry}</p>}
      <div data-review-actions className="flex flex-wrap items-center gap-2">
        {!appointOnly && <p className="w-full">{t("NyxID will connect to this workspace if needed to manage agents and run and create work.")}</p>}
        {card.needs_review || card.refresh_required
          ? <Button disabled={pending} onClick={() => change.mutate({ plan: card.plan })}>{t("Refresh review")}</Button>
          : <DecisionButton review={scope.review} disabled={pending || !canCreate || card.payer !== scope.owner}
              onClick={() => change.mutate({
                confirm_coordinator: true, ...(!individual && { confirm_team: true }), start_goal: false,
                ...(card.plan.agents.some(a => a.tools) && { confirm_hire_access: true }),
              })}>
              <ShieldCheck />{appointOnly ? t("Appoint coordinator") : card.plan.coordinator ? t("Share and appoint") : t("Create and share")}
            </DecisionButton>}
        {!appointOnly && <Button variant="quiet" disabled={pending} onClick={() => edit(true)}>
          {card.plan.agents.some(a => a.kind === "new_specialist") ? t("Edit access") : t("Edit instructions")}
        </Button>}
        <DecisionButton review={scope.review} variant={scope.review ? "deny" : "text"} disabled={pending} onClick={() => change.mutate({ stop: true })}>{t("Decline")}</DecisionButton>
      </div>
    </>}
    {card.progress && <Progress card={card} scope={scope} refresh={refresh} />}
    {card.can_return && <Button variant="quiet" disabled={returnTo.isPending} onClick={() => returnTo.mutate()}>
      {t("Return to the connected app")}
    </Button>}
    {returnTo.error && <p role="alert" className="text-ask">{t("The return address is unavailable.")}</p>}
    {!scope.review && change.error && <Problem error={change.error} retry={refresh} />}
  </article>;
}
