import { assignmentLabels } from "@/lib/assistant/nyxbot-labels";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useState } from "react";
import { CheckCircle2, Circle, AlertCircle, LoaderCircle } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Proposal, Reference } from "@/schemas/workspace-setup";
import { usePendingSetups, useProposal, useProposalChange, type Scope } from "@/hooks/use-workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { useOpenWorkspaceChat } from "../workspace-chat-context";
import { isNyxAgentConversationId } from "@/lib/assistant/conversation-ids";
import { ConnectComputer } from "../workspace-computer";
import { CmaSetupDecision } from "./cma-setup-decision";
import { Problem } from "./common";

function StepList({ card, show = "all" }: { card: Proposal; show?: "all" | "done" | "left" }) {
  const names = {
    cma_permission: t("Link CMA agent"), cma_registration: t("Check availability"),
    workspace_agent: t("Check availability"), department_membership: t("Join department"), hire_ready: t("Check availability"),
    workspace: card.plan.workspace_id ? t("Check workspace access") : t("Create workspace"), connection: t("Connect NyxID"), agent: t("Set up agent"),
    consent: t("Share agent"), share: t("Check availability"), runtime: t("Set up private runner"),
    connect_runtime: t("Connect private runner"), register: t("Register agent"), bind: t("Link agent key"),
    department: t("Create department"), coordinator: t("Appoint coordinator"), limits: t("Check daily limit"), goal: t("Start goal"),
  };
  const reasons: Record<string, string> = {
    cma_waiting: t("Linked, waiting for CMA"), cma_paused: t("Linked but can’t take work yet"),
    prefix_taken: t("You already have a workspace with this prefix. Choose another one."),
    unknown: t("Check the workspace before repeating this step. Its result is unknown."),
    changed: t("The reviewed settings or access changed. Check them before finishing this step."), access: t("Check your sign-in and permissions."),
    limit: t("A workspace limit was reached."), conflict: t("This step conflicts with an existing setting."),
    publishing: t("Waiting for the agent to appear."), unavailable: t("The service is temporarily unavailable."),
  };
  return <ol className="space-y-1.5">
    {card.progress?.steps.map(({ kind, index, status, reason }, i) => {
      if ((show === "done" && status !== "done") || (show === "left" && status === "done")) return null;
      const subject = index === null ? null : kind === "department" ? card.plan.departments[index]?.name : card.agents[index]?.name;
      const Icon = { done: CheckCircle2, blocked: AlertCircle, running: LoaderCircle, pending: Circle }[status];
      return <li key={i} className="flex items-start gap-2">
        <Icon className={`mt-0.5 size-4 shrink-0 ${status === "done" ? "text-done" : status === "blocked" ? "text-ask" : ""}`} />
        <span><span className="sr-only">{{ done:t("Done"), blocked:t("Blocked"), running:t("In progress"), pending:t("Pending") }[status]} </span>
          {names[kind]}{subject && <> · {subject}</>}
          {reason && <span className="block text-ask">{workspaceLimit(reason) ?? reasons[reason] ?? reasons.limit}</span>}
        </span>
      </li>;
    })}
  </ol>;
}

function PrefixChoice({ card, pending, resume }: { card: Proposal; pending: boolean; resume: (prefix: string) => void }) {
  const form = useAppForm({ defaultValues: { prefix: card.progress?.suggested_prefix ?? "" } });
  const prefix = form.watch("prefix").toUpperCase();
  return <form className="space-y-2" onSubmit={form.handleSubmit(() => resume(prefix))}>
    <Label className="block">{t("Key prefix")}
      <Input className="mt-1 rounded-xl border-line-strong bg-field uppercase" maxLength={10} required
        pattern="[a-zA-Z][a-zA-Z0-9]{1,9}" disabled={pending} {...form.register("prefix")} />
    </Label>
    <p>{t("Use 2–10 uppercase letters or digits, starting with a letter.")}</p>
    <Button type="submit" disabled={pending || prefix === card.plan.key_prefix || !/^[A-Z][A-Z0-9]{1,9}$/.test(prefix)}>
      {t("Change prefix and continue")}
    </Button>
  </form>;
}

