import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { TemplateDecision, TemplatePreview } from "./template-decision";
import { Hire } from "./hire";
import { WorkspaceDecision } from "../workspace-action";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { ArrowRight, CheckCircle2, ChevronRight, Coins, Pencil, ShieldCheck, Users } from "lucide-react";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Sheet, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { useProposal, useProposalChange, useProposals, type Change, type Scope } from "@/hooks/use-workspace-setup";
import { unlimitedStarts } from "@/hooks/use-workspace-starts";
import { translateUi as t, useUiTranslation } from "@/i18n/use-ui-translation";
import type { Proposal, Reference } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_PANEL_SCRIM } from "../ui/surfaces";
import { DecisionButton } from "../workspace-decision-button";
import { draft, payerName, reviewRetry } from "./labels";
import { Blocked, Problem } from "./common";
import { Changes, Diagram } from "./diagram";
import { Editor } from "./edit";
import { ComputerLinks, Progress } from "./progress";
import { SetupCosts } from "../workspace-costs";
import { Review, TeamAccess } from "./review";
import { ComputerDecision } from "../workspace-computer";
import { RoleDecision } from "../workspace-roles";
import { LeaveDecision } from "../workspace-leave";
import { CmaDecision } from "./cma-decision";
import { AnswerCard } from "./answer";
import { StartLimitDecision } from "../workspace-start-limit";
import { SharingDraft } from "./sharing";

type Receipt = { id: string; template?: boolean; message?: string; text: ReactNode };

export default function WorkspaceProposals({ replyTurn, messageKey, available = true, ...scope }: Scope & { replyTurn?: string; messageKey?: string; available?: boolean }) {
  useUiTranslation();
  const list = useProposals(scope, available);
  const templates = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES);
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const [selected, select] = useState<string>();
  // A live refresh can retire a button before its mutation returns. Only a
  // confirmed response may replace it with a result in this conversation.
  const [receipts, save] = useState<Receipt[]>([]);
  const result = (id: string, template = false) => (text: ReactNode) => save(previous => [
    ...previous.filter(item => item.id !== id && item.message === messageKey),
    { id, message: messageKey, text, template },
  ]);
  const pending = (id: string) => !receipts.some(item => item.id === id);
  const { proposals: rows = [], sharing, cma_button: cma, leave_button: leave, computer_button: computer,
    template_button: template, role_button: role, settings_button: settings, action_button: action, answers } = list.error ? {} : list.data ?? {};
  const current = rows.find(row => row.proposal_id === selected) ?? rows[0];
  return <>
    {list.error && <Problem error={list.error} retry={() => void list.refetch()} />}
    {list.data?.plan_unavailable && <div role="alert" className="space-y-2 p-3 type-secondary text-ask">
      <p>{t("A selection in the app’s plan is unavailable. Check access and reload, or ask the app for a new plan.")}</p>
      <Button variant="quiet" onClick={() => void list.refetch()}>{t("Reload")}</Button>
    </div>}
    {current && <div className="shrink-0 space-y-2 [overflow-wrap:anywhere]">
      {rows.length > 1 && <NativeSelect aria-label={t("Workspace proposals")} className="rounded-xl border-line bg-box"
        value={current.proposal_id} onChange={e => select(e.target.value)}>
        {rows.map((row, i) => <option key={row.proposal_id} value={row.proposal_id}>
          {t("Proposal {{number}}", { number: rows.length - i })} · {draft(row.version)}
        </option>)}
      </NativeSelect>}
      <Current key={current.proposal_id} reference={current} scope={scope} reload={() => void list.refetch()} />
    </div>}
    {receipts.map(item => item.message === messageKey && (!item.template || (templates && guild)) &&
      <div key={item.id} role="status" className="type-body">{item.text}</div>)}
    {computer && <ComputerDecision key={computer} proposal={computer} conversation={scope.conversation} replyTurn={replyTurn} />}
    {answers?.map(answer => pending(answer.code) &&
      <AnswerCard key={answer.code} answer={answer} scope={scope} onResult={result(answer.code)} />)}
    {template && pending(template) && <TemplateDecision key={template} id={template} scope={scope} onResult={result(template, true)} />}
    {role && pending(role) && <RoleDecision key={role} proposal={role} conversation={scope.conversation} onResult={result(role)} />}
    {action && pending(action) && <WorkspaceDecision key={action} proposal={action} conversation={scope.conversation} onResult={result(action)} />}
    {settings && pending(settings) && <StartLimitDecision key={settings} proposal={settings} conversation={scope.conversation} onResult={result(settings)} />}
    {leave && pending(leave) && <LeaveDecision key={leave} proposal={leave} conversation={scope.conversation} onResult={result(leave)} />}
    {cma && pending(cma) && <CmaDecision key={cma} id={cma} conversation={scope.conversation} onResult={result(cma)} />}
    {sharing && pending(sharing.id) && <SharingDraft key={sharing.id} draft={sharing} scope={scope} onResult={result(sharing.id)} />}
  </>;
}

