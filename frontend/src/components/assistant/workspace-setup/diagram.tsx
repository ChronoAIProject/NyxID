import { ChevronRight, CheckCircle2, ArrowRightLeft } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ACCESS_MODE_LABEL } from "@/lib/assistant/nyxbot-labels";
import { useProposal, type Scope } from "@/hooks/use-workspace-setup";
import type { Proposal } from "@/schemas/workspace-setup";
import { focus, card as box } from "../workspace-map/canvas";
import { Avatar, TeamDiagram } from "../workspace-map/team";
import { useCardView } from "../workspace-map/view";
import { AssistantButton as Button } from "../ui/button";
import { kindName } from "./labels";

export function Diagram({ card, review }: { card: Proposal; review: (ref: string) => void }) {
  const view = useCardView();
  const { outline } = view;
  const { plan } = card;
  const rows = new Map(card.agents.map(a => [a.ref, a]));
  return <div className="border-y border-line bg-quiet/60 px-3 md:px-0">
    <TeamDiagram {...view} data={{
      name: plan.name, coordinator: plan.coordinator,
      departments: plan.departments.map((d, i) => ({ ...d, id: String(i) })),
      agents: card.agents.map(a => ({
        id: a.ref, name: card.open_roles?.find(r => r.ref === a.ref)?.title ?? a.name,
        role: a.open ? t("Open role") : kindName(a.kind), task: a.job,
        kind: a.kind === "nyxbot" ? "nyxbot" : "specialist",
      })),
    }} compactAgent={(agent, badge, also) => {
      const row = rows.get(agent.id)!;
      const mode = row.mode && row.mode !== "nyxmode" ? ACCESS_MODE_LABEL[row.mode] : "";
      const label = mode || (!badge && agent.role);
      return <button type="button" className={`assistant-ui ${box} ${focus} flex h-full w-full cursor-pointer items-center gap-2.5 px-3 py-2 text-left hover:bg-overlay ${row.ready ? "" : "border-ask!"}`}
        onClick={() => review(agent.id)}>
        <Avatar agent={agent} />
        <span className="min-w-0 flex-1">
          <span className="flex flex-wrap items-center gap-1.5">
            <span title={agent.name} className={`type-body-strong ${outline ? "" : "truncate"}`}>{agent.name}</span>
            {badge && <span className="shrink-0 rounded-md bg-lilac-soft px-1.5 type-group-label text-violet-deep">{badge}</span>}
            {label && <span className={`shrink-0 rounded-md px-1 type-group-label ${mode ? "bg-quiet" : ""} ${row.ready ? "text-text-tertiary" : "text-ask"}`}>{label}</span>}
          </span>
          <span className={`block type-secondary text-muted-foreground ${outline ? "" : "truncate"}`} title={agent.task}>{agent.task}</span>
          {row.instructions_too_long && <span className="block type-secondary text-ask">{t("Template instructions are too long. Shorten them to 8,000 characters to use them.")}</span>}
          {also && <span className={`block type-secondary text-text-tertiary ${outline ? "" : "truncate"}`} title={also}>{t("Also in {{name}}", { name: also })}</span>}
        </span>
        {card.confirmed_agents.includes(agent.id)
          ? <><CheckCircle2 className="size-4 shrink-0 text-done" /><span className="sr-only">{t("Confirmed")}</span></>
          : <ChevronRight className="size-4 shrink-0 text-text-tertiary" />}
      </button>;
    }} />
  </div>;
}

function differences(card: Proposal, previous?: Proposal) {
  const fields = {
    name: t("Workspace name"), key_prefix: t("Key prefix"), goal: t("Goal"),
    organization_id: t("People with access"), departments: t("Departments"),
    coordinator: t("Coordinator"), agents: t("Agents"),
  };
  const changes: string[] = [];
  if (previous && previous.daily_starts !== card.daily_starts) changes.push(t("Daily limit"));
  for (const field of card.changes) {
    if (previous && field === "departments") {
      const count = changes.length;
      const departments = new Map(previous.plan.departments.map(d => [d.name, d]));
      for (const department of card.plan.departments) {
        const before = departments.get(department.name);
        if (!before) changes.push(t("Added {{name}}", { name: department.name }));
        else if (before.lead !== department.lead || before.agents.join() !== department.agents.join() ||
          before.description !== department.description || before.instructions !== department.instructions)
          changes.push(t("Updated {{name}}", { name: department.name }));
        departments.delete(department.name);
      }
      for (const name of departments.keys()) changes.push(t("Removed {{name}}", { name }));
      if (changes.length > count) continue;
    }
    if (previous && field === "coordinator") {
      const chief = (p: Proposal) => p.agents.find(a => a.ref === p.plan.coordinator)!.name;
      changes.push(t("{{name}} changed from {{from}} to {{to}}", {
        name: fields.coordinator, from: chief(previous), to: chief(card),
      }));
      continue;
    }
    if (field === "agents" && previous) {
      const before = new Map(previous.agents.map(a => [a.ref, a]));
      const agents: string[] = [];
      for (const agent of card.agents) {
        const old = before.get(agent.ref);
        before.delete(agent.ref);
        if (!old) agents.push(t("Added {{name}}", { name: agent.name }));
        else if (old.kind !== agent.kind) agents.push(t("{{name}} changed from {{from}} to {{to}}", {
          name: agent.name, from: kindName(old.kind), to: kindName(agent.kind),
        }));
        else if (JSON.stringify(old) !== JSON.stringify(agent) ||
          previous.plan.agents.find(a => a.ref === agent.ref)?.instructions !== card.plan.agents.find(a => a.ref === agent.ref)?.instructions)
          agents.push(t("Updated {{name}}", { name: agent.name }));
      }
      for (const old of before.values()) agents.push(t("Removed {{name}}", { name: old.name }));
      if (agents.length) { changes.push(...agents); continue; }
    }
    if (previous && (field === "name" || field === "key_prefix")) {
      changes.push(t("{{name}} changed from {{from}} to {{to}}", {
        name: fields[field], from: previous.plan[field], to: card.plan[field],
      }));
    } else changes.push(t("Updated {{name}}", { name: fields[field] }));
  }
  return changes.join(" · ") || t("No changes");
}

export function Changes({ card, scope, view }: { card: Proposal; scope: Scope; view: () => void }) {
  const previous = useProposal(scope, card, card.version - 1);
  return <div className="mt-3 flex flex-wrap items-center gap-2 border-t border-line pt-2 type-secondary text-muted-foreground">
    <ArrowRightLeft className="size-4" />
    <span className="min-w-32 flex-1">{differences(card, previous.data)}</span>
    <Button variant="text" onClick={view}>{t("View draft {{version}}", { version: card.version - 1 })}</Button>
  </div>;
}
