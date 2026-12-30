import { CmaTerms } from "../workspace-cma-agents";
import { FieldHelp, Label } from "@/components/ui/label";
import { useId, type ReactNode } from "react";
import { Brain, Coins, FileText, Monitor, Pencil, ShieldCheck, Users, Zap, type LucideIcon } from "lucide-react";
import { useAppForm } from "@/components/ui/form";
import { SheetTitle } from "@/components/ui/sheet";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ACCESS_MODE_DESCRIPTION, ACCESS_MODE_LABEL } from "@/lib/assistant/nyxbot-labels";
import { nyxAgentAccessModeSchema, type NyxAgentAccessMode } from "@/schemas/assistant-nyxagent";
import type { Change } from "@/hooks/use-workspace-setup";
import type { Proposal, ResolvedAgent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { Avatar } from "../workspace-map/team";
import { kindName, payerName } from "./labels";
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

function Grants({ access }: { access: ResolvedAgent["added"] }) {
  const names = new Map([
    ["shell", t("Shell commands")], ["files", t("File tools")], ["browser", t("Secure browser")],
    ["computer", t("Full computer control")], ["developer_browser", t("Developer browser")],
    ["separated", t("Separate workspace and browser")], ["shared_legacy", t("Shared legacy access")],
    ["selection_required", t("Approval needed")],
  ]);
  return <>
    {access.account_read && <Fact icon={Users} label={t("Account")}>{t("Read account information")}</Fact>}
    {access.all_services && <Fact icon={FileText} label={t("Services")}>{t("All services")}</Fact>}
    {!access.all_services && !access.services.length && <Fact icon={FileText} label={t("Services")}>{t("None")}</Fact>}
    {access.services.map(service => <Fact key={service.id} icon={FileText} label={service.name}>
      {service.model && <p>{t("Model")} · {service.model}</p>}
      {service.all_operations && <p>{t("All operations")}</p>}
      {!service.all_operations && !service.model && !service.operations.length && <p>{t("No operations")}</p>}
      {service.operations.map(op => <div key={op.id}>{op.name}<p className="type-secondary text-muted-foreground">{op.method} {op.path}</p></div>)}
    </Fact>)}
    <Fact icon={Zap} label={t("Skills")}>
      {access.skills.map(skill => <p key={skill.id}>{skill.name} · {skill.version}{skill.disabled && <> · {t("Disabled")}</>}</p>)}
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
  </>;
}

// On a prepared team the card itself is the review. Keep action and cost
// disclosures visible. Long lists of existing grants can be opened in place.
export function TeamAccess({ card, owner }: { card: Proposal; owner: string }) {
  return <div className="divide-y divide-line border-y border-line">
    {card.agents.map(agent => <section className="space-y-2 py-3" key={agent.ref}>
      <h3 className="type-body-strong text-foreground"><bdi>{agent.name}</bdi> · {kindName(agent.kind)}</h3>
      <p className="type-body text-foreground">{agent.job}</p>
      <p>{t("Workspace members will see this description. The model and skill names stay private.")}</p>
      {agent.appointment ? <>
        <p className="type-body-strong text-foreground">{agent.appointment.replaces
          ? t("{{name}} replaces {{previous}} as coordinator and can read all work in this workspace.", {
              name: agent.name, previous: agent.appointment.replaces,
            })
          : agent.appointment.replaces_unnamed
            ? t("{{name}} replaces the current coordinator and can read all work in this workspace.", { name: agent.name })
            : t("{{name}} will coordinate the team and can read all work in this workspace.", { name: agent.name })}</p>
        <p>{t("The coordinator can create work and give it to other agents.")}</p>
      </> : agent.department ? <>
        <p>{t("Department")} · <bdi>{agent.department.name}</bdi></p>
        <Grants access={agent.added} />
      </> : agent.kind === "connected" ? <>
        <p>{t("Agent key ID")} · <bdi>{agent.id}</bdi></p>
        <p>{t("Starts when its runner is connected")} {t("Agents on this computer can also give work to this workspace.")}</p>
      </> : <p>{t("NyxBot can use your account and give work to other agents.")}</p>}
      <WorkspaceAssignment nyxbot={agent.kind === "nyxbot"} value={agent.access ?? "owner"} />
      <p>{t("Who pays")} · {payerName(card, owner, agent)}</p>
      {agent.mode && <p>{t("Permission mode")} · {ACCESS_MODE_LABEL[agent.mode]}</p>}
      {agent.mode === "autopilot" && <p className="text-ask">
        {t("For incoming workspace work, this agent can use its permissions and spend credits without asking you first, even when another agent assigns the work. Protected connections can still require approval.")}
      </p>}
      {(agent.model || agent.kind === "new_specialist") && <p>{t("Model")} · {
        !agent.model || agent.model === "nyxagent/chat" || agent.model === "Default model" ? t("Default model") : agent.model
      }</p>}
      {!agent.department && <details open={agent.existing.all_services || agent.existing.all_nodes}>
        <summary className="cursor-pointer type-secondary-emphasis text-foreground">{t("Existing access")}</summary>
        <Grants access={agent.existing} />
      </details>}
      {!agent.department && (agent.added.services.length > 0 || agent.added.skills.length > 0 || agent.added.machines.length > 0) &&
        <div className="text-foreground"><h4 className="type-secondary-emphasis">{t("Requested access")}</h4><Grants access={agent.added} /></div>}
    </section>)}
  </div>;
}

export function Review({ owner, card, agent, submit, edit, pending, error }: {
  owner: string; card: Proposal; agent: ResolvedAgent; pending: boolean; error?: ReactNode;
  submit?: (change: Change) => void; edit: () => void;
}) {
  const form = useAppForm({ defaultValues: { mode: agent.mode, access: agent.access ?? "owner" } });
  const mode = form.watch("mode");
  const access = form.watch("access");
  const changed = (!!mode && mode !== agent.mode) || access !== (agent.access ?? "owner");
  const confirmed = card.confirmed_agents.includes(agent.ref);
  const role = card.open_roles?.find(r => r.ref === agent.ref);
  if (role) return <>
    <SheetTitle>{t("Open role")} · <bdi>{role.title}</bdi></SheetTitle>
    <p className="my-3 type-body">{role.job}</p>
    <p className="type-secondary">{role.needs.join(" · ")}</p>
    {submit && <Button variant="quiet" onClick={edit} disabled={pending}>{t("Replace agent")}</Button>}
  </>;
  const assigners = agent.assigners.map(ref => {
    const name = card.agents.find(a => a.ref === ref)!.name;
    return ref === card.plan.coordinator ? t("{{name}} (coordinator)", { name }) : t("{{name}} (lead)", { name });
  });
  return <>
    <SheetTitle className="flex items-center gap-2.5 type-body-strong">
      <Avatar agent={{ id: agent.ref, name: agent.name, kind: agent.kind === "nyxbot" ? "nyxbot" : "specialist" }} />
      <span>{agent.name}<span className="block type-secondary text-muted-foreground">{kindName(agent.kind)}</span></span>
    </SheetTitle>
    {agent.sharing && <h3 className="mt-3 type-secondary-emphasis">{t("Workspace description")}</h3>}
    <p className="my-3 whitespace-pre-wrap type-body">{agent.sharing?.description ?? agent.job}</p>
    {agent.organization?.restricted_chat && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
    {!!agent.organization?.unavailable_skills?.length && <p className="[overflow-wrap:anywhere]">
      {t("Skills unavailable in workspaces")} · {agent.organization?.unavailable_skills.join(", ")}
    </p>}
    {agent.sharing && <p className="type-secondary text-muted-foreground">{t("Workspace members will see this description. The model and skill names stay private.")}</p>}
    {agent.kind === "connected" && agent.id && <p className="type-secondary [overflow-wrap:anywhere]">{t("Agent key ID")} · <bdi>{agent.id}</bdi></p>}
    {agent.kind === "connected" && agent.ready && <p className="type-secondary">{t("Starts when its runner is connected")} {t("Agents on this computer can also give work to this workspace.")}</p>}
    {!agent.ready && <Blocked agent={agent} />}
    {agent.kind === "cma" ? <div className="space-y-3 type-body">
      {agent.cma_preset && <CmaTerms preset={agent.cma_preset} />}
      {agent.ready && <p>{t("You’ll link this agent after the workspace is created.")}</p>}
    </div> : <>
    {(agent.id || agent.existing.all_nodes || agent.existing.all_services) && <>
      <h3 className="mt-5 type-section-heading">{t("Existing access")}</h3>
      <Grants access={agent.existing} />
      {agent.existing.model && <Fact icon={Brain} label={t("Current model")}>{agent.existing.model}</Fact>}
      {agent.existing.mode && <Fact icon={ShieldCheck} label={t("Current permission mode")}>{ACCESS_MODE_LABEL[agent.existing.mode]}</Fact>}
    </>}
    <div className="mt-5 flex items-center justify-between">
      <h3 className="type-section-heading">{t("Requested access")}</h3>
      {submit && <Button variant="text" onClick={edit} disabled={pending || changed}><Pencil />{t("Edit")}</Button>}
    </div>
    <Grants access={agent.added} />
    {agent.sharing?.tools === "read_and_create" && <Fact icon={Users} label={t("Work in this workspace")}>
      {t("This agent will be able to create work for others in this workspace.")}
    </Fact>}
    {agent.model && <Fact icon={Brain} label={t("Model")}>{agent.model}</Fact>}
    {(card.can_choose_access || agent.access)
      ? <WorkspaceAssignment department={card.can_choose_department} organization={!!agent.organization} nyxbot={agent.kind === "nyxbot"} value={access} choose={submit && !pending && card.can_choose_access ? value => form.setValue("access", value) : undefined} />
      : <Fact icon={Users} label={t("Who can assign work")}>{[t("You"), ...assigners].join(" · ")}</Fact>}
    </>}
    <Fact icon={Coins} label={t("Who pays")}>{payerName(card, owner, agent)}</Fact>
    {mode && <Modes value={mode} choose={submit && !pending ? value => form.setValue("mode", value) : undefined} />}
    {error}
    {submit && <div className="mt-auto space-y-3 pt-6">
      {(changed || confirmed || agent.ready) && <p className="type-secondary text-muted-foreground">
        {changed ? t("Saving creates a new draft and clears every confirmation.") :
          agent.kind === "cma" ? (confirmed ? t("Team choice confirmed") : t("Confirm this agent’s place on the team. You’ll approve permission to take work separately.")) :
          confirmed ? t("Access confirmed") :
          t("Confirm these permissions, who can assign work and who pays for {{name}} in draft {{version}}.", { name: agent.name, version: card.version })}
      </p>}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Button variant="quiet" onClick={edit} disabled={pending || changed}>{t("Replace agent")}</Button>
        {changed ? <Button disabled={pending} onClick={() => submit({ plan: { ...card.plan,
          agents: card.plan.agents.map(a => a.ref === agent.ref ? { ...a, ...(mode && { mode }), ...(card.can_choose_access && { access }) } : a),
        } })}>{t("Save new draft")}</Button>
          : !confirmed && agent.ready && <Button disabled={pending} onClick={() => submit({ agent_ref: agent.ref, ...(agent.organization && { publication_version: agent.organization.version }), ...(agent.access && { access: agent.access }) })}>
            <ShieldCheck />{agent.kind === "cma" ? t("Confirm team choice") : agent.organization ? t("Approve publication") : t("Confirm access")}
          </Button>}
      </div>
    </div>}
  </>;
}
