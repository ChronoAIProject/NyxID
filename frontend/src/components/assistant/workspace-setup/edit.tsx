import { dailyStarts, startsRange, unlimitedStarts } from "@/hooks/use-workspace-starts";
import { useEffect, useId, useState, type ReactNode } from "react";
import { Plus, X } from "lucide-react";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { NativeSelect } from "@/components/ui/native-select";
import { Label } from "@/components/ui/label";
import { ASSISTANT_AGENT_NAME } from "@/schemas/assistant-nyxagent";
import { useAppForm } from "@/components/ui/form";
import { SheetTitle } from "@/components/ui/sheet";
import { PlanIssue, useInventory, type Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { z } from "zod";
import type { Inventory, Plan, PlanAgent, Proposal, RoleSkill, templateContent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { canAddSkill, failure, kindName, reasonText, skillLabel } from "./labels";
import { Problem } from "./common";
import { WorkspaceAssignment } from "../workspace-assignment";
import { Modes } from "./review";

const field = "mt-1 rounded-xl border-line-strong bg-field";
const check = "flex cursor-pointer items-start gap-2 py-1 [&_input]:mt-1 [&_input]:accent-violet-deep";

function toggle(ids: string[], id: string) {
  return ids.includes(id) ? ids.filter(value => value !== id) : [...ids, id];
}

export function RoleInstructions({ agent, update, original }: {
  agent: PlanAgent; update: (agent: PlanAgent) => void; original?: string;
}) {
  const text = agent.instructions ?? original ?? "";
  const scope = useId();
  return <>
    <Label className="block">{t("Private instructions for this workspace")}
      <Textarea className={field} dir="auto" rows={4} value={text} aria-describedby={scope}
        onChange={e => update({ ...agent, instructions: e.target.value })} />
    </Label>
    <p id={scope} className="type-secondary text-muted-foreground">{t("These instructions apply to assigned work and don’t yet cover reviews.")}</p>
    {Array.from(text).length > 8000 && <p role="alert" className="type-secondary text-ask">
      {agent.instructions === undefined ? t("Template instructions are too long. Shorten them to 8,000 characters to use them.") : t("Use at most {{limit}} characters.", { limit: 8000 })}
    </p>}
  </>;
}

export function Additions({ agent, inventory, update, problem: issue, roleSkills = [], selectedSkills = agent.skill_ids }: {
  selectedSkills?: string[];
  roleSkills?: RoleSkill[];
  problem?: PlanIssue;
  agent: PlanAgent; inventory: Inventory; update: (a: PlanAgent) => void;
}) {
  // An index from the last submission must not move to a different
  // operation when the person removes the rejected one.
  const [corrected, setCorrected] = useState<PlanIssue>();
  const problem = issue === corrected ? undefined : issue;
  const failed = problem?.path.match(/\.services\[(\d+)\]\.endpoint_ids\[(\d+)\]$/);
  const existing = inventory.agents.find(a => agentKey(a) === agentKey(agent))?.existing;
  const choices = new Map(inventory.skills.map(s => [s.id, { id: s.id, name: s.name, label: s.name + " · " + s.version }]));
  for (const skill of roleSkills) {
    if (!skill.id || skill.state === "missing") continue;
    const ambiguous = roleSkills.some(s => s.name === skill.name && s.id !== skill.id);
    const label = skillLabel(skill) + (ambiguous ? " · " + skill.id : "");
    choices.set(skill.id, { id: skill.id, name: skill.name, label });
  }
  const skills = [...choices.values()].filter(s => canAddSkill(existing?.skills ?? [], s));
  const machines = inventory.machines.filter(m => !existing?.machines.some(x => x.id === m.id));
  const services = inventory.services.filter(s => !existing?.services.some(x => x.id === s.id));
  const hint = (key: string) => problem && (problem.path.endsWith("." + key) || problem.path.includes("." + key + ".")) && <span role="alert" className="block text-ask">{failure(problem)}</span>;
  const missing = (key: "machine_ids" | "skill_ids", available: { id: string }[]) =>
    agent[key].map((id, i) => !available.some(item => item.id === id) && <div key={id}>
      {hint(key + "[" + i + "]")}
      <Button variant="quiet" onClick={() => update({ ...agent, [key]: toggle(agent[key], id) })}>
        {t("Remove unavailable selection")}
      </Button>
    </div>);
  return <details open={problem ? true : undefined}>
    <summary className="cursor-pointer py-2 type-body-strong">{t("Additional access")}</summary>
    <p className="mb-2 type-secondary text-muted-foreground">{t("Existing access stays in place. Review the new draft before confirming.")}</p>
    {agent.kind !== "nyxbot" && <>
      <p className="type-secondary-emphasis">{t("Services")}</p>{hint("services")}
      {agent.services.map((grant,i) => {
        const service = services.find(s => s.id === grant.id);
        if (service && !grant.endpoint_ids?.some(id => !service.operations.some(op => op.id === id))) return null;
        return <div key={grant.id}>
          {!service && hint("services[" + i + "]")}
          <Button variant="quiet" onClick={() => update({ ...agent, services: agent.services.filter(s => s.id !== grant.id) })}>
            {t("Remove unavailable selection")}
          </Button>
        </div>;
      })}
      {services.map(service => {
        const grant = agent.services.find(s => s.id === service.id);
        const rejected = failed && grant && agent.services[Number(failed[1])] === grant
          ? grant.endpoint_ids?.[Number(failed[2])] : undefined;
        const change = (all: boolean, ids: string[] = []) => {
          if (failed) setCorrected(problem);
          const rest = agent.services.filter(s => s.id !== service.id);
          if (all || ids.length) rest.push(all ? { id: service.id } : { id: service.id, endpoint_ids: ids });
          update({ ...agent, services: rest });
        };
        const all = !!grant && !grant.endpoint_ids;
        return <fieldset key={service.id} className="min-w-0 py-1">
          <Label asChild><legend>{service.name}</legend></Label>
          {grant && !service.operations.some(op => op.id === rejected) && hint("services[" + agent.services.indexOf(grant) + "]")}
          <Label className={check}><input type="checkbox" checked={all} onChange={() => change(!all)} />{t("All operations")}</Label>
          {service.operations.map(op => <Label className={check} key={op.id}>
            <input type="checkbox" disabled={all} checked={all || !!grant?.endpoint_ids?.includes(op.id)}
              onChange={() => change(false, toggle(grant?.endpoint_ids ?? [], op.id))} />
            <span>{op.name} · {op.method} {op.path}
              {problem && op.id === rejected && <span role="alert" className="block text-ask">{failure(problem)}</span>}
            </span>
          </Label>)}
        </fieldset>;
      })}
      {!services.length && t("None")}
      <p className="mt-2 type-secondary-emphasis">{t("Machines")}</p>{hint("machine_ids")}
      {missing("machine_ids", machines)}
      {machines.map(m => <Label className={check} key={m.id}>
        <input type="checkbox" checked={agent.machine_ids.includes(m.id)}
          onChange={() => update({ ...agent, machine_ids: toggle(agent.machine_ids, m.id) })} />{m.name}{hint("machine_ids[" + agent.machine_ids.indexOf(m.id) + "]")}
      </Label>)}
      {!machines.length && t("None")}
    </>}
    <p className="mt-2 type-secondary-emphasis">{t("Skills")}</p>{hint("skill_ids")}
    {missing("skill_ids", skills)}
    {skills.map(s => <Label className={check} key={s.id}>
      <input type="checkbox" checked={selectedSkills.includes(s.id)}
        onChange={() => {
          const ids = toggle(selectedSkills, s.id).filter(id => id === s.id || choices.get(id)?.name !== s.name);
          update({ ...agent, skill_ids: ids });
        }} />
      <bdi className="[overflow-wrap:anywhere]">{s.label}</bdi>{hint("skill_ids[" + agent.skill_ids.indexOf(s.id) + "]")}
    </Label>)}
    {!skills.length && t("None")}
  </details>;
}

function agentKey(a: Pick<PlanAgent, "kind" | "id">) {
  return a.kind + ":" + a.id;
}

type Content = z.infer<typeof templateContent>;
type Role = Content["plan"]["agents"][number];
type Team<A> = Pick<Plan, "coordinator" | "departments"> & { agents: A[] };

function validReporting(plan: Team<{ ref: string }>) {
  const remaining = new Set(plan.agents.map(a => a.ref));
  while (remaining.size) {
    const reports = new Set(plan.departments.flatMap(d => remaining.has(d.lead) ? d.agents : []));
    if (remaining.size === reports.size) return false;
    for (const ref of remaining) if (!reports.has(ref)) remaining.delete(ref);
  }
  return true;
}

function vacant(agent: PlanAgent, card: Proposal) {
  return agent.kind === "connected" && !agent.id && agent.name === undefined ? card.open_roles?.find(r => r.ref === agent.ref) : undefined;
}

function previewSkills(card: Proposal, agents: PlanAgent[], agent: PlanAgent) {
  if (agent.kind !== "new_specialist" || agent.skill_ids.length) return agent.skill_ids;
  let remaining = 16 - agents.reduce((total, a) => total + a.skill_ids.length, 0);
  for (const a of agents) {
    if (remaining <= 0) break;
    if (a.kind !== "new_specialist" || a.skill_ids.length) continue;
    const role = card.agents.find(r => r.ref === a.ref && r.open);
    const defaults = role?.role_skills?.flatMap(s => s.state === "not_selected" && s.id ? [s.id] : []) ?? [];
    if (a === agent) return defaults.slice(0, remaining);
    remaining -= defaults.length;
  }
  return [];
}

function validate(plan: Plan, card: Proposal) {
  if (!plan.name.trim() || plan.agents.some(a => !a.job.trim()))
    return t("Enter a workspace name and a job for each agent.");
  if (plan.agents.some(a => Array.from(a.job.trim()).length > 2000))
    return t("Enter a one-line job of up to 2,000 characters.");
  if (plan.agents.some(a => a.kind === "connected" && !a.id && !a.name?.trim() && !vacant(a, card))) return t("Enter an agent name.");
  const handles = plan.agents.filter(a => !a.id && a.kind !== "connected").map(a => a.name?.toLowerCase() ?? "");
  if (handles.some(name => !ASSISTANT_AGENT_NAME.test(name)) || new Set(handles).size !== handles.length)
    return t("Use a unique handle of 1–32 letters, numbers or hyphens. Start with a letter or number.");
  const names = plan.departments.map(d => d.name.trim().toLowerCase());
  if (names.includes("") || new Set(names).size !== names.length || plan.departments.some(d => !d.lead))
    return t("Give each department a different name and choose its lead.");
  if (!validReporting(plan)) return t("Leads cannot report to each other in a loop.");
}

export function Editor({ card, scope, initial, save, pending, error, issue }: {
  card: Proposal; scope: Scope; initial?: string; issue?: Error | null; save: (plan: Plan, daily?: number) => void; pending: boolean; error?: ReactNode;
}) {
  const query = useInventory(scope);
  const form = useAppForm<Plan>({ defaultValues: card.plan });
  const plan = form.watch();
  const [choice, setChoice] = useState<{ ref: string; issue?: Error | null }>({ ref: initial ?? plan.coordinator });
  const rangeId = useId();
  const [daily, setDaily] = useState(String(card.daily_starts ?? 200));
  const invalid = issue instanceof PlanIssue ? issue : undefined;
  const badIndex = invalid?.path.match(/^agents\[(\d+)\]/)?.[1];
  const affected = badIndex === undefined ? undefined : plan.agents[Number(badIndex)]?.ref;
  const selected = choice.issue !== issue && affected ? affected : choice.ref;
  const select = (ref: string) => setChoice({ ref, issue });
  useEffect(() => {
    if (!invalid) return;
    const timer = setTimeout(() => document.querySelector<HTMLElement>('[role="dialog"] [role="alert"]')?.scrollIntoView?.({ block:"nearest" }), 0);
    return () => clearTimeout(timer);
  }, [invalid, affected]);
  const hint = (...fields: string[]) => invalid && fields.some(field => invalid.path === field || invalid.path.startsWith(field + "[")) &&
    <p role="alert" className="type-secondary text-ask">{failure(invalid)}</p>;
  const inventory = query.data;
  if (query.error) return <><SheetTitle>{t("Edit proposal")}</SheetTitle><Problem error={query.error} retry={() => void query.refetch()} /></>;
  if (!inventory) return <SheetTitle>{t("Loading…")}</SheetTitle>;
  const { agents, coordinator } = plan;
  const agent = agents.find(a => a.ref === selected) ?? agents.find(a => a.ref === coordinator)!;
  const prefix = "agents[" + agents.indexOf(agent) + "]";
  const accessIssue = invalid && ["services","skill_ids","machine_ids"].some(key => invalid.path.startsWith(prefix + "." + key)) ? invalid : undefined;
  const source = inventory.agents.find(a => agentKey(a) === agentKey(agent));
  const resolved = card.agents.find(a => a.ref === agent.ref && a.kind === agent.kind && a.id === (agent.id ?? null));
  const external = agent.kind === "connected" || agent.kind === "cma";
  const role = card.open_roles?.find(r => r.ref === agent.ref);
  const open = vacant(agent, card);
  const name = (a: PlanAgent) => a.name || vacant(a, card)?.title || inventory.agents.find(item => agentKey(item) === agentKey(a))?.name || kindName(a.kind);
  const problem = validate(plan, card);
  const update = (a: PlanAgent) => form.setValue("agents", agents.map(item => item.ref === a.ref ? a : item));
  function choose(value: string, replace?: PlanAgent) {
    const existing = inventory?.agents.find(a => agentKey(a) === value);
    const next: PlanAgent = {
      ref: replace?.ref ?? crypto.randomUUID(), job: replace?.job ?? "", services: [], skill_ids: [], machine_ids: [],
      ...(existing ? { kind: existing.kind, id: existing.id } :
        { kind: value === "computer" ? "connected" : "new_specialist", name: replace ? role?.name ?? "" : "" }),
    };
    if (replace) update(next);
    else form.setValue("agents", [...agents, next]);
    select(next.ref);
  }
  function choices(computerOnly = false) {
    return <>
      {inventory?.agents.filter(a => (!computerOnly || a.kind === "connected" || a.kind === "cma") && !agents.some(item => agentKey(item) === agentKey(a)) && (!a.organization || (a.organization.id === plan.organization_id && a.organization.can_publish))).map(a =>
        <option value={agentKey(a)} key={agentKey(a)}>{a.name} · {a.organization ? t("Organization") : kindName(a.kind)}{!a.ready && " · " + t("Cannot take work yet")}</option>)}
      {inventory?.computer_available && <option value="computer">{t("Agent on your computer")}</option>}
      {!computerOnly && <option value="new">{t("New specialist")}</option>}
    </>;
  }
  return <>
    <SheetTitle className="type-section-heading">{t("Edit proposal")}</SheetTitle>
    <form onSubmit={form.handleSubmit(data => {
      if (!problem && !pending) save({
        ...data, name: data.name.trim(), goal: data.goal.trim().replace(/[\r\n\t]+/g, " "),
        agents: data.agents.map(a => ({ ...a, job: a.job.trim() })),
        departments: data.departments.map(d => ({ ...d, name: d.name.trim() })),
      }, card.daily_starts !== undefined ? Number(daily) : undefined);
    })}>
      <fieldset disabled={pending} className="mt-4 min-w-0 space-y-4 type-body">
        <Label className="block">{t("Workspace name")}<Input className={field} maxLength={100} {...form.register("name")} /></Label>
        {hint("name")}
        <Label className="block">{t("Key prefix")}<Input className={field} maxLength={10} {...form.register("key_prefix")} /></Label>
        {hint("key_prefix")}
        {(plan.organization_id || inventory.organizations.length > 0) && <Label className="block">{t("People with access")}
          <NativeSelect className={field} value={plan.organization_id ?? ""} onChange={e => form.setValue("organization_id", e.target.value || null)}>
            <option value="">{t("Only you")}</option>
            {plan.organization_id && !inventory.organizations.some(o => o.id === plan.organization_id) &&
              <option value={plan.organization_id} disabled>{card.audience.name}</option>}
            {inventory.organizations.map(o => <option key={o.id} value={o.id}>{o.name}</option>)}
          </NativeSelect>
        </Label>}
        {hint("organization_id")}
        {card.daily_starts !== undefined && <div className="space-y-1">
          <Label className="block">{t("Starts in 24 hours")}
            {daily !== String(unlimitedStarts) &&
              <Input className={field} aria-describedby={rangeId} type="number" required min={1} max={dailyStarts} step={1} value={daily} onChange={e => setDaily(e.target.value)} />}
          </Label>
          {daily !== String(unlimitedStarts) && <p id={rangeId} className="type-secondary text-muted-foreground">{startsRange(dailyStarts)}</p>}
          <Label className={check}><input type="checkbox" checked={daily === String(unlimitedStarts)}
            onChange={e => setDaily(String(e.target.checked ? unlimitedStarts : 200))} />{t("No limit")}</Label>
        </div>}
        {hint("daily_starts")}
        <Label className="block">{t("Goal")}<Textarea className={field} maxLength={2000} {...form.register("goal")} /></Label>
        {hint("goal")}
        <TeamFields team={plan} name={name} selected={selected} select={select} hint={hint}
          subtitle={a => vacant(a, card) ? t("Open role") : kindName(a.kind)}
          update={patch => {
            if (patch.agents) form.setValue("agents", patch.agents);
            if (patch.departments) form.setValue("departments", patch.departments);
            if (patch.coordinator) form.setValue("coordinator", patch.coordinator);
          }} add={<>
          {agents.length < 32 && <NativeSelect className={field} aria-label={t("Add agent")} value="" onChange={e => choose(e.target.value)}>
            <option value="" disabled>{t("Add agent")}</option>{choices()}
          </NativeSelect>}
          </>}>
        {inventory?.cma_available && <p className="type-secondary">{t("Choose an existing CMA agent or ask NyxBot to create one first.")}</p>}
        {inventory?.cma_incomplete && <p className="type-secondary text-ask">{t("Some CMA agents couldn’t be listed. Ask NyxBot to find yours.")}</p>}
        <div key={agent.ref} className="space-y-3 rounded-2xl border border-line bg-slab p-3">
          <h4 className="type-body-strong">{name(agent)}</h4>
          <NativeSelect className={field} value="" aria-label={t("Replace agent")} onChange={e => choose(e.target.value, agent)}>
            <option value="" disabled>{t("Replace agent")}</option>{choices(role?.needs_computer)}
          </NativeSelect>
          {hint(prefix, prefix+".id", prefix+".kind", prefix+".ref")}
          {!open && agent.kind === "connected" && !agent.id && (inventory?.computer_available ? <Label className="block">{t("Agent name")}
            <Input className={field} value={agent.name ?? ""} maxLength={32} onChange={e => update({ ...agent, name: e.target.value })} />
          </Label> : <p className="type-secondary text-ask">{t("Choose a live personal agent key or ask NyxBot to request one.")}</p>)}
          {!agent.id && agent.kind !== "connected" && <Label className="block">{t("Agent handle")}
            <Input className={field} value={agent.name ?? ""} maxLength={32} onChange={e => update({ ...agent, name: e.target.value })} />
          </Label>}
          {hint(prefix+".name")}
          {agent.kind === "cma" && <p className="type-secondary text-ask">{agent.id
            ? t("You’ll link this agent after the workspace is created.")
            : t("Choose an existing CMA agent or ask NyxBot to create one first.")}</p>}
          {source && !source.ready && <p className="type-secondary text-ask">{reasonText(source.reason)}</p>}
          <Label className="block">{t("Agent job")}<Input className={field} value={agent.job}
            onChange={e => update({ ...agent, job: e.target.value })} /></Label>
          {hint(prefix+".job")}
          {(agent.kind === "new_specialist" || (agent.kind === "specialist" && !source?.organization && !resolved?.organization)) && <>
            <RoleInstructions agent={agent} update={update} original={agent.kind === "new_specialist" && (role || resolved?.instructions_too_long)
              ? card.template?.plan.agents.find(a => a.ref === agent.ref)?.instructions : undefined} />
            {hint(prefix+".instructions")}
          </>}
          {!open && card.can_choose_access && agent.kind !== "cma" && <WorkspaceAssignment department={agent.kind !== "connected" && card.can_choose_department} organization={!!source?.organization} nyxbot={agent.kind === "nyxbot"}
            value={agent.access ?? (source?.organization ? "workspace" : "owner")} choose={access => update({ ...agent, access })} />}
          {source?.organization?.restricted_chat && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
          {!external && !source?.organization && <>
            <Label className="block">{t("Model")}
              <NativeSelect className={field} value={agent.model ?? ""} onChange={e => update({ ...agent, model: e.target.value || undefined })}>
                <option value="">{source?.model || resolved?.model || t("Default model")}</option>
                {agent.model && !inventory.models.some(m => m.id === agent.model) && <option value={agent.model}>{agent.model}</option>}
                {inventory.models.map(m => <option key={m.id} value={m.id}>{m.name}</option>)}
              </NativeSelect>
            </Label>
            {hint(prefix+".model")}
          </>}
          {!external && <>
            <Modes value={agent.mode ?? source?.mode ?? resolved?.mode ?? "nyxmode"} choose={mode => update({ ...agent, mode })} />
            {hint(prefix+".mode")}
            {!source?.organization && <Additions problem={accessIssue} agent={agent} inventory={inventory} update={update}
              selectedSkills={previewSkills(card, agents, agent)} roleSkills={card.agents.find(a => a.ref === agent.ref)?.role_skills} />}
          </>}
        </div>
        </TeamFields>
        {(!invalid || !/^(agents|departments)\[|^(name|goal|coordinator|key_prefix|organization_id|daily_starts)$/.test(invalid.path)) && error}
        {problem && <p role="alert" className="type-secondary text-ask">{problem}</p>}
        <p className="type-secondary text-muted-foreground">{t("Saving creates a new draft and clears every confirmation.")}</p>
        <Button type="submit" disabled={!!problem || (!form.formState.isDirty && daily === String(card.daily_starts ?? 200))}>{t("Save new draft")}</Button>
      </fieldset>
    </form>
  </>;
}

// The same role picker, coordinator and department graph serve setup and
// portable templates. Only the setup branch can offer private bindings.
function TeamFields<A extends { ref: string; job: string }>({
  team, selected, select, name, subtitle, add, children, update, hint = () => null, portable,
}: {
  team: Team<A>; selected: string; select: (ref: string) => void;
  name: (a: A) => string; subtitle: (a: A) => string; add: ReactNode; children: ReactNode;
  update: (patch: Partial<Team<A>>) => void; hint?: (...fields: string[]) => ReactNode; portable?: boolean;
}) {
  const { agents, coordinator, departments } = team;
  const options = (list: A[]) => list.map(a => <option key={a.ref} value={a.ref}>{name(a)}</option>);
  function remove(ref: string) {

    update({ agents: agents.filter(a => a.ref !== ref), departments: departments.map(d => ({
      ...d, lead: d.lead === ref ? "" : d.lead, agents: d.agents.filter(r => r !== ref),
    })) });
    select(coordinator);
  }
  function changeDepartment(index: number, patch: Partial<Plan["departments"][number]>) {
    update({ departments: departments.map((d, i) => i === index ? { ...d, ...patch } : d) });
  }
  return <>
        <Label className="block">{t("Coordinator")}
          <NativeSelect className={field} value={coordinator} onChange={e => {
            const ref = e.target.value;
            update({ coordinator: ref, departments: departments.map(d => ({
              ...d, lead: d.lead === ref ? "" : d.lead, agents: d.agents.filter(r => r !== ref),
            })) });
          }}>{options(agents)}</NativeSelect>
        </Label>
        {hint("coordinator")}
        <p className="type-secondary text-muted-foreground">{t("The coordinator works outside departments.")}</p>
        <div className="space-y-2 border-t border-line pt-4">
          <h3 className="type-section-heading">{t("Agents")}</h3>
          {agents.map(a => <div key={a.ref} className="flex items-center gap-2">
            <button type="button" className={`min-w-0 flex-1 cursor-pointer rounded-xl p-2 text-left type-body-strong ${selected === a.ref ? "bg-lilac-soft text-violet-deep" : "hover:bg-overlay"}`}
              aria-pressed={selected === a.ref} onClick={() => select(a.ref)}>
              {name(a)} · {a.ref === coordinator ? t("Coordinator") : subtitle(a)}
              <span className="block truncate type-secondary">{a.job || t("Job required")}</span>
            </button>
            {a.ref !== coordinator && <Button variant="text" size="icon" onClick={() => remove(a.ref)}
              aria-label={t("Remove {{name}}", { name: name(a) })}><X /></Button>}
          </div>)}
          {add}
        </div>
        {children}
        <h3 className="type-section-heading">{t("Departments")}</h3>
        {departments.map((d, i) => <fieldset className="min-w-0 space-y-2 rounded-2xl border border-line p-3" key={i}>
          <Label asChild><legend className="sr-only">{t("Department {{number}}", { number: i + 1 })}</legend></Label>
          <Label className="block">{t("Department name")}<Input className={field} value={d.name} maxLength={100}
            onChange={e => changeDepartment(i, { name: e.target.value })} /></Label>
          {hint("departments["+i+"].name")}
          {(portable || d.description !== undefined || d.instructions !== undefined) && <details>
            <summary className="cursor-pointer type-secondary-emphasis">{t("Department details")}</summary>
            <Label className="block">{t("Description")}<Textarea className={field} value={d.description ?? ""}
              onChange={e => changeDepartment(i, { description: e.target.value })} /></Label>
            {hint("departments["+i+"].description")}
            <Label className="block">{t("Instructions")}<Textarea className={field} value={d.instructions ?? ""}
              onChange={e => changeDepartment(i, { instructions: e.target.value })} /></Label>
            {hint("departments["+i+"].instructions")}
          </details>}
          <Label className="block">{t("Lead")}
            <NativeSelect className={field} value={d.lead} onChange={e => {
              const lead = e.target.value;
              const rest = d.agents.filter(r => r !== lead);
              if (d.lead) rest.push(d.lead);
              changeDepartment(i, { lead, agents: rest });
            }}>
              <option value="" disabled>{t("Choose a lead")}</option>{options(agents.filter(a => a.ref !== coordinator))}
            </NativeSelect>
          </Label>
          {hint("departments["+i+"].lead","departments["+i+"].agents")}
          {agents.filter(a => a.ref !== coordinator && a.ref !== d.lead).map(a =>
            <Label className={check} key={a.ref}>
              <input type="checkbox" checked={d.agents.includes(a.ref)}
                onChange={() => changeDepartment(i, { agents: toggle(d.agents, a.ref) })} />{name(a)}
            </Label>)}
          <Button variant="quiet" onClick={() => update({ departments: departments.filter((_, j) => j !== i) })}>{t("Remove department")}</Button>
        </fieldset>)}
        {departments.length < 16 && <Button variant="quiet" disabled={agents.length < 2}
          onClick={() => update({ departments: [...departments, { name: "", lead: "", agents: [] }] })}>
          <Plus />{t("Add department")}
        </Button>}
  </>;
}

export function TemplateFields({ content, pending, save }: {
  content: Content; pending: boolean; save: (value: Content) => void;
}) {
  const form = useAppForm<Content>({ defaultValues: content });
  const { plan, coordinating, daily_starts: starts } = form.watch();
  const [selected, select] = useState(plan.coordinator);
  const role = plan.agents.find(a => a.ref === selected) ?? plan.agents[0]!;
  const update = (patch: Partial<Role>) => form.setValue("plan.agents",
    plan.agents.map(a => a.ref === role.ref ? { ...a, ...patch } : a));
  function add() {
    let i = 1;
    while (plan.agents.some(a => a.ref === "role-" + i)) i++;
    const ref = "role-" + i;
    form.setValue("plan.agents", [...plan.agents, { ref, title: "", kind: "specialist", job: "", instructions: "", needs: [], skills: [] }]);
    select(ref);
  }
  const names = plan.departments.map(d => d.name.trim().toLowerCase());
  const problem = plan.agents.some(a => !a.title.trim() || !a.job.trim()) ? t("Enter a title and a job for each role.")
    : names.includes("") || names.length !== new Set(names).size || plan.departments.some(d => !d.lead) ? t("Give each department a different name and choose its lead.")
    : !validReporting(plan) ? t("Leads cannot report to each other in a loop.") : undefined;
  return <form onSubmit={form.handleSubmit(data => {
    if (!pending && !problem) save(data);
  })}>
    <fieldset className="min-w-0 space-y-4" disabled={pending}>
      <Label className="block">{t("Workspace name")}<Input required className={field} maxLength={100} {...form.register("plan.name")} /></Label>
      <Label className="block">{t("Key prefix")}<Input required className={field} maxLength={10} {...form.register("plan.key_prefix")} /></Label>
      <Label className="block">{t("Purpose")}<Textarea className={field} maxLength={2000} {...form.register("purpose")} /></Label>
      <Lines label={t("Coordinator rules")} value={coordinating} change={v => form.setValue("coordinating", v)} />
      <Label className="block">{t("Starts in 24 hours")}
        <Input className={field} min={1} max={dailyStarts} type="number" disabled={starts === "unlimited"}
          value={typeof starts === "number" ? starts : ""} onChange={e => form.setValue("daily_starts", e.target.value ? Number(e.target.value) : undefined)} />
      </Label>
      <Label className={check}><input type="checkbox" checked={starts === "unlimited"}
        onChange={e => form.setValue("daily_starts", e.target.checked ? "unlimited" : 200)} />{t("No limit")}</Label>
      <TeamFields portable team={plan} selected={role.ref} select={select} name={a => a.title || a.ref}
        subtitle={a => a.kind === "nyxbot" ? t("NyxBot") : a.kind === "connected" ? t("Needs a computer") : t("Specialist")}
        update={patch => {
          const next = { ...plan, ...patch };
          if (patch.coordinator) next.agents = next.agents.map(a => a.kind === "nyxbot" && a.ref !== patch.coordinator
            ? { ...a, kind: "specialist" } : a);
          form.setValue("plan", next);
        }}
        add={plan.agents.length < 32 && <Button variant="quiet" onClick={add}><Plus />{t("Add role")}</Button>}>
        <div className="space-y-3 rounded-2xl border border-line bg-slab p-3" key={role.ref}>
          <Label className="block">{t("Role title")}<Input className={field} maxLength={100} value={role.title}
            onChange={e => update({ title: e.target.value })} /></Label>
          <Label className="block">{t("Suggested first name")}<Input className={field} maxLength={32} value={role.name ?? ""}
            onChange={e => update({ name: e.target.value || undefined })} /></Label>
          <Label className="block">{t("Agent job")}<Input className={field} maxLength={240} value={role.job}
            onChange={e => update({ job: e.target.value })} /></Label>
          <Label className="block">{t("Instructions")}<Textarea className={field} maxLength={20000} value={role.instructions}
            onChange={e => update({ instructions: e.target.value })} /></Label>
          <Label className="block">{t("Role type")}<NativeSelect className={field} value={role.kind}
            onChange={e => update({ kind: e.target.value as Role["kind"] })}>
            {role.ref === plan.coordinator && <option value="nyxbot">{t("NyxBot")}</option>}
            <option value="specialist">{t("Specialist")}</option>
            <option value="connected">{t("Needs a computer")}</option>
          </NativeSelect></Label>
          <Lines label={t("What this role needs")} value={role.needs} change={needs => update({ needs })} />
          <Lines label={t("Public skill names")} value={role.skills} change={skills => {
            const refs = role.skill_refs?.filter(s => skills.includes(s.name));
            update({ skills, skill_refs: refs?.length ? refs : undefined });
          }} />
          <Label className="block">{t("Model preference")}<NativeSelect className={field} value={role.model_wish ?? ""}
            onChange={e => update({ model_wish: e.target.value || undefined })}>
            <option value="">{t("None")}</option>
            <option value="fast">{t("Fast")}</option>
            <option value="strongest">{t("Strongest")}</option>
            <option value="another family than the author">{t("A different model family from the author")}</option>
          </NativeSelect></Label>
        </div>
      </TeamFields>
      {problem && <p role="alert" className="type-secondary text-ask">{problem}</p>}
      <Button type="submit" disabled={!!problem}>{t("Review template")}</Button>
    </fieldset>
  </form>;
}

function Lines({ label, value, change }: { label: string; value: string[]; change: (v: string[]) => void }) {
  return <div className="space-y-1">
    <p className="type-body-strong">{label}</p>
    {value.map((line, i) => <div key={i} className="flex items-center gap-2">
      <Textarea aria-label={label + " " + (i + 1)} required className={field} value={line}
        onChange={e => change(value.map((v, j) => i === j ? e.target.value : v))} />
      <Button size="icon" variant="text" aria-label={t("Remove")} onClick={() => change(value.filter((_, j) => i !== j))}><X /></Button>
    </div>)}
    {value.length < 32 && <Button variant="quiet" onClick={() => change([...value, ""])}><Plus />{t("Add")}</Button>}
  </div>;
}