export function ComputerLinks({ card, scope, compact }: { card: Proposal; scope: Scope; compact?: boolean }) {
  if (card.prepared_by || card.progress?.status !== "complete" || !card.progress.workspace_id) return null;
  const { workspace_id: workspace, steps } = card.progress;
  return <>
    {steps.some(step =>
      step.kind === "register" && step.computer_agent && step.index !== null && !card.agents[step.index]?.id) &&
      <ConnectComputer board={{ user: scope.owner, revision: scope.revision, workspace }}
        proposal={card.proposal_id} showName={!compact} />}
    {steps.map(step => {
      const agent = step.index === null ? undefined : card.agents[step.index];
      return step.kind === "register" && step.status === "done" && step.computer_agent && agent?.kind === "connected" && agent.id &&
        <ConnectComputer key={step.computer_agent} board={{ user: scope.owner, revision: scope.revision, workspace }}
          agent={step.computer_agent} name={agent.name} showName />;
    })}
  </>;
}

type OnStopped = (card: Proposal) => void;

export function Progress({ card, scope, onStopped, refresh }: { card: Proposal; scope: Scope; onStopped?: OnStopped; refresh?: () => void }) {
  const change = useProposalChange(scope, card);
  if (!card.progress) return null;
  const { status, workspace_id: workspace, steps } = card.progress;
  const stopped = status === "stopped";
  const canStop = status === "running" || status === "paused";
  const permanent = (step: typeof steps[number]) => step.reason === "changed" || step.reason === "unknown";
  const needsReview = steps.some(permanent);
  const permissions = steps.filter(step => step.kind === "cma_permission" && step.status === "blocked");
  const replacePrefix = status === "paused" && steps.some(step => step.reason === "prefix_taken");
  const canRetry = status === "paused" && !replacePrefix && !permissions.length && (!needsReview || steps.some(step => step.status === "blocked" && !permanent(step)));
  if (card.plan.workspace_id) {
    const { removal_review, coordinator_unavailable, coordinator_missing } = card.progress;
    const agents = steps.flatMap(step => {
      const agent = step.kind === "agent" && step.index !== null && step.status === "done" && card.agents[step.index];
      return agent ? [{ step, agent }] : [];
    });
    const made = agents.filter(({ agent, step }) => agent.kind === "new_specialist" && step.reason !== "removed");
    const removable = made.filter(({ step }) => !step.live_coordinator).map(({ agent }) => agent.name);
    const removed = agents.filter(({ step }) => step.reason === "removed").map(({ agent }) => agent.name);
    const appointed = steps.some(s => s.kind === "coordinator" && s.status === "done")
      && card.agents.find(agent => agent.ref === card.plan.coordinator);
    const uncertain = stopped && steps.some(s => s.kind === "coordinator" && s.reason === "unknown");
    const checkCoordinator = uncertain || (stopped && (coordinator_missing || coordinator_unavailable));
    const tools = { off: t("Receive work only"), read: t("Read work and agents"), read_and_create: t("Read and create work") };
    const title = {
      running: card.plan.coordinator && !appointed ? t("Appointing coordinator…")
        : appointed && card.plan.agents.length === 1 ? t("Checking the coordinator appointment…") : t("Adding specialists…"),
      complete: card.plan.coordinator ? t("Coordinator appointed") : t("You can assign work now."),
      paused: t("Setup needs your attention"), stopped: t("Setup stopped"),
    }[status];
    return <section className="space-y-3">
      <p role="status" className="type-body-strong">{title}</p>
      {appointed && <p>{t("{{name}} was appointed coordinator.", { name: appointed.name })}</p>}
      {uncertain && <p className="text-ask">{t("The appointment may have succeeded. Check the coordinator in Workspace settings.")}</p>}
      {stopped && coordinator_missing && <p className="text-ask">{t("This workspace has no coordinator. Choose one in Workspace settings.")}</p>}
      {stopped && coordinator_unavailable && <p className="text-ask">{t("We couldn’t verify the coordinator after removal. Check Workspace settings.")}</p>}
      {!!made.length && status !== "complete" && <p>{t("Created in your account")} · <bdi>{made.map(({ agent }) => agent.name).join(", ")}</bdi></p>}
      {!!removed.length && <p>{t("Specialists removed")} · <bdi>{removed.join(", ")}</bdi></p>}
      {agents.map(({ agent, step: { active_share, share_pending } }) => active_share
        ? <div key={agent.ref} className="space-y-1">
            <p className="type-body-strong">{t("{{name}} is still shared.", { name: agent.name })}</p>
            <p>{t("Workspace tools")} · {tools[active_share.tools]}</p>
            <p>{t("Who can assign work")} · {assignmentLabels()[active_share.access]}</p>
          </div>
        : share_pending && <p key={agent.ref}>{t("Sharing is still pending for {{name}}.", { name: agent.name })}</p>)}
      {canStop && <StepList card={card} show="left" />}
      {canStop && <div className="space-y-2">
        {canRetry && <Button disabled={change.isPending} onClick={() => change.mutate({ resume: true })}>{t("Continue")}</Button>}
        <div className="flex flex-wrap items-center gap-2 border-t border-line pt-2">
          <Button variant="quiet" disabled={change.isPending} onClick={() => change.mutate({ stop: true }, { onSuccess: onStopped })}>
            {t("Stop setup")}
          </Button>
          <p className="min-w-40 flex-1 text-muted-foreground">{t("What was created stays. The remaining steps won’t run.")}</p>
        </div>
      </div>}
      {status === "paused" && !!made.length && <div className="space-y-2 border-t border-line pt-2">
        {made.map(({ step, agent }) => step.live_coordinator &&
          <p key={agent.ref}>{t("Choose another coordinator before removing {{name}}.", { name: agent.name })}</p>)}
        {coordinator_unavailable && <p>{t("Removal is unavailable until the current coordinator can be checked.")}</p>}
        {change.data?.progress?.status === "paused" && change.variables && "removal_review" in change.variables &&
          <p role="status">{t("The team changed. Review the updated list before removing anyone.")}</p>}
        {removal_review && !coordinator_unavailable && !!removable.length && <>
          <p>{t("Removal deletes these specialists and withdraws their shares.")} <bdi>{removable.join(", ")}</bdi></p>
          <Button variant="quiet" disabled={change.isPending} onClick={() => change.mutate({ removal_review }, {
            onSuccess: next => { if (next.progress?.status === "stopped") onStopped?.(next); },
          })}>{t("Remove created specialists")}</Button>
        </>}
        {refresh && <Button variant="text" disabled={change.isPending} onClick={refresh}>{t("Refresh")}</Button>}
      </div>}
      {workspace && status !== "running" && <a className="type-action-link text-violet-deep"
        href={"/assistant/workspaces?workspace=" + workspace + (checkCoordinator ? "&settings=1" : "&map=team")}>
        {checkCoordinator ? t("Open workspace settings") : t("Open workspace")}
      </a>}
      {change.error?.message === "400" && change.variables && "removal_review" in change.variables
        ? <p role="alert" className="text-ask">{t("We couldn’t remove the specialists. Try again in a moment.")}</p>
        : change.error && <Problem error={change.error} />}
    </section>;
  }
  const title = {
    running: t("Creating workspace…"), paused: t("Setup needs your attention"),
    complete: t("Workspace created"), stopped: t("Setup stopped"),
  }[status];
  return <section className="space-y-3 type-secondary">
    <p role="status" className="type-body-strong text-foreground">{title}</p>
    {stopped ? <>
      {steps.some(step => step.status === "done") && <details>
        <summary className="mb-2 cursor-pointer type-secondary-emphasis">{t("Completed steps")}</summary>
        <StepList card={card} show="done" />
      </details>}
      {steps.some(step => step.status !== "done") && <>
        <p className="type-secondary-emphasis">{t("Still to do")}</p>
        <StepList card={card} show="left" />
        <p>{workspace ? t("Finish these steps on the workspace page or ask NyxBot for help.")
          : t("Check your workspaces first, then ask NyxBot to help with the remaining steps.")}</p>
      </>}
    </> : <StepList card={card} />}
    {status === "paused" && workspace && permissions.map(step => step.index !== null &&
      <CmaSetupDecision key={step.index} card={card} scope={scope} index={step.index} />)}
    {!stopped && !card.prepared_by && card.agents.some(a => a.kind === "connected") && <p>{t("Keep the connected app open for its agents. For command-line agents, sign in with NyxID on your computer.")}</p>}
    <ComputerLinks card={card} scope={scope} />
    {card.plan.goal && !card.progress.start_goal && <p>{t("The goal will not start automatically.")}</p>}
    {status === "paused" && needsReview && <p>{t("Stop setup to finish the remaining steps yourself or with NyxBot.")}</p>}
    {replacePrefix && !card.progress.suggested_prefix && <p>{t("This draft has 32 versions. Ask NyxBot for a new proposal.")}</p>}
    {replacePrefix && card.progress.suggested_prefix && <PrefixChoice key={card.version} card={card} pending={change.isPending}
      resume={key_prefix => change.mutate({ resume: true, key_prefix })} />}
    {change.error && <Problem error={change.error} />}
    <div className="flex flex-wrap items-center gap-3">
      {canRetry && <Button variant={needsReview ? "quiet" : undefined} disabled={change.isPending}
        onClick={() => change.mutate({ resume:true })}>{needsReview ? t("Retry other steps") : t("Try again")}</Button>}
      {workspace && <a className="type-action-link text-violet-deep" href={"/assistant/workspaces?workspace=" + workspace + "&map=team"}>{t("Open workspace")}</a>}
    </div>
    {canStop && <div className="flex flex-wrap items-center gap-2 border-t border-line pt-2">
      <Button variant="quiet" disabled={change.isPending} onClick={() => change.mutate({ stop:true }, {
        onSuccess: next => { if (next.progress?.status === "stopped") onStopped?.(next); },
      })}>{t("Stop setup")}</Button>
      <p className="min-w-40 flex-1 text-muted-foreground">{t("What was created stays. The remaining steps won’t run.")}</p>
    </div>}
  </section>;
}