function Current({ reference, scope, reload, full }: { reference: Reference; scope: Scope; reload: () => void; full?: boolean }) {
  const templates = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES);
  const sharing = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const [version, view] = useState<number>();
  const query = useProposal(scope, reference, version);
  const expires = Date.parse(query.data?.expires_at ?? reference.expires_at);
  const [reloading, setReloading] = useState(false);
  const [expired, expire] = useState(() => Date.now() >= expires);
  useEffect(() => {
    // Running and paused jobs outlive the draft. Only terminal cards have
    // a real expiry within the browser timer range.
    if (expires - Date.now() > 2_147_483_647) return;
    const timer = setTimeout(() => expire(true), Math.max(0, expires - Date.now()));
    return () => clearTimeout(timer);
  }, [expires]);
  function refresh() {
    view(undefined);
    reload();
    if (!version) {
      setReloading(true);
      void query.refetch().finally(() => setReloading(false));
    }
  }
  if (expired) return <Problem error={new Error("410")} />;
  if (query.error) return <>
    <Problem error={query.error} retry={refresh} />
    {version && <Button variant="quiet" onClick={() => view(undefined)}>{t("Latest draft")}</Button>}
  </>;
  if (reloading || !query.data) return <p role="status" className="type-secondary">{t("Loading proposal…")}</p>;
  const card = query.data;
  if (card.template && !(templates && sharing)) return null;
  if (card.plan.workspace_id) return <Hire key={card.digest} card={card} scope={scope} refresh={refresh} />;
  if (!full && !version && card.status === "approved" && card.progress?.status === "complete") {
    const workspace = card.progress.workspace_id;
    return <article aria-label={t("Workspace proposal")} className="flex flex-wrap items-center gap-x-4 gap-y-1 rounded-2xl border border-line bg-box px-4 py-2">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <CheckCircle2 aria-hidden className="size-4 shrink-0 text-done" />
        <bdi className="type-body-strong">{card.plan.name}</bdi>
        <span role="status" className="type-secondary text-muted-foreground">{t("Workspace created")}</span>
      </div>
      {workspace && <a className="type-action-link text-violet-deep" href={"/assistant/workspaces?workspace=" + workspace + "&map=team"}>{t("Open workspace")}</a>}
      <ComputerLinks card={card} scope={scope} compact />
      <Dialog>
        <DialogTrigger asChild><Button variant="text">{t("View setup")}<ChevronRight /></Button></DialogTrigger>
        <DialogContent aria-describedby={undefined} className="md:max-w-3xl [overflow-wrap:anywhere]">
          <DialogTitle className="pr-8">{t("Workspace proposal")}</DialogTitle>
          <Current full reference={reference} scope={scope} reload={reload} />
        </DialogContent>
      </Dialog>
    </article>;
  }
  return <Card key={query.data.version + query.data.status} card={query.data} scope={scope} view={view} refresh={refresh} />;
}

type Panel = { type: "edit"; ref?: string } | { type: "review"; ref: string } | { type: "approve" };

