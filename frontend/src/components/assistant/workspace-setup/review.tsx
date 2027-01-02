import { CmaTerms } from "../workspace-cma-agents";
import { FieldHelp, Label } from "@/components/ui/label";
import { useId, type ReactNode } from "react";
import { Brain, Coins, FileText, Monitor, Pencil, ShieldCheck, Users, Zap, type LucideIcon } from "lucide-react";
import { useAppForm } from "@/components/ui/form";
import { NativeSelect } from "@/components/ui/native-select";
import { SheetTitle } from "@/components/ui/sheet";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ACCESS_MODE_DESCRIPTION, ACCESS_MODE_LABEL } from "@/lib/assistant/nyxbot-labels";
import { nyxAgentAccessModeSchema, type NyxAgentAccessMode } from "@/schemas/assistant-nyxagent";
import type { Change, Scope } from "@/hooks/use-workspace-setup";
import { tools, type PlanAgent, type Proposal, type ResolvedAgent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { DecisionButton } from "../workspace-decision-button";
import { Avatar } from "../workspace-map/team";
import { canAddSkill, kindName, payerName, skillLabel } from "./labels";
import { WorkspaceAssignment } from "../workspace-assignment";
import { Blocked } from "./common";

export function Modes({ value, choose }: { value: NyxAgentAccessMode; choose?: (mode: NyxAgentAccessMode) => void }) {
  const name = useId();
  return <fieldset className="mt-5 min-w-0 space-y-1">
    <Label asChild><legend className="sr-only">{t("Permission mode")}</legend></Label>
    <h3 aria-hidden className="mb-2 type-section-heading">{t("Permission mode")}</h3>
    {nyxAgentAccessModeSchema.options.map(mode => (
      <Label key={mode} className={`flex gap-2 rounded-xl border p-2.5 ${value === mode ? "border-violet-deep bg-lilac-soft" : "border-transparent"} ${choose ? "cursor-pointer" : ""}`}>
        <input className="mt-1 self-start accent-violet-deep" type="radio" name={name} checked={value === mode}
          aria-label={ACCESS_MODE_LABEL[mode]} aria-describedby={name + mode} disabled={!choose} onChange={() => choose?.(mode)} />
        <span className="text-foreground">{ACCESS_MODE_LABEL[mode]}
          <FieldHelp id={name + mode} className="block">{ACCESS_MODE_DESCRIPTION[mode]}</FieldHelp>
        </span>
      </Label>
    ))}
    {value === "autopilot" && <p role="note" className="p-2 type-secondary text-ask">
      {t("For incoming workspace work, this agent can use its permissions and spend credits without asking you first, even when another agent assigns the work. Protected connections can still require approval.")}
    </p>}
  </fieldset>;
}

function Fact({ icon: Icon, label, children }: { icon: LucideIcon; label: string; children: ReactNode }) {
  return <div className="flex gap-3 border-b border-line py-2.5">
    <Icon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
    <div className="min-w-0 space-y-1 type-body-strong">
      <p className="type-secondary text-muted-foreground">{label}</p>{children}
    </div>
  </div>;
}

function RoleSkills({ card, agent, canEdit }: { card: Proposal; agent: ResolvedAgent; canEdit?: boolean }) {
  const skills = agent.role_skills;
  if (!skills?.length) return null;
  const title = card.template?.plan.agents.find(a => a.ref === agent.ref)?.title ?? agent.name;
  const states = { selected: t("Selected"), suggested: t("Suggested"), not_selected: t("Not selected"), missing: t("Could not be found") };
  const available = [...agent.existing.skills, ...agent.added.skills].filter(s => !s.disabled);
  const without = new Set(skills.map(s => s.name));
  for (const skill of skills) {
    if (!canAddSkill(available, skill)) without.delete(skill.name);
  }
  const editable = card.status === "draft" && card.version === card.current_version && !card.progress && !agent.organization &&
    (card.plan.workspace_id ? agent.kind === "new_specialist" :
      canEdit && (agent.kind === "new_specialist" || agent.kind === "nyxbot" || agent.kind === "specialist"));
  const canSuggest = editable && skills.some(s => s.state === "suggested" && s.id && canAddSkill(agent.existing.skills, s));
  return <section className="space-y-1 type-secondary [overflow-wrap:anywhere]">
    <h4 className="type-secondary-emphasis text-foreground">{t("Role skills")} · <bdi>{title}</bdi></h4>
    {skills.map(skill => <p key={skill.name + ":" + skill.id}>
      <bdi>{skillLabel(skill)}</bdi> · {states[skill.state]}
      {skill.id && skills.some(s => s.name === skill.name && s.id !== skill.id) && <> · <bdi dir="ltr">{skill.id}</bdi></>}
    </p>)}
    {canSuggest && <p>{t("Only you can select a suggestion in Additional access.")}</p>}
    {!agent.open && without.size > 0 && <p className="text-ask">{t("{{role}} will start without {{skills}}.", {
      role: title, skills: [...without].join(", "),
    })}</p>}
  </section>;
}

function Grants({ access, title, selectedSkillIds }: {
  access: ResolvedAgent["added"]; title?: string; selectedSkillIds?: string[];
}) {
  if (title && !access.model && !access.mode && !access.account_read && !access.all_services && !access.all_nodes &&
      !access.services.length && !access.skills.length && !access.machines.length) {
    return <p>{title} · {t("None")}</p>;
  }
  const names = new Map([
    ["shell", t("Shell commands")], ["files", t("File tools")], ["browser", t("Secure browser")],
    ["computer", t("Full computer control")], ["developer_browser", t("Developer browser")],
    ["separated", t("Separate workspace and browser")], ["shared_legacy", t("Shared legacy access")],
    ["selection_required", t("Approval needed")],
  ]);
  return <>
    {title && <h4 className="type-secondary-emphasis text-foreground">{title}</h4>}
    {access.account_read && <Fact icon={Users} label={t("Account")}>{t("Read account information")}</Fact>}
    {access.all_services && <Fact icon={FileText} label={t("Services")}>{t("All services")}</Fact>}
    {!access.all_services && !access.services.length && <Fact icon={FileText} label={t("Services")}>{t("None")}</Fact>}
    {access.services.map(service => <Fact key={service.id} icon={FileText} label={service.name}>
      <p>{t("Connection")} · <bdi>{service.id}</bdi></p>
      {service.model && <p>{t("Model")} · {service.model}</p>}
      {service.all_operations && <p>{t("All operations")}</p>}
      {!service.all_operations && !service.model && !service.operations.length && <p>{t("No operations")}</p>}
      {service.operations.map(op => <p key={op.id}>
        <bdi>{op.name}</bdi> (<bdi>{op.id}</bdi>) · <bdi dir="ltr" className="type-secondary">{op.method} {op.path}</bdi>
      </p>)}
      {service.all_operations === false && service.operations.length > 0 &&
        <p className="type-secondary text-muted-foreground">{t("No other operations on this connection.")}</p>}
    </Fact>)}
    <Fact icon={Zap} label={t("Skills")}>
      {access.skills.map(skill => <p key={skill.id}>{skill.name} · {skill.version}
        {selectedSkillIds && <> · {selectedSkillIds.includes(skill.id) ? t("Selected") : t("Inherited")}</>}
        {skill.disabled && <> · {t("Disabled")}</>}
      </p>)}
      {!access.skills.length && t("None")}
    </Fact>
    <Fact icon={Monitor} label={t("Machine access")}>
      {access.all_nodes && <p>{t("All machines")}</p>}
      {access.machines.map(m => <div key={m.id}>
        {m.name} · {m.online ? t("Online") : t("Offline")}
        <p className="type-secondary text-muted-foreground">
          {m.mode && <>{names.get(m.mode) ?? m.mode} · </>}
          {m.capabilities ? Object.entries(m.capabilities).filter(([, on]) => on)
            .map(([key]) => names.get(key) ?? key).join(", ") || t("None") : t("Capabilities unspecified")}
        </p>
      </div>)}
      {!access.machines.length && !access.all_nodes && t("None")}
    </Fact>
    {access.model && <Fact icon={Brain} label={t("Current model")}>{access.model}</Fact>}
    {access.mode && <Fact icon={ShieldCheck} label={t("Current permission mode")}>{ACCESS_MODE_LABEL[access.mode]}</Fact>}
  </>;
}

function AgentDetails({ agent, instructions }: { agent: ResolvedAgent; instructions?: string }) {
  const { sharing, organization } = agent;
  return <>
    <p dir="auto" className="whitespace-pre-wrap type-body text-foreground">{sharing?.description ?? agent.job}</p>
    {(agent.kind === "connected" || (sharing && !sharing.show_model && !sharing.show_skills)) && <p className="type-secondary text-muted-foreground">
      {t("Workspace members will see this description. The model and skill names stay private.")}
    </p>}
    {instructions && <>
      <h4 className="type-secondary-emphasis text-foreground">{t("Private instructions for this workspace")}</h4>
      <p dir="auto" className="whitespace-pre-wrap type-body text-foreground [overflow-wrap:anywhere]">{instructions}</p>
    </>}
    {agent.instructions_too_long && <p className="type-secondary text-ask">{t("Template instructions are too long. Shorten them to 8,000 characters to use them.")}</p>}
    {organization?.restricted_chat && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
    {!!organization?.unavailable_skills?.length && <p>{t("Skills unavailable in workspaces")} · {organization.unavailable_skills.join(", ")}</p>}
    {agent.kind === "connected" && agent.id && <p className="type-secondary">{t("Agent key ID")} · <bdi>{agent.id}</bdi></p>}
    {agent.kind === "connected" && agent.ready && <p className="type-secondary">
      {t("Starts when its runner is connected")} {t("Agents on this computer can also give work to this workspace.")}
    </p>}
  </>;
}

function assignerNames(card: Proposal, agent: ResolvedAgent) {
  return agent.assigners.map(ref => {
    const name = card.agents.find(a => a.ref === ref)!.name;
    return ref === card.plan.coordinator ? t("{{name}} (coordinator)", { name }) : t("{{name}} (lead)", { name });
  });
}

type HireToolChoice = NonNullable<PlanAgent["tools"]>;

export function HireTools({ value, choose }: { value: HireToolChoice; choose?: (value: HireToolChoice) => void }) {
  const labels = { off: t("Receive work only"), read: t("Read work and agents"), read_and_create: t("Read and create work") };
  const help = {
    off: t("This specialist can receive assignments but cannot look up or create work."),
    read: t("This specialist can look up agents and read work, but cannot create work."),
    read_and_create: t("This specialist can look up agents, read work and create work for others."),
  };
  return <div className="min-w-0 space-y-1">
    {choose ? <Label className="block space-y-1 text-foreground">
      <span>{t("Workspace tools")}</span>
      <NativeSelect value={value} onChange={event => choose(tools.parse(event.target.value))}>
        {tools.options.map(option => <option key={option} value={option}>{labels[option]}</option>)}
      </NativeSelect>
    </Label> : <>
      <p className="text-foreground">{t("Workspace tools")}</p>
      <p className="type-body">{labels[value]}</p>
    </>}
    <p className="type-secondary text-text-secondary">{help[value]}</p>
  </div>;
}

function confirmation(agent: ResolvedAgent, planned: PlanAgent): Change {
  return { agent_ref: agent.ref, ...(planned.instructions && { confirm_instructions: true }),
    ...(agent.organization && { publication_version: agent.organization.version }), ...(agent.access && { access: agent.access }) };
}

export function TeamAccess({ card, owner, confirm, pending, review }: {
  card: Proposal; owner: string; confirm?: (change: Change) => void; pending?: boolean; review?: boolean;
}) {
  const agents = new Map(card.agents.map(agent => [agent.ref, agent]));
  return <ol aria-label={t("Access by agent")} className="divide-y divide-line border-y border-line [overflow-wrap:anywhere]">
    {card.plan.agents.map(planned => {
      const agent = agents.get(planned.ref)!;
      if (agent.open) return null;
      const { kind } = agent;
      const assigners = assignerNames(card, agent);
      return <li key={agent.ref} className="space-y-2 py-4">
        <h3 className="type-assistant-row-title text-foreground">
          <bdi>{agent.name}</bdi>
          {kind === "workspace_agent" && agent.id !== agent.name && <> · <bdi>{agent.id}</bdi></>}
          {" · "}{kindName(kind)}
        </h3>
        {kind === "workspace_agent" && agent.owner && <p>
          {t("Agent owner")} · {agent.owner.type === "you" ? t("You")
            : agent.owner.type === "workspace" ? t("The workspace")
            : agent.owner.name ? t("Another member ({{name}})", { name: agent.owner.name }) : t("Another member")}
        </p>}
        <AgentDetails agent={agent} instructions={planned.instructions} />
        <RoleSkills card={card} agent={agent} canEdit={!review} />
        {agent.appointment && <>
          <p className="type-body-strong text-foreground">{agent.appointment.replaces
            ? t("{{name}} replaces {{previous}} as coordinator and can read all work in this workspace.", {
                name: agent.name, previous: agent.appointment.replaces,
              })
            : agent.appointment.replaces_unnamed
              ? t("{{name}} replaces the current coordinator and can read all work in this workspace.", { name: agent.name })
              : t("{{name}} will coordinate the team and can read all work in this workspace.", { name: agent.name })}</p>
          <p>{kind === "workspace_agent" ? t("The coordinator can give out, move and stop work.")
            : t("The coordinator can create work and give it to other agents.")}</p>
        </>}
        {agent.department && <p>{t("Department")} · <bdi>{agent.department.name}</bdi></p>}
        {kind === "nyxbot" && <p>{t("NyxBot can use your account and give work to other agents.")}</p>}
        {kind === "workspace_agent" ? null : kind === "cma" ? agent.cma_preset && <CmaTerms preset={agent.cma_preset} /> : <>
          <WorkspaceAssignment organization={!!agent.organization} nyxbot={kind === "nyxbot"} value={agent.access ?? "owner"} />
          {assigners.length > 0 && <p>{t("Agents who can assign work")} · {assigners.join(" · ")}</p>}
          {agent.department ? <HireTools value={agent.sharing?.tools ?? "off"} />
            : !agent.appointment && (kind === "new_specialist" || kind === "specialist") && <p className="type-body text-foreground">
            {agent.sharing?.tools === "read_and_create" ? t("This agent will be able to create work for others in this workspace.")
              : t("This agent cannot create work for others in this workspace.")}
          </p>}
        </>}
        <div className="flex flex-wrap gap-x-4 gap-y-1">
          <p>{t("Who pays")} · {payerName(card, owner, agent)}</p>
          {agent.mode && <p>{t("Permission mode")} · {ACCESS_MODE_LABEL[agent.mode]}</p>}
          {(agent.model || kind === "new_specialist") && <p>{t("Model")} · {
            !agent.model || agent.model === "nyxagent/chat" || agent.model === "Default model" ? t("Default model") : agent.model
          }</p>}
        </div>
        {agent.mode === "autopilot" && <p className="text-ask">
          {t("For incoming workspace work, this agent can use its permissions and spend credits without asking you first, even when another agent assigns the work. Protected connections can still require approval.")}
        </p>}
        {kind !== "cma" && kind !== "workspace_agent" && <div className="flex flex-wrap gap-3 text-foreground">
          <div className="min-w-0 grow basis-64"><Grants title={t("Existing access")} access={agent.existing} /></div>
          <div className="min-w-0 grow basis-64"><Grants title={t("Requested access")} access={agent.added} selectedSkillIds={planned.skill_ids} /></div>
        </div>}
        {confirm && agent.ready && (card.confirmed_agents.includes(agent.ref)
          ? <p className="type-secondary text-done">{t("Confirmed")}</p>
          : <div data-review-actions className="w-fit">
            <DecisionButton review={review} disabled={pending} onClick={() => confirm(confirmation(agent, planned))}>
              <ShieldCheck />{t("Confirm access")}
            </DecisionButton>
          </div>)}
      </li>;
    })}
  </ol>;
}

export function Review({ scope, card, agent, submit, edit, pending, error }: {
  scope: Scope; card: Proposal; agent: ResolvedAgent; pending: boolean; error?: ReactNode;
  submit?: (change: Change) => void; edit?: () => void;
}) {
  const form = useAppForm({ defaultValues: { mode: agent.mode, access: agent.access ?? "owner" } });
  const mode = form.watch("mode");
  const access = form.watch("access");
  const changed = (!!mode && mode !== agent.mode) || access !== (agent.access ?? "owner");
  const planned = card.plan.agents.find(a => a.ref === agent.ref)!;
  const confirmed = card.confirmed_agents.includes(agent.ref);
  const role = card.open_roles?.find(r => r.ref === agent.ref);
  if (role) return <>
    <SheetTitle>{t("Open role")} · <bdi>{role.title}</bdi></SheetTitle>
    <p className="my-3 type-body">{role.job}</p>
    <p className="type-secondary">{role.needs.join(" · ")}</p>
    <RoleSkills card={card} agent={agent} />
    {submit && edit && <Button variant="quiet" onClick={edit} disabled={pending}>{t("Replace agent")}</Button>}
  </>;
  return <>
    <SheetTitle className="flex items-center gap-2.5 type-body-strong">
      <Avatar agent={{ id: agent.ref, name: agent.name, kind: agent.kind === "nyxbot" ? "nyxbot" : "specialist" }} />
      <span>{agent.name}<span className="block type-secondary text-muted-foreground">{kindName(agent.kind)}</span></span>
    </SheetTitle>
    {agent.sharing && <h3 className="mt-3 type-secondary-emphasis">{t("Workspace description")}</h3>}
    <div className="my-3 space-y-2"><AgentDetails agent={agent} instructions={planned.instructions} /></div>
    <RoleSkills card={card} agent={agent} canEdit={!!edit} />
    {!agent.ready && <Blocked agent={agent} />}
    {agent.kind === "cma" ? <div className="space-y-3 type-body">
      {agent.cma_preset && <CmaTerms preset={agent.cma_preset} />}
      {agent.ready && <p>{t("You’ll link this agent after the workspace is created.")}</p>}
    </div> : <>
    {(agent.id || agent.existing.all_nodes || agent.existing.all_services) && <>
      <h3 className="mt-5 type-section-heading">{t("Existing access")}</h3>
      <Grants access={agent.existing} />
    </>}
    <div className="mt-5 flex items-center justify-between">
      <h3 className="type-section-heading">{t("Requested access")}</h3>
      {submit && edit && <Button variant="text" onClick={edit} disabled={pending || changed}><Pencil />{t("Edit")}</Button>}
    </div>
    <Grants access={agent.added} selectedSkillIds={planned.skill_ids} />
    {agent.sharing?.tools === "read_and_create" && <Fact icon={Users} label={t("Work in this workspace")}>
      {t("This agent will be able to create work for others in this workspace.")}
    </Fact>}
    {agent.model && <Fact icon={Brain} label={t("Model")}>{agent.model}</Fact>}
    {(card.can_choose_access || agent.access)
      ? <WorkspaceAssignment department={card.can_choose_department} organization={!!agent.organization} nyxbot={agent.kind === "nyxbot"} value={access} choose={submit && edit && !pending && card.can_choose_access ? value => form.setValue("access", value) : undefined} />
      : <Fact icon={Users} label={t("Who can assign work")}>{[t("You"), ...assignerNames(card, agent)].join(" · ")}</Fact>}
    </>}
    <Fact icon={Coins} label={t("Who pays")}>{payerName(card, scope.owner, agent)}</Fact>
    {mode && <Modes value={mode} choose={submit && edit && !pending ? value => form.setValue("mode", value) : undefined} />}
    {error}
    {submit && <div data-review-actions className="mt-auto space-y-3 pt-6">
      {(changed || confirmed || agent.ready) && <p className="type-secondary text-muted-foreground">
        {changed ? t("Saving creates a new draft and clears every confirmation.") :
          agent.kind === "cma" ? (confirmed ? t("Team choice confirmed") : t("Confirm this agent’s place on the team. You’ll approve permission to take work separately.")) :
          confirmed ? t("Access confirmed") :
          t("Confirm these permissions, who can assign work and who pays for {{name}} in draft {{version}}.", { name: agent.name, version: card.version })}
      </p>}
      <div className="flex flex-wrap items-center justify-between gap-2">
        {edit && <Button variant="quiet" onClick={edit} disabled={pending || changed}>{t("Replace agent")}</Button>}
        {changed ? <Button disabled={pending} onClick={() => submit({ plan: { ...card.plan,
          agents: card.plan.agents.map(a => a.ref === agent.ref ? { ...a, ...(mode && { mode }), ...(card.can_choose_access && { access }) } : a),
        } })}>{t("Save new draft")}</Button>
          : !confirmed && agent.ready && <DecisionButton review={scope.review} disabled={pending} onClick={() => submit(confirmation(agent, planned))}>
            <ShieldCheck />{agent.kind === "cma" ? t("Confirm team choice") : agent.organization ? t("Approve publication") : t("Confirm access")}
          </DecisionButton>}
      </div>
    </div>}
  </>;
}