function Summary({ scope, card, onStopped, refresh }: { scope: Scope; card: Proposal; onStopped?: OnStopped; refresh?: () => void }) {
  const open = useOpenWorkspaceChat();
  return <article className="space-y-3 rounded-2xl border border-line bg-box p-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 className="type-section-heading">{card.plan.workspace_id ? card.audience.name : card.plan.name}</h2>
      {open && isNyxAgentConversationId(scope.conversation) &&
        <Button variant="text" data-workspace-chat={scope.conversation} aria-haspopup="dialog"
          onClick={event => open(scope.conversation, event.currentTarget)}>{t("Open in chat")}</Button>}
    </div>
    <Progress card={card} scope={scope} onStopped={onStopped} refresh={refresh} />
  </article>;
}

function PendingCard({ scope, row, onStopped }: { scope: Scope; row: Reference; onStopped: OnStopped }) {
  const query = useProposal(scope, row);
  if (query.error) return <Problem error={query.error} retry={() => void query.refetch()} />;
  if (!query.data) return null;
  return <Summary scope={scope} card={query.data} onStopped={onStopped} refresh={() => void query.refetch()} />;
}

export function PendingSetups({ owner, revision, workspace }: { owner: string; revision: number; workspace?: string }) {
  const scope = { owner, revision, conversation: "" };
  const list = usePendingSetups(scope);
  // Keep the immediate result visible on this page after it leaves /pending.
  const [stopped, showResult] = useState<Proposal>();
  return <>
    {stopped && <Summary card={stopped} scope={{ ...scope, conversation: stopped.conversation_id }} />}
    {list.data?.filter(row => row.proposal_id !== stopped?.proposal_id && (!workspace || row.progress?.workspace_id === workspace)).map(row =>
      <PendingCard key={row.proposal_id} scope={{ ...scope, conversation: row.conversation_id }} row={row} onStopped={showResult} />)}
  </>;
}