export function Card({ card, scope, view, refresh }: {
  card: Proposal; scope: Scope; view?: (version?: number) => void; refresh: () => void;
}) {
  const [panel, show] = useState<Panel>();
  const [start, setStart] = useState(false);
  const [checks, setChecks] = useState(0);
  const [coordinator, confirm] = useState(false);
  const opener = useRef<HTMLElement | null>(null);
  const lock = useRef(false);
  const sheet = useRef<HTMLDivElement>(null);
  // Keep each agent's identity and permissions in view when advancing
  // from the bottom of a long review, including for keyboard users.
  useEffect(() => {
    if (!panel || !sheet.current) return;
    sheet.current.scrollTop = 0;
    sheet.current.focus({ preventScroll: true });
  }, [panel]);
  const change = useProposalChange(scope, card);
  const { plan, version } = card;
  const older = card.current_version !== version;
  const approved = card.status === "approved";
  const chief = card.agents.find(a => a.ref === plan.coordinator)!;
  const agent = panel?.type === "review" ? card.agents.find(a => a.ref === panel.ref) : undefined;
  const blocked = card.agents.filter(a => !a.ready && !a.open);
  const next = card.agents.find(a => a.ready && !card.confirmed_agents.includes(a.ref));
  const editable = !older && !approved;
  const canEditPlan = editable && !scope.review;
  const team = editable && card.confirm_team;
  const canApprove = !card.refresh_required && !next && !blocked.length && card.can_approve && editable;
  const pending = change.isPending;
  function open(next: Panel) {
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    confirm(false);
    show(next);
  }
  function submit(body: Change) {
    if (!editable || lock.current || pending) return;
    lock.current = true;
    change.mutate(body, {
      onSuccess(result) {
        const remaining = result.agents.find(a => a.ready && !result.confirmed_agents.includes(a.ref));
        show("agent_ref" in body && remaining ? { type: "review", ref: remaining.ref } : undefined);
      },
      onSettled() { lock.current = false; },
    });
  }
  const retry = scope.review && reviewRetry(change.error, change.variables);
  if (change.error && !retry && (scope.review || change.error.message !== "400")) return <Problem error={change.error} retry={() => {
    show(undefined);
    refresh();
    change.reset();
  }} />;
  const error = retry ? <p role="alert" className="text-ask">{retry}</p> : change.error && <Problem error={change.error} />;
  const refreshReview = () => submit(scope.review ? { plan, refresh_only: true } : { plan });
  const startGoal = !chief.open && plan.goal && <Label className="mb-4 flex items-start gap-2">
    <input type="checkbox" className="mt-1 accent-violet-deep" checked={start} onChange={e => setStart(e.target.checked)} />
    {t("Start the goal now")}
  </Label>;
  return <article aria-label={t("Workspace proposal")} className="overflow-hidden rounded-[20px] border border-line bg-box shadow-box">
    <header className="px-3.5 py-3 sm:px-5 sm:py-4">
      <div className="flex flex-wrap items-center gap-2 type-secondary">
        <span role="status" className="rounded-md bg-lilac-soft px-2 py-0.5 type-group-label text-violet-deep">{draft(version)}</span>
        <span className="min-w-20 flex-1">{plan.organization_id ? <>{card.audience.name} · {t("Organization workspace")}</> : t("Personal workspace")}</span>
        {canEditPlan && <Button variant="text" onClick={() => open({ type: "edit" })}><Pencil />{t("Edit")}</Button>}
      </div>
      <div className="mb-1 mt-3 flex flex-wrap items-center justify-between gap-2">
        <h2 className="type-section-heading">{plan.name}</h2>
        <span className="type-secondary text-text-tertiary">{t("Key prefix")} · {plan.key_prefix}</span>
      </div>
      {card.prepared_by && <p className="type-secondary text-muted-foreground">{t("Prepared by")} · <bdi>{card.prepared_by}</bdi></p>}
      {card.prepared_by && editable && <p className="type-secondary text-muted-foreground">{t("The app can see setup progress and the IDs of the workspace, agents and departments created here.")}</p>}
      {plan.goal && <p className="type-body text-muted-foreground">{plan.goal}</p>}
      {view && version > 1 && <Changes card={card} scope={scope} view={() => view(version - 1)} />}
      {older && <div className="mt-2 flex flex-wrap items-center justify-between gap-2 type-secondary">
        {t("Older drafts are read-only.")}<Button variant="quiet" onClick={() => view?.()}>{t("Latest draft")}</Button>
      </div>}
    </header>
    <Diagram card={card} review={ref => open({ type: "review", ref })} />
    <footer className="space-y-3 px-3.5 py-4 type-secondary text-muted-foreground sm:px-5">
      <p className="flex items-center gap-2"><Users className="size-4 shrink-0" /><span>{t("People with access")} · {plan.organization_id
        ? card.audience.name : t("Only you")}</span></p>
      <p className="flex items-center gap-2"><Coins className="size-4 shrink-0" />{t("Who pays")} · {Array.from(new Set(card.agents.filter(a => !a.open).map(a => payerName(card, scope.owner, a)))).join(" · ")}</p>
      {card.template && <details className="space-y-2">
        <summary className="cursor-pointer type-secondary-emphasis text-foreground">{t("Review template")}</summary>
        <TemplatePreview content={card.template} />
      </details>}
      {plan.departments.filter(d => d.instructions || d.description).map(d => <details key={d.name} className="space-y-2">
        <summary className="cursor-pointer type-secondary-emphasis text-foreground">{t("Department details")} · <bdi>{d.name}</bdi></summary>
        {d.description && <p dir="auto" className="whitespace-pre-wrap type-body">{d.description}</p>}
        {d.instructions && <>
          <h3 className="type-secondary-emphasis">{t("Instructions")}</h3>
          <p dir="auto" className="max-h-72 overflow-y-auto whitespace-pre-wrap type-body">{d.instructions}</p>
        </>}
      </details>)}
      {!approved && <p className="type-body text-foreground">{chief.open ? t("The workspace will have no coordinator.")
        : t("{{name}} will coordinate the team and can read all work in this workspace.", { name: chief.name })}</p>}
      {card.create_ready && panel?.type !== "approve" && <SetupCosts card={card} owner={scope.owner} checks={setChecks} />}
      {!card.create_ready && card.daily_starts && <p>{t("Daily limit")} · {card.daily_starts < unlimitedStarts ? t("{{count}} starts in 24 hours", { count: card.daily_starts }) : t("No limit")}</p>}
      {card.needs_review && <div className="space-y-2 text-ask" role="alert">
        <p>{t("Review changes to access or settings for these agents.")} {card.agents.filter(a => card.changed_agents?.includes(a.ref)).map(a => a.name).join(", ")}</p>
        {editable && <Button variant="quiet" disabled={pending} onClick={refreshReview}>{t("Refresh review")}</Button>}
      </div>}
      {!approved && <TeamAccess card={card} owner={scope.owner} />}
      {approved && card.agents.filter(a => a.kind === "connected" && a.ready).map(a => <p key={a.ref}>{a.name} · {t("Starts when its runner is connected")}</p>)}
      {blocked.map(a => <div className="flex flex-wrap items-center gap-3" key={a.ref}>
        <Blocked agent={a} />
        {canEditPlan && <Button variant="quiet" onClick={() => open({ type: "edit", ref: a.ref })}>{t("Replace agent")}</Button>}
      </div>)}
      {!panel && error}
      {editable && !card.needs_review && card.refresh_required && <Button variant="quiet" disabled={pending} onClick={refreshReview}>{t("Refresh review")}</Button>}
      {card.progress && <Progress card={card} scope={scope} />}
      {!!card.open_roles?.length && <details className="space-y-2" open>
        <summary className="type-body-strong">{t("Open roles")}</summary>
        {card.open_roles.map(role => <div key={role.ref}>
          <p className="type-secondary-emphasis"><bdi>{role.title}</bdi> · {role.job}</p>
          <p>{[...role.departments.map(d => d.name), ...role.needs.filter(n => n !== "needs a computer"),
            role.needs_computer && t("Needs a computer")].filter(Boolean).join(" · ")}</p>
          {canEditPlan && <Button variant="text" onClick={() => open({ type: "edit", ref: role.ref })}>{t("Fill role")}</Button>}
        </div>)}
      </details>}
      {approved && !card.progress && <p role="status" className="flex items-center gap-2 type-body-strong text-foreground">
        <CheckCircle2 className="size-5 shrink-0 text-done" />
        {t("Approval recorded. Nothing has been created and no work has started.")}
      </p>}
      {editable && <div data-review-actions className="space-y-3">
        {scope.review && team && <p>{t("Create this workspace with the reviewed agents and access. The coordinator can read all work in it.")}</p>}
        {team && <>
          {startGoal}
          <DecisionButton review={scope.review} key={String(start)} disabled={pending || (start && checks > 0)} onClick={() => submit({ confirm_team: true, confirm_coordinator: true, start_goal: start })}>
            <ShieldCheck />{t("Create workspace")}
          </DecisionButton>
        </>}
        {!team && !card.needs_review && !card.refresh_required && <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="min-w-36 flex-1">{t("Nothing created yet.")} {version > 1 && t("Older drafts are read-only.")}</span>
          {canApprove ? <Button onClick={() => open({ type: "approve" })}>{t("Review approval")}<ArrowRight /></Button>
            : <Button disabled={!next} onClick={() => next && open({ type: "review", ref: next.ref })}>
              {t("Review access")}{!!card.confirmed_agents.length && <span>{card.confirmed_agents.length}/{card.agents.length - (card.open_roles?.length ?? 0)}</span>}<ArrowRight />
            </Button>}
        </div>}
        {scope.review && <DecisionButton review={scope.review} variant="deny" disabled={pending} onClick={() => submit({ stop: true })}>{t("Decline")}</DecisionButton>}
      </div>}
    </footer>
    <Sheet open={!!panel} onOpenChange={open => {
      if (!open && !pending) { show(undefined); change.reset(); }
    }}>
      <SheetContent ref={sheet} tabIndex={-1} side="panel" overlayClassName={ASSISTANT_PANEL_SCRIM} className="flex w-[min(496px,calc(100vw-24px))] flex-col gap-0 overflow-y-auto p-4 [overflow-wrap:anywhere] sm:p-6"
        aria-describedby={undefined} onCloseAutoFocus={e => { e.preventDefault(); opener.current?.focus(); }}>
        <p className="mb-4 flex flex-wrap items-center gap-2 pr-8 type-secondary text-muted-foreground">
          <span className="min-w-0 truncate">{plan.name}</span><ChevronRight className="size-3" />{draft(version)}
          {agent && <><ChevronRight className="size-3" />{t("Agent {{index}} of {{total}}", { index: card.agents.indexOf(agent) + 1, total: card.agents.length })}</>}
        </p>
        {panel?.type === "edit" && editable &&
          <Editor card={card} scope={scope} initial={panel.ref} issue={change.error} save={(plan, daily_starts) => submit({ plan, daily_starts })} pending={pending} error={error} />}
        {agent && <Review key={agent.ref} agent={agent} scope={scope} card={card} pending={pending} error={error}
          submit={editable && !team && !card.needs_review ? submit : undefined} edit={canEditPlan ? () => show({ type: "edit", ref: agent.ref }) : undefined} />}
        {panel?.type === "approve" && canApprove && <>
          <SheetTitle>{t("Review approval")}</SheetTitle>
          <p className="mt-4 type-body">{plan.goal}</p>
          {card.create_ready ? <>
            <p className="my-4 type-body">{chief.open ? t("The workspace will have no coordinator.") : t("Create this workspace with the reviewed agents and access. The coordinator can read all work in it.")}</p>
            {!!card.open_roles?.length && <p className="my-4 type-body">{t("Open roles stay empty. Departments with no lead will be skipped.")}</p>}
            <SetupCosts card={card} owner={scope.owner} checks={setChecks} />
            {startGoal}
          </> : <p className="my-4 type-body">{t("This records your decision for draft {{version}} only. It will not create anything or start work.", { version })}</p>}
          <div data-review-actions>
            <Label className="mb-5 flex items-start gap-2">
              <input type="checkbox" className="mt-1 accent-violet-deep" checked={coordinator} onChange={e => confirm(e.target.checked)} />
              {chief.open ? t("Create without a coordinator") : t("I confirm {{name}} as coordinator.", { name: chief.name })}
            </Label>
            {error}
            <DecisionButton review={scope.review} key={String(start)} disabled={!coordinator || pending || (start && checks > 0)} onClick={() => submit(card.create_ready ? { confirm_coordinator:true, start_goal:!chief.open && start } : { confirm_coordinator:true })}>
              <ShieldCheck />{card.create_ready ? t("Create workspace") : t("Approve draft {{version}}", { version })}
            </DecisionButton>
          </div>
        </>}
      </SheetContent>
    </Sheet>
  </article>;
}
