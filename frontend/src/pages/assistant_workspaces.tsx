import { AgentSetup } from "@/components/assistant/workspace-agent-setup";
import { canContinue } from "@/components/assistant/workspace-board/model";
import { WorkspaceText } from "@/components/assistant/workspace-text";
import "@/components/assistant/workspace-pages.css";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { workspaceDraftKey } from "@/lib/assistant/search";
import { cardText } from "@/lib/assistant/card-text";
import { WorkspaceSpendLimits } from "@/components/assistant/workspace-spend-limits";
import { refusedMaximum, spendChanges, spendFields } from "@/lib/assistant/workspace-spend";
import { startsRange, unlimitedStarts, useStartsMaximum } from "@/hooks/use-workspace-starts";
import { WorkspaceCosts } from "@/components/assistant/workspace-costs";
import { useOpenWorkspaceChat } from "@/components/assistant/workspace-chat-context";
import { WorkspaceAgentChat, WorkspaceChatDirectory, WorkspaceChats } from "@/components/assistant/workspace-chat";
import { WorkspaceRefusal, type RefusedRead } from "@/components/assistant/workspace-refusal";
import { CopyWork, WorkspaceLifecycle } from "@/components/assistant/workspace-action";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { appointment, workspaceLabels } from "@/lib/assistant/workspace-labels";
import { Capacity, CapacityVisible, ServiceWait } from "@/components/assistant/workspace-capacity";
import { WorkspaceCmaAgents } from "@/components/assistant/workspace-cma-agents";
import { failureMessage } from "@/components/assistant/workspace-failure";
import { WorkCost, WorkFailure, WorkSearch, WorkTime } from "@/components/assistant/workspace-work";
import { WORKSPACE_TAB_WIDTH } from "@/components/assistant/ui/surfaces";
import { WorkspaceStreamStatus } from "@/components/assistant/workspace-stream-status";
import { WorkspaceStop } from "@/components/assistant/workspace-stop";
import { WorkspaceReply } from "@/components/assistant/workspace-guidance";
import { WorkReview } from "@/components/assistant/workspace-reviews";
import { personalNeeds, type Need, type Wait } from "@/schemas/workspace-map";
import { myAsk, offlineLabel, type WaitViewer } from "@/components/assistant/workspace-map/model";
import { agentAskLine, agentAsks, passReason, useAskTime, workspaceDate as date, type EscalationContact } from "@/lib/assistant/workspace-question";
import { WorkspaceEdit } from "@/components/assistant/workspace-edit";
import { WorkspaceReviewer } from "@/components/assistant/workspace-reviewer";
import { CreationNotice, CreationRepair } from "@/components/assistant/workspace-leadership";
import { AgentKeys } from "@/components/assistant/workspace-agent-keys";
import { AddComputer, ComputerStatus, ConnectComputer } from "@/components/assistant/workspace-computer";
import { WorkspaceTemplates } from "@/components/assistant/workspace-setup/template-library";
import { PendingSetups } from "@/components/assistant/workspace-setup/progress";
import { lazy, Suspense, useEffect, useId, useState, type ReactNode } from "react";
import { InvitationLanding, InvitationManager } from "@/components/assistant/workspace-invitations";
import { DepartmentRouting, Departments, DirectoryStatus } from "@/components/assistant/workspace-departments";
import { PersonalWorkspaceAgents, WorkspaceShareActions, WorkspaceAgentPicker, WorkspaceSharingIssues } from "@/components/assistant/workspace-agents";
import { toast } from "sonner";
import { LimitHold } from "@/components/assistant/workspace-activity/room";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { Columns3, GitBranch, History, List, Network, ArrowLeft, Bot, Building2, CheckCircle2, ChevronRight, Circle, CircleAlert, CircleDashed, CircleDot, Clock3, Layers3, Plus, UserRound } from "lucide-react";
import { RecurringWork, RecurringReview } from "@/components/assistant/workspace-recurring";
import { AgentSwitch } from "@/components/assistant/workspace-switch";
import { PeopleRoles } from "@/components/assistant/workspace-roles";
import { LeaveWorkspace } from "@/components/assistant/workspace-leave";
import { Button } from "@/components/ui/button";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useAppForm } from "@/components/ui/form";
import { useVisualViewportBounds } from "@/lib/form-viewport";
import { choiceLabel, words } from "@/components/assistant/workspace-workflows/words";
import { StoppedItem } from "@/components/assistant/workspace-workflows/stopped";
import { useDecisionRelease } from "@/hooks/use-workflows";
import { useFeature } from "@/hooks/use-feature-flag";
import {
  retryWorkspaceRead, useItemAgents, useReadRefused, useShareReturn, useWorkspaceChange, useWorkspacePages, useWorkspaceRead, useWorkspaceStream, useWorkspaceWaits,
  type Board, type Session, type WorkspacePages as Pages,
} from "@/hooks/use-assistant-workspaces";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { translateErrorMessage } from "@/lib/error-messages";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import * as schema from "@/schemas/assistant_workspaces";
import type { Access, Action, Actor, Agent, Decision, Department, Item, Membership, Question } from "@/schemas/assistant_workspaces";

const Activity = lazy(() => import("@/components/assistant/workspace-activity"));
const Workflows = lazy(() => import("@/components/assistant/workspace-workflows"));
const WorkspaceMap = lazy(() => import("@/components/assistant/workspace-map"));
const WorkspaceBoard = lazy(() => import("@/components/assistant/workspace-board"));
const route = "/assistant/workspaces";

function BoardSwitch({ workspace, tasks = false, map = false, activity = false, workflows = false }: {
  workspace: string; tasks?: boolean; map?: boolean; activity?: boolean; workflows?: boolean;
}) {
  const contracts = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CONTRACTS);
  const style = (active: boolean) => `flex items-center gap-1.5 rounded-full px-3 py-1.5 type-secondary-emphasis focus-visible:outline-2 focus-visible:outline-violet-deep ${active ? "bg-lilac-soft text-violet-deep" : "text-muted-foreground hover:bg-overlay"}`;
  // A row of its own right under the name: the buttons beside the name differ between the views and must not move the tabs.
  return <div className="@container w-full xl:order-last"><nav aria-label={translateUi("Workspace view")} className={contracts
    ? "flex w-fit max-w-full flex-wrap gap-1 rounded-2xl border border-hairline p-1 @sm:rounded-full @max-lg:[&_svg]:hidden @max-sm:[&_a]:px-1.5"
    : "flex w-fit gap-1 rounded-full border border-hairline p-1 @max-xs:[&_svg]:hidden"}>
    <Link className={style(!tasks && !map && !activity && !workflows)} to={route} search={{ workspace }} aria-current={!tasks && !map && !activity && !workflows ? "page" : undefined}>
      <List className="size-4" />{translateUi("List")}
    </Link>
    <Link className={style(tasks)} to={route} search={{ workspace, board: 1 }} aria-current={tasks ? "page" : undefined}>
      <Columns3 className="size-4" />{translateUi("Board")}
    </Link>
    <Link className={style(map)} to={route} search={{ workspace, map: "team" }} aria-current={map ? "page" : undefined}>
      <Network className="size-4" />{translateUi("Map")}
    </Link>
    <Link className={style(activity)} to={route} search={{ workspace, activity: 1 }} aria-current={activity ? "page" : undefined}>
      <History className="size-4" />{translateUi("Activity")}
    </Link>
    {contracts && <Link className={style(workflows)} to={route} search={{ workspace, workflows: 1 }} aria-current={workflows ? "page" : undefined}>
      <GitBranch className="size-4" />{translateUi("Workflows")}
    </Link>}
  </nav></div>;
}
const secondary = "type-secondary text-text-tertiary";
const heading = "type-compact-page-title sm:type-page-title tracking-tight";
const prose = "whitespace-pre-wrap [overflow-wrap:anywhere] type-body";
const row = "flex min-w-0 items-center gap-3 border-b border-hairline py-3.5";

function ModelLabel({ model }: { model?: string }) {
  if (!model) return null;
  return <p className="type-secondary text-text-secondary [overflow-wrap:anywhere]">
    {translateUi("Model")} · <bdi>{model === "Default model" ? translateUi("Default model") : model}</bdi>
  </p>;
}

function PublicDetails({ agent }: { agent: Agent }) {
  return <div className="type-secondary text-text-secondary [overflow-wrap:anywhere]">
    {agent.description && <p className="whitespace-pre-wrap">{agent.description}</p>}
    <AgentSetup setup={agent.runs_with} />
    {!agent.runs_with?.model && !agent.runs_with?.default_model && <ModelLabel model={agent.model} />}
    <Capacity wait={agent.local_wait} />
    {!!agent.skills?.length && <p>{translateUi("Skills")} · <bdi>{agent.skills.map(s => s.name).join(" · ")}</bdi></p>}
  </div>;
}

const finished = ["completed", "failed", "canceled", "rejected", "closed"];
function workStatus(item: Item) {
  if (item.closed_at && !finished.includes(item.status)) return "closed";
  return item.waits_for_parts && item.status === "working" ? "waiting" : item.status;
}

/** Each status once. What is still open comes before everything that is finished. */
function sections(statuses: string[]): string[] {
  return Array.from(new Set(statuses)).sort((a, b) => Number(finished.includes(a)) - Number(finished.includes(b)));
}

function label(code: string): string {
  const labels: Record<string, string> = {
    closed: translateUi("Work ended"), owner: translateUi("Owner"), admin: translateUi("Admin"), member: translateUi("Member"), viewer: translateUi("Viewer"),
    backlog: translateUi("Backlog"), queued: translateUi("Queued"), working: translateUi("In progress"),
    waiting: translateUi("Waiting"), in_review: translateUi("In review"), completed: translateUi("Completed"),
    failed: translateUi("Failed"), canceled: translateUi("Canceled"), rejected: translateUi("Rejected"),
    asks: translateUi("Waiting for answers"), children: translateUi("Waiting for plan parts"),
    authorization: translateUi("Waiting for authorization"), time: translateUi("Scheduled"), decision: translateUi("Decision needed"),
    blocked: translateUi("Blocked"), not_before: translateUi("Scheduled"), unrouted: translateUi("Needs an assignee"),
    capacity: translateUi("Waiting for capacity"), limit: translateUi("Limit reached"),
    healthy: translateUi("Connected"), retrying: translateUi("Reconnecting"), suspended: translateUi("Suspended"),
    stopped: translateUi("Workspace stopped"), active: translateUi("Active"), paused: translateUi("Paused"), archived: translateUi("Archived"),
    submitted: translateUi("Submitted"), handed_off: translateUi("Handed off"), released: translateUi("Released"),
    expired: translateUi("Expired"), revoked: translateUi("Revoked"), open: translateUi("Open"),
    answered: translateUi("Answered"), approve: translateUi("Accepted"), request_changes: translateUi("Changes requested"),
    review: translateUi("Review the result"), routing: translateUi("Assignment needed"),
    runtime: translateUi("Connected service"), trigger: translateUi("Automatic start"), question: translateUi("Question"),
    accept: translateUi("Accepted"), cancel: translateUi("Canceled"), continue: translateUi("Continue"), reassign: translateUi("Reassign"),
    agent: translateUi("Agent"), department: translateUi("Department"), system: translateUi("System"), unknown: translateUi("Unknown"),
  };
  return Object.hasOwn(labels, code) ? labels[code]! : translateUi("Unknown");
}

function problem(error: unknown, command?: Command | "new_workspace" | "reviewer") {
  if (error instanceof ApiError) {
    if (command === "answer" && "problems" in error.errorResponse && Array.isArray(error.errorResponse.problems) &&
        error.errorResponse.problems.some(p => p?.path === "/answer/text" || p?.path === "/answer/note")) return translateUi("Check your answer and try again.");
    const limit = workspaceLimit(error.errorResponse.error);
    if (limit) return limit;
    switch (error.errorResponse.error) {
      case "already_answered": return translateUi("Someone already answered this question or the work closed.");
      case "open_children": return translateUi("Finish the open plan parts first.");
      case "workspace_stopped": return translateUi("This workspace is stopped by a platform administrator.");
      case "reviewer_unavailable": return translateUi("This reviewer is not available. Choose another one.");
      case "invalid_state":
        return command === "start" ? translateUi("This workspace can’t start this item in its current state.") : translateUi("This action is unavailable at the current stage of work.");
      case "already_exists": return command === "new_workspace"
        ? translateUi("You already have a workspace with this prefix. Choose another one.")
        : translateUi("This workspace already exists.");
      case "idempotency_in_flight": return translateUi("This request is still in progress.");
      case "idempotency_conflict": return translateUi("The earlier request had different details. Review the work and try again.");
      case "partial": return translateUi("Some workspaces may be missing. Try again later.");
      case "limit_reached": return translateUi("This workspace has reached a limit.");
      case "not_independent": return translateUi("Someone who didn’t work on this item must review it.");
      case "person_required": return translateUi("Sign in again to continue.");
    }
  }
  switch (error instanceof ApiError ? error.status : 0) {
    case 400: return translateUi("Check the details and try again.");
    case 401: return translateUi("Sign in again to continue.");
    case 403:
      if (command === "reviewer") return translateUi("Only the person who started the work, its department lead or an administrator can change the reviewer, and the agent must accept requests from you.");
      if (command === "cancel") return translateUi("Only the person who requested the work, a lead or an administrator can cancel it.");
      if (command && ["answer", "accept", "revise", "route", "decide"].includes(command)) return translateUi("Only the person asked can respond.");
      return translateUi("You don’t have access to this workspace or action.");
    case 404: return translateUi("This workspace or work item could not be found.");
    case 409: return translateUi("This action conflicts with the current state of the work.");
    case 412: return translateUi("The work changed. Review the latest version before trying again.");
    case 429: return translateUi("Too many requests. Wait a moment and try again.");
    default: return translateUi("Workspaces cannot be reached right now");
  }
}

type Load = { isPending: boolean; isError: boolean; error: unknown; refetch: () => Promise<unknown> };
function Feedback({ query, question }: { query: Load; question?: boolean }) {
  if (query.isPending) return <p role="status" className={secondary}>{translateUi("Loading…")}</p>;
  if (!query.isError) return null;
  return <div role="alert" className="flex flex-wrap items-center gap-2 type-secondary">
    {question && query.error instanceof ApiError && query.error.status === 404
      ? translateUi("This question could not be found.") : problem(query.error)}
    <Button type="button" size="sm" onClick={() => retryWorkspaceRead(query)}>{translateUi("Retry")}</Button>
  </div>;
}

function More({ query }: { query: Pages }) {
  return query.hasNextPage ? (
    <Button type="button" size="sm" className="mt-3" disabled={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>
      {translateUi("Load more")}
    </Button>
  ) : null;
}

function ownerLabel(owner: Actor) {
  return owner.type === "organization" ? translateUi("Organization") : translateUi("Personal");
}

function Back({ workspace, tasks, children }: { workspace?: string; tasks?: boolean; children: ReactNode }) {
  return <Link to={route} search={workspace ? { workspace, ...(tasks ? { board: 1 as const } : {}) } : {}} className="inline-flex max-w-full items-center gap-2 type-action-link text-text-tertiary hover:text-foreground">
    <ArrowLeft className="size-4 shrink-0" /><span className="truncate">{children}</span>
  </Link>;
}

export function WorkspacesPage() {
  useUiTranslation();
  const user = useAuthStore((s) => s.user?.id);
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const setup = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP);
  const { workspace, item, ask, comment, recurring } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  if (!user || !enabled) return <p role="status" className={secondary}>{translateUi("Workspaces are not enabled for this account.")}</p>;
  const session = { user, revision: getAssistantIdentityRevision() };
  if ((workspace !== undefined && !schema.workspaceId.safeParse(workspace).success) ||
      (comment !== undefined && (!item || !schema.id("cmt").safeParse(comment).success)) ||
      (ask !== undefined && (!workspace || !schema.id("ask").safeParse(ask).success)) ||
      (item !== undefined && (!workspace || !schema.itemId.safeParse(item).success))) {
    return <><Back>{translateUi("Workspaces")}</Back><p role="alert">{translateUi("This workspace or work item could not be found.")}</p></>;
  }
  if (recurring !== undefined) {
    if (!workspace || item || !/^recurring-[a-f0-9-]{36}$/.test(recurring)) {
      return <p role="alert">{translateUi("This workspace or work item could not be found.")}</p>;
    }
    return <WorkspaceChats><RecurringReview key={JSON.stringify([session, workspace, recurring])}
      board={{ ...session, workspace }} proposal={recurring}>
      <Workspace board={{ ...session, workspace }} recurring />
    </RecurringReview></WorkspaceChats>;
  }
  const width = workspace ? WORKSPACE_TAB_WIDTH : "max-w-5xl";
  return <WorkspaceChats><div className={`mx-auto w-full space-y-6 [overflow-wrap:anywhere] ${width}`}>
    {setup && <PendingSetups key={JSON.stringify([user,session.revision,workspace])} owner={user} revision={session.revision} workspace={workspace} />}
    {workspace ? <Workspace key={JSON.stringify([user,session.revision,workspace])} board={{ ...session, workspace }} item={item} /> : <Directory key={JSON.stringify(session)} session={session} />}
  </div></WorkspaceChats>;
}

function useReturnLink(user: string | undefined, revision: number, client_id?: string, return_to?: string) {
  const link = useShareReturn({ user: user ?? "", revision }, client_id, return_to);
  return link.isSuccess && link.isFetchedAfterMount && link.data && <div className="border-t border-hairline py-3">
    <a href={link.data.href} rel="noreferrer" referrerPolicy="no-referrer"
      className="inline-flex max-w-full flex-wrap items-center gap-x-3 gap-y-1 rounded-sm focus-visible:outline-2 focus-visible:outline-violet-deep">
      <span className="flex min-w-0 items-center gap-1.5 type-action-link text-violet-deep">
        <ArrowLeft className="size-4 shrink-0" aria-hidden />
        <bdi className="line-clamp-2">{translateUi("Back to {{name}}", { name: link.data.name })}</bdi>
      </span>
      <bdi dir="ltr" className="min-w-0 type-secondary text-text-secondary">{link.data.host}</bdi>
    </a>
  </div>;
}

const AgentSettings = lazy(() => import("@/components/assistant/workspace-agent-settings"));

export function WorkspaceAgentPage() {
  useUiTranslation();
  const { agent, tab = "overview", client_id, return_to } = useSearch({ from: "/assistantLayout/assistant/workspaces/agent" });
  const user = useAuthStore((s) => s.user?.id);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const revision = getAssistantIdentityRevision();
  const returnLink = useReturnLink(user, revision, client_id, return_to);
  if (!user) return null;
  return <div className="mx-auto w-full max-w-xl space-y-5 [overflow-wrap:anywhere]">
    <h1 className={heading}>{translateUi("Agent details")}</h1>
    {engine && agent && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(agent) && (tab === "overview" || tab === "skills")
      ? <Suspense fallback={<p role="status">{translateUi("Loading…")}</p>}>
          <AgentSettings key={JSON.stringify([user, revision, agent, tab])} owner={user} id={agent} tab={tab} />
        </Suspense>
      : <p role="alert">{translateUi("This agent is not available to you.")}</p>}
    {returnLink}
  </div>;
}

export function WorkspaceSharePage() {
  useUiTranslation();
  const { workspace, client_id, return_to } = useSearch({ from: "/assistantLayout/assistant/workspaces/share" });
  const user = useAuthStore((s) => s.user?.id);
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const sharing = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const cma = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CMA_AGENTS);
  const revision = getAssistantIdentityRevision();
  const returnLink = useReturnLink(user, revision, client_id, return_to);
  if (!user) return null;
  const message = !workspace || !schema.workspaceId.safeParse(workspace).success
    ? translateUi("This link needs a valid workspace ID.")
    : !enabled || (!cma && (!sharing || !engine))
      ? translateUi("Agent sharing isn’t enabled for your account. Ask a NyxID administrator to enable it.")
      : null;
  return <div className="mx-auto w-full max-w-xl space-y-5 [overflow-wrap:anywhere]">
    {enabled && <Back>{translateUi("Workspaces")}</Back>}
    <h1 className={heading}>{translateUi("Workspace sharing")}</h1>
    {message || !workspace ? <><p role="alert">{message}</p>{returnLink}</>
      : <ShareWorkspace key={JSON.stringify([user, revision, workspace])}
          board={{ user, revision, workspace }} local={sharing && engine} returnLink={returnLink} />}
  </div>;
}

function ShareWorkspace({ board, local, returnLink }: { board: Board; local: boolean; returnLink: ReactNode }) {
  // Recheck each step on entry, even if the board is still cached.
  const directory = useWorkspaceRead({ user: board.user, revision: board.revision, view: "mine" }, schema.directory, { staleTime: 0 });
  const place = directory.data?.workspaces.find((p) => p.id === board.workspace);
  const manage = place?.role === "admin" || place?.role === "owner";
  const allowed = directory.isSuccess && directory.isFetchedAfterMount && place?.state === "active" && (manage || place.role === "member");
  // Enter an open organization workspace as the person before checking its connections.
  const info = useWorkspaceRead({ ...board, view: "workspace" }, schema.workspace, { enabled: allowed, staleTime: 0 });
  const entered = allowed && info.isSuccess && info.isFetchedAfterMount && info.data.id === board.workspace && info.data.state === "active";
  const connections = useWorkspacePages({ ...board, view: "connections" }, schema.connection, { enabled: entered && local, staleTime: 0 });
  const connect = useWorkspaceChange(board);
  const current = !allowed ? directory : !entered || !local ? info : connections;
  if (!current.isFetchedAfterMount) return <><p role="status">{translateUi("Loading…")}</p>{returnLink}</>;
  if (current.isError && !(current.error instanceof ApiError && [403, 404].includes(current.error.status))) {
    return <><Feedback query={current} />{returnLink}</>;
  }
  if (!allowed || !entered || (local && !connections.isSuccess)) {
    return <><p role="alert">{translateUi("You don’t have access to this workspace or action.")}</p>{returnLink}</>;
  }
  return <>
    <h2 className="type-section-heading">{info.data.name}</h2>
    <WorkspaceStop stopped={info.data.stopped} />
    {local ? <WorkspaceShareActions board={board} workspace={info.data} places={directory.data.workspaces}
      connections={connections.rows} complete={!connections.hasNextPage} manage={manage} connect={connect}
      more={<More query={connections} />} returnLink={returnLink} />
      : <><WorkspaceCmaAgents board={board} name={info.data.name} stopped={!!info.data.stopped} />{returnLink}</>}
  </>;
}

function Directory({ session }: { session: Session }) {
  const openChat = useOpenWorkspaceChat();
  const setup = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP);
  const engine = !!openChat;
  function startSetup(button: HTMLElement) {
    if (useAuthStore.getState().user?.id !== session.user || getAssistantIdentityRevision() !== session.revision) return;
    const drafts = useAssistantDraftStore.getState();
    if (drafts.ownerUserId !== session.user || !drafts.getDraft(workspaceDraftKey)) {
      drafts.saveDraft(session.user, workspaceDraftKey, translateUi("Help me set up a workspace. Ask me what I want to achieve, then suggest a team and a plan for me to review."));
    }
    openChat?.("setup", button);
  }
  // The workspace stream keeps the open list of requests current. Recheck
  // the counts across memberships when the directory itself is shown.
  const places = useWorkspaceRead({ ...session, view: "mine" }, schema.directory, { staleTime: 0 });
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const first = places.isSuccess && !places.data.partial && !places.data.workspaces.length;
  const active = places.data?.workspaces.filter((p) => p.state !== "archived") ?? [];
  const archived = places.data?.workspaces.filter((p) => p.state === "archived") ?? [];
  return <>
    <header>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className={heading}>{translateUi("Workspaces")}</h1>
        {!places.isPending && !first && <div className="flex flex-wrap gap-2">
          <WorkspaceTemplates session={session} />
          {places.isSuccess && <WorkspaceForm session={session} organizations={places.data.can_create_for} />}
        </div>}
      </div>
      {!first && <p className={`mt-2 ${secondary}`}>{translateUi("Follow work, answer questions and review results with your agents.")}</p>}
    </header>
    <InvitationLanding session={session} />
    <Feedback query={places} />
    {guild && places.data?.needs_partial && <p className={secondary}>{translateUi("Some workspace requests couldn’t be checked. Try again.")}</p>}
    {places.data?.partial && <p className={secondary}>{translateUi("Some workspaces may be missing. Try again later.")}</p>}
    {places.isSuccess && (places.data.workspaces.length || places.data.partial ? <>
      {!!active.length && <WorkspaceList places={active} organizations={places.data.organizations} />}
      {!!archived.length && <details className="border-t border-hairline">
        <summary className="cursor-pointer py-3 type-section-heading">{translateUi("Archived")} ({archived.length})</summary>
        <WorkspaceList session={session} places={archived} organizations={places.data.organizations} />
      </details>}
    </> : <div className="py-16 text-center">
      <Layers3 className="mx-auto mb-3 size-7 text-text-tertiary" />
      <h2 className="type-section-heading">{translateUi("No workspaces yet")}</h2>
      <p className="mx-auto mt-2 max-w-md type-body text-text-secondary">{translateUi("In a workspace, your agents work together on goals and you can see who does what.")}</p>
      <div className="mt-5 flex flex-wrap justify-center gap-2">
        {setup && engine && <Button variant="primary" data-workspace-chat="setup" aria-haspopup="dialog"
          onClick={event => startSetup(event.currentTarget)}><Bot />{translateUi("Set up with NyxBot")}</Button>}
        <WorkspaceTemplates session={session} />
        <WorkspaceForm session={session} organizations={places.data.can_create_for} first={setup && engine} />
      </div>
      {setup && engine && <p className={`mx-auto mt-3 max-w-sm ${secondary}`}>{translateUi("You can edit the first message in a private chat. Chatting with NyxBot may use credits.")}</p>}
    </div>)}
  </>;
}

function WorkspaceList({ places, organizations, session }: { session?: Session; places: Membership[]; organizations: Record<string, string> }) {
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const [limit, setLimit] = useState(30);
  return <div>
    {places.slice(0, limit).map((place) => {
      const Icon = place.owner.type === "organization" ? Building2 : UserRound;
      return <div key={place.id} className="flex flex-wrap items-center gap-2">
      <Link to={route} search={{ workspace: place.id }} className={`${row} min-w-0 flex-1 group hover:bg-overlay`}>
        <span className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-overlay text-primary-text"><Icon className="size-5" /></span>
        <span className="min-w-0 flex-1"><span className="flex flex-wrap items-center gap-2 type-card-title"><bdi>{place.name}</bdi>
          {guild && place.entered && place.state === "active" && !!place.needs_you && <span className="type-secondary-emphasis text-ask">{translateUi("Needs you")} · {place.needs_you}</span>}</span>
          <span className={secondary}>{ownerLabel(place.owner)}
            {place.owner.id && organizations[place.owner.id] && ` · ${organizations[place.owner.id]}`}
            {!place.entered && ` · ${translateUi("Open to members")}`}{place.state !== "active" && ` · ${label(place.state)}`}</span></span>
        <span className="type-secondary">{label(place.role)}</span><ChevronRight className="size-4 shrink-0 text-text-tertiary group-hover:text-foreground" />
      </Link>
      {session && place.state === "archived" && place.role === "owner" && place.entered &&
        <WorkspaceLifecycle board={{ ...session, workspace: place.id }} workspace={place} />}
      </div>;
    })}
    {limit < places.length && <Button className="mt-4" onClick={() => setLimit(limit + 30)}>{translateUi("Load more")}</Button>}
  </div>;
}

function Workspace({ board, item, recurring }: { board: Board; item?: string; recurring?: boolean }) {
  const contracts = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CONTRACTS);
  const { map, tree, activity, board: tasks, workflows } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const directory = useWorkspaceRead({ user: board.user, revision: board.revision, view: "mine" }, schema.directory);
  const info = useWorkspaceRead({ ...board, view: "workspace" }, schema.workspace);
  const viewingWorkflows = contracts && workflows;
  const work = useWorkspacePages({ ...board, view: "work",
    cacheScope: viewingWorkflows ? "workflows" : map === "team" ? "team" : undefined }, schema.workItem);
  const identity = useWorkspaceRead({ ...board, view: "identity" }, schema.memberId.nullable(),
    { enabled: !!info.data && !!work.data });
  const refused = [
    useReadRefused(info) && info,
    useReadRefused(work, { target: map === "team" ? "team" : "" }) && work,
    useReadRefused(identity, { accessOnly: !map }) && identity,
    useReadRefused(directory, { accessOnly: true }) && directory,
  ].filter(query => query !== false);
  // Keep the view's readers mounted so Retry can resume their failed cursors.
  const overview = !viewingWorkflows && (map || (tasks && !item && !activity));
  if (viewingWorkflows && refused.some(q => q.error instanceof ApiError && q.error.status === 403)) return <>
    <Back>{translateUi("Workspaces")}</Back>
    <p role="alert">{translateUi("You don’t have access to this workspace or action.")}</p>
  </>;
  if (refused.length && (!info.data || !work.data || !overview)) return <>
    <Back>{translateUi("Workspaces")}</Back><WorkspaceRefusal reads={refused} problem={problem} />
  </>;
  // These views report a failed next page themselves.
  const nextPage = !viewingWorkflows && (map || activity || tasks) && work.isFetchNextPageError;
  if (!info.data || (!viewingWorkflows && !work.data)) return <>
    <Back>{translateUi("Workspaces")}</Back><Feedback query={info} /><Feedback query={work} />
  </>;
  const role = directory.isSuccess ? directory.data.workspaces.find((place) => place.id === board.workspace)?.role : undefined;
  const canReview = role === "member" || role === "admin" || role === "owner" ||
    (role === undefined && directory.isSuccess && !!directory.data.partial && identity.isSuccess && !!identity.data);
  const { state, stopped } = info.data;
  const canRespond = (approval?: Item["approval_review"]) => canReview && state === "active" &&
    (!stopped || (!!approval && "conversation" in approval));
  return <>
    {!refused.length && <>
      <Feedback query={directory} />
      {info.isError && <Feedback query={info} />}
      {work.isError && !viewingWorkflows && !nextPage && !map && !activity && <Feedback query={work} />}
    </>}
    <CapacityVisible active={!stopped && state === "active"} canReview={canReview}>
    {viewingWorkflows ? <div className="min-w-0 space-y-5">
      <Back>{translateUi("Workspaces")}</Back>
      <div className="min-w-0">
        <div className={secondary}>{ownerLabel(info.data.owner)}{role && ` · ${label(role)}`}{state !== "active" && ` · ${label(state)}`}</div>
        <h1 className={heading}>{info.data.name}</h1>
      </div>
      <BoardSwitch workspace={board.workspace} workflows />
      <WorkspaceStop stopped={stopped} />
      <Suspense fallback={<p role="status">{translateUi("Loading…")}</p>}>
        <Workflows board={board} organization={directory.data?.organizations[info.data.owner.id ?? ""]} work={work}
          member={canRespond() && identity.isSuccess ? identity.data : null}
          initial={work.data?.pages[0]?.as_of} role={role} writable={info.isSuccess && state === "active" && !stopped} />
      </Suspense>
    </div> : map ? <Suspense fallback={<p role="status">{translateUi("Loading…")}</p>}>
      <WorkspaceMap refused={refused} organization={directory.data?.organizations[info.data.owner.id ?? ""]} board={board} mode={map} tree={!!tree} selected={map === "work" ? item : undefined}
        work={work} workspace={info.data} role={role} identity={identity} canRespond={canRespond} label={label} problem={problem}
        header={<><div className="min-w-0"><div className={secondary}>{ownerLabel(info.data.owner)}{role && ` · ${label(role)}`}{info.data.state !== "active" && ` · ${label(info.data.state)}`}</div>
          <h1 className={heading}>{info.data.name}</h1></div><BoardSwitch workspace={board.workspace} map /></>}
        back={<Back>{translateUi("Workspaces")}</Back>} />
    </Suspense> : <BoardView board={board} refused={refused} item={item} recurring={recurring} work={work} initial={work.data?.pages[0]?.as_of}
      workspace={info.data} role={role} identity={identity} canRespond={canRespond} activity={!!activity} tasks={!!tasks && !activity}
      organization={directory.data?.organizations[info.data.owner.id ?? ""]} places={directory.data?.workspaces ?? []} />}
    </CapacityVisible>
  </>;
}

type Names = (actor?: Actor | null) => string;
type WorkspaceInfo = ReturnType<typeof schema.workspace.parse>;
function BoardView({ board, refused, work, item, recurring, initial, workspace, role, identity, canRespond, places, activity, tasks, organization }: {
  board: Board; work: Pages & { rows: Item[] }; item?: string; recurring?: boolean; initial?: string | null;
  refused: RefusedRead[];
  workspace: WorkspaceInfo; role?: string; places: Membership[]; activity: boolean; tasks: boolean; organization?: string;
  identity: ReturnType<typeof useWorkspaceRead<string | null>>; canRespond: WaitViewer["canRespond"];
}) {
  const { name, owner } = workspace;
  const { ask, settings } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const manage = role === "admin" || role === "owner";
  const participant = (manage || role === "member") && workspace.state === "active";
  const writable = participant && !workspace.stopped;
  const setupEnabled = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP) && writable;
  const computers = setupEnabled ? workspace.computer_runtimes : undefined;
  const live = useWorkspaceStream(board, initial, tasks || !!item);
  // Keep the full directory for names and sharing. Assignment and review options
  // use the service's decision for this person and the exact work item.
  const agents = useWorkspacePages({ ...board, view: "agents",
    filters: !activity ? { may_start_for: "new" } : undefined }, schema.agent, { staleTime: 0 });
  const members = useWorkspacePages({ ...board, view: "members" }, schema.member);
  const departments = useWorkspacePages({ ...board, view: "departments" }, schema.department);
  const connections = useWorkspacePages({ ...board, view: "connections" }, schema.connection);
  const boardRefused = [
    ...refused,
    useReadRefused(agents, { target: item, accessOnly: true }) && agents,
    useReadRefused(members, { accessOnly: true }) && members,
    useReadRefused(departments, { accessOnly: true }) && departments,
    useReadRefused(connections, { accessOnly: true }) && connections,
  ].filter(query => query !== false);
  const blocked = tasks && !item && boardRefused.length > 0;
  const connect = useWorkspaceChange(board);
  const [q, search] = useState("");
  const matches = useWorkspacePages({ ...board, view: "work", filters: { q } }, schema.workItem,
    { enabled: !!q && !item && !activity && !tasks });
  const searchRefused = useReadRefused(matches);
  const visible = !q ? work : searchRefused ? undefined : matches;
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const listWaits = guild && !activity && (!!item || !tasks);
  const waits = useWorkspaceWaits(board, listWaits);
  const active = agents.rows.filter(a => !a.removed);
  const removed = agents.rows.filter(a => a.removed);
  const canChange = guild && workspace.agent_changes && participant;
  const noAgents = agents.isSuccess && !agents.hasNextPage && !active.length;
  const [changed, setChanged] = useState("");
  function onWorkChanged(current?: Item | ApiError) {
    if (current instanceof ApiError) return setChanged(problem(current));
    setChanged(current ? translateUi("This work has changed and its current status is {{state}}.", { state: label(workStatus(current)) })
      : translateUi("This work changed, but its current status couldn’t be loaded."));
  }
  const empty = noAgents && !work.rows.length && !work.hasNextPage;
  const [shareFrom, setShareFrom] = useState<HTMLButtonElement | null>(null);
  const [cma, openCma] = useState(false);
  const setup = (emptyPicker: boolean) => participant && <PersonalWorkspaceAgents board={board} onShare={setShareFrom} workspace={workspace}
    onCma={emptyPicker ? undefined : () => openCma(true)}
    manage={manage} connections={connections.rows} complete={connections.isSuccess && !connections.hasNextPage}
    connect={connect} empty={noAgents || emptyPicker} />;
  const computer = computers && identity.isSuccess && identity.data && connections.isSuccess &&
    <AddComputer board={board} admin={manage} runtimes={computers} connections={connections.rows} more={connections.hasNextPage} />;
  const labelsFor = (rows: Agent[]) => workspaceLabels(rows, members.rows, identity.data, organization);
  const labels = labelsFor(agents.rows);
  const member = identity.isSuccess ? identity.data : null;
  const needs = personalNeeds(waits.data?.pages[0]?.needs_you, member, canRespond);
  const names = new Map([...labels.names, ...labels.people]);
  const who: Names = (actor) => {
    if (!actor) return translateUi("Unassigned");
    if (actor.type === "department") {
      const department = departments.rows.find((d) => d.id === actor.id);
      if (department) return translateUi("Department · {{name}}", { name: department.name });
    }
    const found = names.get(actor.id ?? "");
    if (!found && actor.type === "member") return translateUi("A person");
    return found || [label(actor.type), actor.id?.slice(-6)].filter(Boolean).join(" · ");
  };
  const contact = workspace.escalation_contact;
  const picker: Picker = {
    contact: contact ? { id: contact, name: labels.people.get(contact) } : undefined,
    workspace, item, onWorkChanged, waits: waits.rows,
    agents, departments, who, labels, labelsFor, setup: setup(true), connections, runtime: workspace.nyxid_runtime, manage,
    computers: new Set([...(workspace.computer_runtimes ?? []), ...connections.rows.filter(c => c.computer).map(c => c.runtime_id)]),
    member, canRespond,
  };
  const requests = agentAsks(picker.waits);
  const now = useAskTime(item ? [] : picker.waits);
  if (live === "refused") return <><Back>{translateUi("Workspaces")}</Back><p role="alert">{translateUi("You don’t have access to this workspace or action.")}</p></>;
  return <>
    <div className="flex flex-wrap items-center justify-between gap-3">
      {item ? <Back workspace={board.workspace} tasks={tasks}>{name}</Back> : <Back>{translateUi("Workspaces")}</Back>}
      <WorkspaceStreamStatus live={live} />
    </div>
    {!blocked && <>
      <WorkspaceStop stopped={workspace.stopped} />
      {changed && <p role="status" className="type-body">{changed}</p>}
      <WorkspaceSharingIssues board={board} workspace={workspace} role={role} places={places} />
      {identity.isError && <Feedback query={identity} />}
      {participant && shareFrom && <WorkspaceAgentPicker board={board} workspace={workspace} places={places}
        opener={shareFrom} refresh={agents.refetch} close={() => setShareFrom(null)} />}
      {/* The first agent moves the button from the empty page to the agent list. The open dialog stays. */}
      {participant && <WorkspaceCmaAgents board={board} name={workspace.name} stopped={!!workspace.stopped}
        control={{ open: cma, onOpenChange: openCma }} />}
    </>}
    <WorkspaceChatDirectory board={board} showFeedback={!tasks || !!item}>
    {item ? <Detail key={ask ?? item} board={board} id={item} picker={picker} writable={writable} identity={identity} /> : <>
      {!blocked && <header className="flex flex-wrap items-center justify-between gap-3">
        <div className="min-w-0"><div className={secondary}>{(activity && organization) || ownerLabel(owner)}{role && ` · ${label(role)}`}{workspace.state !== "active" && ` · ${label(workspace.state)}`}</div><h1 className={heading}>{name}</h1></div>
        <BoardSwitch workspace={board.workspace} activity={activity} tasks={tasks} />
        {!activity && <div className="flex flex-wrap items-center gap-2">
          {manage && <WorkspaceForm session={board} workspace={workspace} picker={picker} initiallyOpen={settings === 1}>
            {role === "owner" && writable && <WorkspaceLifecycle board={board} workspace={workspace} />}
            <section className="border-t border-hairline pb-4 pt-4 [overflow-wrap:anywhere] md:pb-0">
              <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                <h3 className="type-section-heading">{translateUi("People with access")}</h3>
                {participant && <InvitationManager board={board} owner={role === "owner"} stopped={!!workspace.stopped} />}
              </div>
              <PeopleRoles board={board}>
              <Feedback query={members} />
              {members.rows.some((m) => m.active === undefined) && <p className={secondary}>{translateUi("Some entries couldn’t be loaded.")}</p>}
              {members.rows.filter((m) => m.active).map((person) => <div key={person.id} className={row}>
                <UserRound className="size-4 shrink-0 text-text-tertiary" />{person.display_name}
              </div>)}
              <More query={members} />
              </PeopleRoles>
            </section>
          </WorkspaceForm>}
          {role === "owner" && workspace.state === "archived" && !workspace.stopped &&
            <WorkspaceLifecycle board={board} workspace={workspace} />}
          {picker.member && <LeaveWorkspace board={board} solo={role === "owner" && writable && members.isSuccess &&
            !members.hasNextPage && members.rows.filter(m => m.active !== false).length === 1} />}
          {writable && <Change board={board} kind="create" picker={picker} />}
        </div>}
      </header>}
      {listWaits && !tasks && !ask && needs &&
        <NeedsYou board={board} rows={needs.rows} partial={needs.partial || waits.isError} retry={() => retryWorkspaceRead(waits)} />}
      {ask && <WorkspaceQuestion key={ask} board={board} ask={ask} picker={picker} />}
      {activity ? <Suspense fallback={<p role="status">{translateUi("Loading…")}</p>}>
        <Activity settings={manage && writable && <WorkspaceForm session={board} workspace={workspace} picker={picker} />}
          board={board} workspace={workspace} organization={organization} work={work} agents={agents}
          members={members} departments={departments} me={picker.member} problem={problem} />
      </Suspense> : tasks ? <Suspense fallback={<p role="status">{translateUi("Loading…")}</p>}>
        <WorkspaceBoard stopped={!!workspace.stopped} refused={boardRefused} viewer={{ member, people: labels.people, canRespond }}
          board={board} work={work} agents={agents} departments={departments} who={who} label={label} problem={problem}
          reason={(entry, away) => [waitFor(entry, picker), away && offlineAssignee(entry, picker)].filter(Boolean).join(" · ")}
          repair={(entry, action) => writable && canManageWork(entry) && planner(entry, picker) && entry.revision
            ? action === "assign" ? <Change board={board} kind="assign" item={entry} target={entry.id} current={entry.assignee}
                picker={picker} working={entry.status === "working"} trigger={translateUi("Give it to somebody else")} />
              : <ContinueNow board={board} item={entry.id} revision={entry.revision} picker={picker} />
            : null}
          approves={(entry) => !!picker.member && approver(entry, picker)?.id === picker.member} />
      </Suspense> : <div className="grid items-start gap-8 lg:grid-cols-[minmax(0,1fr)_16rem]">
        <div className="min-w-0 space-y-6">
          <RecurringWork board={board} initialOpen={recurring} agents={agents} departments={departments} who={who} label={label}
            coordinator={workspace.coordinator} member={picker.member} manage={manage} participant={participant} writable={writable} />
          <WorkSearch value={q} search={search} />
          {q && <Feedback query={matches} />}
          {visible && !visible.rows.length && !visible.hasNextPage && (!q || matches.isSuccess) &&
            <p role="status" className={secondary}>{q ? translateUi("No matching work items.") : translateUi("No work items yet.")}</p>}
          {empty && <div className="space-y-2">
            {writable && <p className="type-body">{computer
              ? translateUi("Share an agent or connect your computer so someone can take the first goal.")
              : translateUi("Share an agent so someone can take the first goal.")}</p>}
            {setup(false)}
            {computer}
          </div>}
          {noAgents && !workspace.sharing_issues?.length && !workspace.stopped && role === "viewer" && workspace.state === "active" && <p className={secondary}>
            {translateUi("Ask a workspace administrator about adding agents.")}
          </p>}
          {visible && sections(visible.rows.map(workStatus)).map((status) => {
            const rows = visible.rows.filter((w) => workStatus(w) === status);
            const Icon = status === "completed" ? CheckCircle2 : status === "working" ? CircleDot : status === "waiting" ? Clock3 : status === "queued" ? CircleDashed : Circle;
            return <section key={status}>
              <h2 className="flex items-center gap-2 type-section-heading">
                <Icon className="size-4 text-primary-text" />{label(status)}<span className={secondary}>{rows.length}</span>
              </h2>
              {rows.map((entry) => <ItemLink key={entry.id} item={entry} writable={writable} board={board} picker={picker} />)}
            </section>;
          })}
          {visible && <More query={visible} />}
          {listWaits && (waits.isError || waits.hasNextPage) &&
            <section><h2 className="type-section-heading">{translateUi("Questions and reviews")}</h2>
              <Feedback query={waits} /><More query={waits} />
            </section>}
        </div>
        <aside className="min-w-0 lg:border-l lg:border-hairline lg:pl-6">
          <Departments board={board} editable={writable && manage} departments={departments}
            agents={agents} who={who} owners={labels.lines} />
          <h2 className="mb-2 type-section-heading">{translateUi("Agents")}</h2>
          {!empty && setup(false)}
          {!empty && computer}
          <Feedback query={agents} /><Feedback query={connections} />
          {noAgents && <p className={secondary}>{translateUi("No agents in this workspace.")}</p>}
          {active.map((a) => {
            const connection = connections.rows.find((c) => c.runtime_id === a.runtime_id);
            const led = departments.rows.find(d => d.state === "active" && d.leader?.type === "agent" && d.leader.id === a.id);
            const coordinates = workspace.coordinator === a.id;
            const request = requests.get(a.id)?.oldest;
            const key = request && (work.rows.find(i => i.id === request.item) ?? matches.rows.find(i => i.id === request.item))?.key;
            return <div key={a.id} className={row}>
              <Bot className="size-4 shrink-0 text-text-tertiary" />
              <div className="min-w-0"><div className="flex flex-wrap items-center gap-x-1">
                <p className="type-secondary-emphasis">{a.name}</p>
                <WorkspaceAgentChat id={a.id} name={a.name} />
              </div>
                {labels.lines.has(a.id) && <p className={secondary}><bdi>{labels.lines.get(a.id)}</bdi></p>}
                <AgentSwitch problem={problem} board={board} agent={a} member={picker.member} writable={writable} admin={manage}
                  payingOwner={owner.type === "person" && owner.id === board.user} />
                {computers?.includes(a.runtime_id) && a.state === "active" && a.owner.type === "member" &&
                  picker.member && a.owner.id === picker.member &&
                  <ConnectComputer board={board} agent={a.id} name={a.name} />}
                {setupEnabled && workspace.key_runtimes?.includes(a.runtime_id) && ["active", "paused"].includes(a.state) &&
                  a.owner.type === "member" && picker.member && a.owner.id === picker.member &&
                  <AgentKeys board={board} agent={a.id} name={a.name} />}
                <PublicDetails agent={a} />
                {canChange && a.revision && (manage || (picker.member && a.owner.type === "member" && a.owner.id === picker.member)) &&
                  <AgentChange board={board} agent={a} revision={a.revision} coordinates={coordinates} leads={led?.name} />}
                <p className={secondary}>{offline(a) ?? <>{a.enabled || a.state !== "active" ? label(a.state) : translateUi("Disabled")} · {picker.computers.has(a.runtime_id)
                  ? <ComputerStatus key={a.last_seen_at} seen={a.last_seen_at} /> : connection ? label(connection.delivery_state) : translateUi("Connection unknown")}</>}</p>
                {request?.created_at && <Link className="block type-secondary text-primary-text hover:underline"
                  to={route} search={{ workspace: board.workspace, item: request.item }}>
                  {agentAskLine(request, key, picker.contact, now)}
                </Link>}
                {(coordinates || led) && <CreationRepair board={board} agent={a} department={coordinates ? undefined : led?.id}
                  writable={writable} problem={problem} />}
              </div>
            </div>;
          })}
          {!!removed.length && <details className="border-t border-hairline">
            <summary className="cursor-pointer py-3 type-section-heading">{translateUi("Removed agents")}</summary>
            {removed.map(a => <div key={a.id} className="space-y-1 border-t border-hairline py-3 [overflow-wrap:anywhere]">
              <p className="type-secondary-emphasis"><bdi>{a.name}</bdi></p>
              <AgentSetup setup={a.runs_with} />
              <p className={secondary}>{translateUi("Removed by {{name}} on {{date}}", {
                name: who({ type: "member", id: a.removed?.by ?? undefined }), date: date(a.removed!.at),
              })}</p>
              {canChange && manage && writable && a.revision && <AgentChange board={board} agent={a} revision={a.revision} />}
            </div>)}
          </details>}
          <More query={agents} /><More query={connections} />
        </aside>
      </div>}
    </>}
    </WorkspaceChatDirectory>
  </>;
}

function AgentChange({ board, agent, revision, coordinates, leads }: {
  board: Board; agent: Agent; revision: number; coordinates?: boolean; leads?: string;
}) {
  // Hold the revision the person saw when they opened the question.
  const [seen, setSeen] = useState<number>();
  const submit = useWorkspaceChange(board);
  const restore = !!agent.removed;
  const title = restore ? translateUi("Bring back") : translateUi("Remove from workspace");
  const close = () => { submit.reset(); setSeen(undefined); };
  return <>
    <Button size="sm" variant="ghost" className="-ml-3 mt-1" onClick={() => setSeen(revision)}>{title}</Button>
    <Dialog open={seen !== undefined} onOpenChange={(next) => { if (!next && !submit.isPending) close(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}: <bdi>{agent.name}</bdi></DialogTitle>
          <DialogDescription>
            {restore ? translateUi("Its computer may have to share it again. Previous work stays where it is.")
              : translateUi("Active runs end and open work goes back for reassignment. History and results stay here.")}
            {!restore && agent.cma && <> {translateUi("The agent and its Sandbox stay in CMA.")}</>}
          </DialogDescription>
        </DialogHeader>
        {!restore && coordinates && <p className="type-body">{translateUi("This workspace will need a new coordinator.")}</p>}
        {!restore && leads && <p className="type-body">{translateUi("{{name}} will need a new lead.", { name: leads })}</p>}
        {submit.isError && <p role="alert" className="type-secondary text-destructive">{problem(submit.error)}</p>}
        <DialogFooter>
          <Button variant="ghost" disabled={submit.isPending} onClick={close}>{translateUi("Back")}</Button>
          <Button variant={restore ? "primary" : "destructive"} isLoading={submit.isPending}
            onClick={() => submit.mutate({ kind: restore ? "restore_agent" : "remove_agent", agent: agent.id, revision: seen! }, { onSuccess: close })}>
            {title}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}

function stopReason(reason: string) {
  switch (reason) {
    case "unclaimed": return translateUi("No one picked up this work.");
    case "declined": return translateUi("The assignee declined this work.");
    case "assignee_gone": return translateUi("The assignee is no longer available.");
    case "no_reviewer": return translateUi("No independent reviewer is available.");
    case "blocker_failed": return translateUi("A task this work depends on failed.");
    default: return workspaceLimit(`limit_${reason}`) ?? translateUi("Decision needed");
  }
}

function needSentence(row: Need) {
  if (row.kind === "question") return row.sentence;
  if (!row.template) return translateUi(row.sentence);
  const sentence = cardText([{
    template: row.template, name: row.values?.name ?? "", detail: row.values?.detail ?? "",
  }], translateUi);
  return [sentence, row.detail].filter(Boolean).join(" ");
}

function NeedsYou({ board, rows, partial, retry }: {
  board: Board; rows: Need[]; partial: boolean; retry: () => void;
}) {
  const open = partial || !!rows.length;
  return <details key={String(open)} open={open} className="rounded-xl border border-line bg-panel px-4 [overflow-wrap:anywhere]">
    <summary className="cursor-pointer py-3 type-section-heading">
      {translateUi("Needs you")} <span className={secondary}>{partial && !rows.length ? "…" : rows.length + (partial ? "+" : "")}</span>
    </summary>
    {partial && <p role="status" className={secondary}>{translateUi("Some workspace requests couldn’t be checked. Try again.")}{" "}
      <Button size="sm" onClick={retry}>{translateUi("Retry")}</Button></p>}
    {!open && <p className={`pb-3 ${secondary}`}>{translateUi("Nothing needs you right now")}</p>}
    <ol aria-label={translateUi("Needs you")}>
      {rows.map(row => <li key={row.ask_id ?? row.approval_review?.card} className="flex flex-wrap items-center gap-3 border-t border-line py-3">
        <div className="min-w-0 flex-1 space-y-1 [&>p]:max-w-[80ch]">
          <p className="type-body-strong"><bdi>{needSentence(row)}</bdi></p>
          {row.title && <p className="type-secondary"><bdi>{row.key} · {row.title}</bdi></p>}
          <p className={secondary}>
            {row.department && <><bdi>{row.department}</bdi> · </>}
            {row.passed_by && <><bdi>{translateUi("Passed on by {{name}}", { name: row.passed_by })}</bdi>
              {" ("}{row.passed_role === "lead" ? translateUi("Lead") : translateUi("Coordinator")}{") · "}</>}
            <time dateTime={row.created_at}>{translateUi("Since {{time}}", { time: date(row.created_at) })}</time>
          </p>
        </div>
        <WorkReview board={board} item={row.item} approval={row.approval_review} ask={row.ask_id} />
      </li>)}
    </ol>
  </details>;
}

/** Only the agent's owner can give an approval in NyxID. Null means that one is needed and the owner is not known here. */
function approver(item: Item, picker: Picker) {
  const wait = item.waiting_for;
  if (wait?.type !== "authorization" || wait.reason !== "Waiting for you") return undefined;
  // Work for a department names no agent. The server tells only the owner of the agent that waits.
  if (item.approval_agent && picker.member) return { type: "member", id: picker.member };
  const worker = item.approval_agent ?? item.service_wait?.agent ?? item.assignee?.id;
  const agent = picker.agents.rows.find((a) => a.id === worker);
  return agent && agent.runtime_id === picker.runtime && agent.owner.type === "member" && agent.owner.id ? agent.owner : null;
}

function waitFor(item: Item, picker: Picker) {
  const wait = item.waiting_for;
  if (item.approval_owner) return translateUi("Waiting for {{name}}", { name: item.approval_owner });
  const approval = picker.canRespond(item.approval_review) && !item.closed_at ? translateUi("Waiting for you") : translateUi("Waiting for a person");
  if (item.approval_review) return approval;
  if (item.local_wait?.reason === "review" || item.local_wait?.reason === "approval") return null;
  const owner = approver(item, picker);
  if (owner !== undefined) {
    if (!owner) return translateUi("Decision needed");
    return owner.id === picker.member
      ? approval
      : translateUi("Waiting for {{value1}}", { value1: picker.who(owner) });
  }
  const parts = workStatus(item) === "waiting" && item.waits_for_parts && !wait && label("children");
  const scheduled = item.status === "queued" && item.not_before && Date.parse(item.not_before) > Date.now() ? item.not_before : null;
  return [parts, wait && label(wait.type), wait?.reason && stopReason(wait.reason), wait?.until && date(wait.until),
    scheduled && translateUi("Work can start no earlier than {{time}}", { time: date(scheduled) }),
    ...item.holds.filter(h => h !== "not_before" || !scheduled).map(label)].filter(Boolean).join(" · ");
}

function Unassigned() {
  return <p className={secondary}>{translateUi("No one will start this work until an agent can take it.")}</p>;
}

function offline(a?: Agent) {
  if (a?.state === "active" && a.enabled && a.may_start?.obstacles.includes("offline")
    && !a.may_start.obstacles.includes("disconnected")) return offlineLabel(a.last_seen_at);
}

function offlineAssignee(item: Item, picker: Picker) {
  if (item.status === "queued" && item.assignee?.type === "agent") {
    return offline(picker.agents.rows.find(a => a.id === item.assignee?.id));
  }
}

function OfflineWork({ label, item, picker }: { label: string; item: Item; picker: Picker }) {
  if (picker.workspace.stopped || !canAssign(item)) return <p className={secondary}>{label}</p>;
  const deadline = item.unclaimed_until && date(item.unclaimed_until);
  return <div className={secondary}>
    <p>{label}</p>
    <p>{deadline ? translateUi("If this is still unclaimed at {{time}}, the department lead or coordinator chooses who takes it. If neither can, the person who started the work decides.", { time: deadline })
      : translateUi("By default, the department lead or coordinator may give this to someone else after about an hour. If neither can, the person who started the work decides.")}</p>
  </div>;
}

function planner(item: Item, picker: Picker) {
  const { member, manage } = picker;
  const lead = item.leader ?? picker.departments.rows.find(d => d.state === "active" && d.id === item.department_id)?.leader;
  return manage || (!!member && (member === item.originator || (lead?.type === "member" && lead.id === member)));
}

function ItemLink({ board, item, picker, writable }: { board: Board; item: Item; picker: Picker; writable: boolean }) {
  const away = offlineAssignee(item, picker);
  return <div className="flex min-w-0 flex-wrap items-center gap-x-2 border-b border-hairline">
    <Link to={route} search={{ workspace: board.workspace, item: item.id }} className="flex min-w-0 flex-1 items-center gap-3 py-3.5 hover:bg-overlay">
      <div className="min-w-0 flex-1 [&>*]:max-w-[80ch]">
        <div className="flex flex-wrap items-baseline gap-x-2"><span className={secondary}>{item.key}</span><span className="type-secondary-emphasis">{item.title}</span></div>
        <p className={secondary}>{[picker.who(item.assignee), waitFor(item, picker)].filter(Boolean).join(" · ")}</p>
        <WorkFailure item={item} />
        <WorkTime item={item} />
        {away && <OfflineWork label={away} item={item} picker={picker} />}
        {canAssign(item) && !item.assignee && ["backlog", "queued"].includes(item.status) && <Unassigned />}
        {!item.approval_review && <Capacity wait={item.local_wait} />}
      </div><ChevronRight className="size-4 shrink-0 text-text-tertiary" />
    </Link>
    {picker.canRespond(item.approval_review) && !finished.includes(workStatus(item)) && <WorkReview key={item.approval_review?.card} board={board} item={item.id}
      approval={item.approval_review} ask={myAsk(picker.waits.filter(q => q.item === item.id), picker.member, item.unknown_review)} />}
    {away && writable && canAssign(item) && planner(item, picker) &&
      <Change board={board} kind="assign" item={item} target={item.id} picker={picker} current={item.assignee} />}
  </div>;
}

function canAssign(item: Item) {
  return canManageWork(item) && !(item.step && item.assignee);
}

function canManageWork(item: Item) {
  return item.status !== "in_review" && !item.contract && (!item.step || ["work", "review"].includes(item.step.kind));
}

function Section({ title, query, empty, children, recent }: {
  title: string; query: Pages; empty: string; children: ReactNode[]; recent?: ReactNode[];
}) {
  return <section className="min-w-0 space-y-3 border-t border-hairline pt-5">
    <h2 className="type-section-heading">{title}</h2>
    {recent}
    <Feedback query={query} />
    {!query.isPending && !query.isError && (children.length ? children : !recent?.length && !query.hasNextPage && <p className={secondary}>{empty}</p>)}
    <More query={query} />
  </section>;
}

function ContinueNow({ board, item, revision, picker }: { board: Board; item: string; revision: number; picker: Picker }) {
  const submit = useWorkspaceChange(board, { onWorkChanged: picker.onWorkChanged });
  return <>
    <Button disabled={submit.isPending} onClick={() => submit.mutate({ kind: "continue_now", item, revision })}>
      {translateUi("Continue now")}
    </Button>
    {submit.isError && !(submit.error instanceof ApiError && [403, 409, 412].includes(submit.error.status)) &&
      <p role="alert" className={secondary}>{problem(submit.error)}</p>}
  </>;
}

function ResumeWork({ board, item, run, picker }: { board: Board; item: Item; run: string; picker: Picker }) {
  const [open, setOpen] = useState(false);
  const [revision, capture] = useState<number>();
  const submit = useWorkspaceChange(board, { onWorkChanged: picker.onWorkChanged });
  const title = translateUi("Resume work");
  return <>
    <Button className="mt-3" onClick={() => { capture(item.revision); setOpen(true); }}>{title}</Button>
    <Dialog open={open} onOpenChange={(next) => { if (!submit.isPending) setOpen(next); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{translateUi("Check what the agent already did. Starting again may repeat those actions.")}</DialogDescription>
        </DialogHeader>
        {submit.isError && <p role="alert" className="type-secondary text-destructive">{problem(submit.error)}</p>}
        <DialogFooter>
          <Button variant="ghost" disabled={submit.isPending} onClick={() => setOpen(false)}>{translateUi("Back")}</Button>
          <Button variant="primary" isLoading={submit.isPending} onClick={() => submit.mutate({ kind: "resume", item: item.id, run, revision }, {
            onError: error => { if (error instanceof ApiError && error.status === 412) { submit.reset(); setOpen(false); } },
            onSuccess: () => setOpen(false),
          })}>{title}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}

type Picker = {
  item?: string;
  onWorkChanged: (item?: Item | ApiError) => void;
  contact?: EscalationContact;
  waits: Wait[];
  workspace: WorkspaceInfo;
  computers: Set<string>;
  labels: ReturnType<typeof workspaceLabels>;
  labelsFor: (rows: Agent[]) => ReturnType<typeof workspaceLabels>;
  setup: ReactNode;
  connections: Pages;
  agents: Pages & { rows: Agent[] };
  departments: Pages & { rows: Department[] };
  who: Names;
  member: string | null;
  canRespond: WaitViewer["canRespond"];
  manage: boolean;
  runtime?: string | null;
};

/** `pull_request` and `pullRequest` read as "Pull request". */
function factName(name: string): string {
  const words = name.replace(/([\p{Ll}\d])(\p{Lu})/gu, "$1 $2").replace(/[_-]+/g, " ").trim();
  if (!words) return name;
  return words[0]!.toUpperCase() + words.slice(1).replace(/\p{Lu}(?=\p{Ll})/gu, letter => letter.toLowerCase());
}

function factValue(value: unknown): string {
  if (typeof value === "boolean") return value ? translateUi("Yes") : translateUi("No");
  return typeof value === "string" ? value : JSON.stringify(value);
}

/** The facts that whoever does the work has to report, and the reported ones once there is a result. */
function ReportedFacts({ item }: { item: Item }) {
  const fields = item.expected_values ?? [];
  const values = item.result?.values ?? {};
  const known = new Set(fields.map(field => field.name));
  const facts = [...fields, ...Object.keys(values).filter(name => !known.has(name)).map(name => ({ name, required: true, description: undefined, choices: undefined }))];
  const reported = !!item.result;
  if (!facts.length || (!reported && finished.includes(workStatus(item)))) return null;
  return <section className="space-y-2">
    <h2 className="type-section-heading">{reported ? translateUi("Reported facts") : translateUi("Facts to report")}</h2>
    {!reported && <p className={secondary}>{translateUi("When this work is done, its agent answers each of these.")}</p>}
    <dl className="divide-y divide-hairline rounded-lg border border-hairline">
      {facts.map(field => {
        const value = values[field.name];
        const Icon = value != null ? CheckCircle2 : reported ? CircleDashed : Circle;
        return <div key={field.name} className={`grid gap-x-6 gap-y-1 px-4 py-3 [overflow-wrap:anywhere] ${reported ? "sm:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]" : ""}`}>
          <dt className="flex min-w-0 gap-2.5">
            <Icon aria-hidden className={`mt-0.5 size-4 shrink-0 ${value != null ? "text-primary-text" : "text-text-tertiary"}`} />
            <span className="min-w-0">
              <span className="type-secondary-emphasis"><bdi title={field.name}>{factName(field.name)}</bdi></span>
              {!reported && !field.required && <span className={secondary}> · {translateUi("Optional")}</span>}
              {field.description && <span className={`block whitespace-pre-wrap ${secondary}`}><bdi>{field.description}</bdi></span>}
              {!reported && !!field.choices?.length && <span className={`block ${secondary}`}><bdi>{field.choices.join(" / ")}</bdi></span>}
            </span>
          </dt>
          {reported && <dd className={`min-w-0 whitespace-pre-wrap pl-6.5 sm:pl-0 ${value != null ? "type-body" : secondary}`}>
            {value != null ? <bdi>{factValue(value)}</bdi> : translateUi("Not reported")}</dd>}
        </div>;
      })}
    </dl>
  </section>;
}

function WorkspaceQuestion({ board, ask, picker }: { board: Board; ask: string; picker: Picker }) {
  const selected = useWorkspacePages({ ...board, view: "questions", filters: { ask } }, schema.question);
  const question = selected.rows.find(q => q.id === ask && q.body.kind === "question");
  if (!question) return <Feedback question query={selected} />;
  return <Ask linked board={board} question={question} picker={picker}
    answerable={picker.canRespond() && !!picker.member && question.state === "open" && question.to.type === "member" && question.to.id === picker.member} />;
}

function showComment(node: HTMLDivElement | null) {
  node?.scrollIntoView?.({ block: "center" });
}

function Discussion({ board, item, start, picker, open, writable, canRestart }: {
  board: Board; item: Item; start?: string; picker: Picker; open: boolean; writable: boolean; canRestart: boolean;
}) {
  const { who, member } = picker;
  const canContinue = writable && (item.status === "completed" || item.status === "canceled");
  const [q, search] = useState("");
  const destination = { workspace: board.workspace, item: item.id };
  const comments = useWorkspacePages({ ...board, view: "comments", item: item.id,
    filters: { q: q || undefined, from_comment_id: start } }, schema.comment);
  const count = item.comment_count;
  return <section className="min-w-0 space-y-3 border-t border-hairline pt-5">
    <h2 className="type-section-heading">{translateUi("Comments")}{count != null && ` · ${count}`}</h2>
    {start ? <Link className="type-action-link text-primary-text" to={route} search={destination}>
      {translateUi("Show all comments")}
    </Link> : (count != null || q) && <WorkSearch comments value={q} search={search} />}
    <Feedback query={comments} />
    {comments.isSuccess && !comments.rows.length && !comments.hasNextPage && <p className={secondary}>
      {q ? translateUi("No results.") : translateUi("No comments yet.")}
    </p>}
    {comments.rows.map(c => {
      const assignee = c.mentioned_agents?.[0];
      const names = c.mentioned_agents?.map(id => who({ type: "agent", id })).join(", ");
      return <div key={c.id} ref={start === c.id ? showComment : undefined}>
        <p className={secondary}>{who(c.author)} · {date(c.created_at)}
          {names && <> · {open ? <>{translateUi("For agents")} · <bdi>{names}</bdi></>
            : <bdi>{translateUi("Mentions {{name}}", { name: names })}</bdi>}</>}</p>
        <WorkspaceText text={c.text} />
        {assignee && canContinue && <CopyWork board={board} item={item} member={member} fromComment={{ assignee, text: c.text }} />}
        {assignee && canRestart && <p className={secondary}>
          {translateUi("Choose Start again above to have the agent read this comment and try the same work again.")}
        </p>}
        {count != null && start !== c.id && <Link className="type-action-link text-primary-text"
          to={route} search={{ ...destination, comment: c.id }}>{translateUi("Open at this comment")}</Link>}
      </div>;
    })}
    <More query={comments} />
  </section>;
}

function Detail({ board, id, picker, writable, identity }: { board: Board; id: string; picker: Picker; writable: boolean; identity: Load }) {
  const { who, member } = picker;
  const request = { ...board, item: id };
  const detail = useWorkspaceRead({ ...request, view: "item" }, schema.workItem);
  const workflows = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CONTRACTS);
  const { ask, comment, board: fromBoard } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const [activeAsk, setActiveAsk] = useState(ask);
  const questions = useWorkspacePages({ ...request, view: "questions" }, schema.question);
  // The linked question can be outside the first page. Read it directly
  // and keep the same recipient and live-state checks as the list.
  const selected = useWorkspacePages({ ...request, view: "questions", filters: { ask } }, schema.question, { enabled: !!ask });
  const decision = useDecisionRelease(board, detail.isSuccess ? detail.data : undefined, workflows);
  const linked = selected.rows.find(q => q.id === ask);
  const rows = linked ? [linked, ...questions.rows.filter(q => q.id !== ask)] : questions.rows;
  const now = useAskTime(rows.filter(q => q.state === "open" && q.to.type === "agent"), detail.data?.not_before);
  const parts = useWorkspacePages({ ...request, view: "parts" }, schema.workItem);
  const runs = useWorkspacePages({ ...request, view: "runs" }, schema.run);
  const messages = useWorkspacePages({ ...request, view: "messages" }, schema.message);
  const [sent, setSent] = useState<schema.WorkspaceMessage[]>([]);
  const itemRefused = useReadRefused(detail);
  if (!detail.data || itemRefused) return <Feedback query={detail} />;
  const item = detail.data;
  const repeatedGoal = questions.isSuccess && rows.some(q =>
    (q.body.text ?? q.body.detail ?? q.body.declined_reason) === item.goal);
  const worker = item.guidance && who({ type: "agent", id: item.guidance.agent });
  function messageRow(m: schema.WorkspaceMessage) {
    const recipient = m.recipient ?? (m.to ? { type: "agent", id: m.to } : undefined);
    const holder = m.taken_by && runs.rows.find(r => r.id === m.taken_by)?.holder;
    const target = recipient ? who(recipient) : holder ? who(holder)
      : m.state === "pending" && worker ? worker : translateUi("Worker on this item");
    const pickup = m.state === "taken" ? translateUi("Message received")
      : m.state === "pending" ? translateUi("Not received yet") : undefined;
    return <div key={m.id}>
      <p className={secondary}><bdi>{who(m.from)}</bdi> → <bdi>{target}</bdi> · {date(m.created_at)}
        {pickup && <> · {pickup}</>}</p>
      <WorkspaceText text={m.text} />
    </div>;
  }
  // A new message may be beyond the first page. Keep it visible here and
  // prefer the receiver's later pickup state as soon as that row is loaded.
  const recent = new Set(sent.map(m => m.id));
  const listed = new Map(messages.rows.map(m => [m.id, m]));
  const reviews = rows.filter(q => q.body.kind === "review" && q.body.round != null);
  const current = reviews.find(q => q.state === "open");
  const last = reviews.filter(q => q.state === "answered" && q.answer?.verdict)
    .sort((a, b) => b.body.round! - a.body.round!)[0];
  const reviewer = current?.to ?? item.reviewer ?? last?.to;
  const currentReviewer = current?.to ?? item.reviewer ?? (item.leader_review ? item.leader : undefined);
  // After an open review moved on, the item still names the first reviewer. Choosing them again changes nothing.
  const asked = new Set([currentReviewer?.id, item.reviewer?.id]);
  const canPlan = writable && planner(item, picker);
  const workers = new Set([item.assignee, item.guidance && { id: item.guidance.agent }, ...runs.rows.map(run => run.holder)].map(actor => actor?.id));
  const away = offlineAssignee(item, picker);
  const canStart = !item.contract && !item.step && (item.status === "backlog" || (item.status === "failed" && (!item.parent_id || item.parent_open)));
  const open = !finished.includes(workStatus(item));
  const holder = runs.rows.find(run => run.state === "active")?.holder ?? item.assignee;
  const workerId = item.guidance?.agent ?? (holder?.type === "agent" ? holder.id : undefined);
  const runningHere = item.status === "working" && picker.agents.rows.some(a =>
    a.id === workerId && a.runtime_id === picker.runtime && !a.cma);
  const mine = myAsk(rows.filter(q => q.state === "open").map(q => ({ id: q.id, kind: q.body.kind, to: q.to })), member, item.unknown_review);
  const pending = mine ?? myAsk(picker.waits.filter(q => q.item === id && !rows.some(row => row.id === q.id)), member, item.unknown_review);
  const waiting = waitFor(item, picker);
  const round = current?.body.round ?? (open && item.waiting_for?.type !== "decision" && item.revisions_requested != null
    ? item.revisions_requested + 1 : last?.body.round);
  const shownWorker = item.service_wait ? { type: "agent" as const, id: item.service_wait.agent } : item.assignee;
  return <>
    {detail.isError && <Feedback query={detail} />}
    <header>
      <p className={secondary}>{item.key} · {label(item.local_working ? "working" : workStatus(item))} · {who(shownWorker)}{" "}
        {shownWorker?.type === "agent" && <WorkspaceAgentChat id={shownWorker.id} name={who(shownWorker)} />}
      </p>
      {item.assignee?.type === "department" && <DirectoryStatus query={picker.departments} kind="departments" />}
      <h1 className={`mt-1 ${heading}`}>{item.title}</h1>
      <Link className="-ml-2.5 mt-2 inline-flex items-center gap-1.5 type-action-link text-primary-text"
        to={route} search={{ workspace: board.workspace, item: item.id, map: "work" }}>
        <Network className="size-4" />{translateUi("Show on map")}
      </Link>
      {item.started_from && <Link className="mt-2 block type-action-link text-primary-text"
        to={route} search={{ workspace: board.workspace, item: item.started_from.id }}>
        {translateUi("Started from {{key}}", { key: item.started_from.key })}
      </Link>}
      <WorkTime item={item} runs={runs.rows} complete={runs.isSuccess && !runs.hasNextPage && !runs.interrupted} />
      {waiting && <p className="mt-2 type-secondary text-primary-text">{waiting}</p>}
      {picker.canRespond(item.approval_review) && open && (item.approval_review || pending) && <div className="mt-2">
        <WorkReview key={item.approval_review?.card} board={board} item={id} approval={item.approval_review}
          ask={pending} fromBoard={!!fromBoard} focus={mine ? () => {
            if (rows.find(q => q.id === mine)?.body.kind === "review") document.getElementById(mine)?.focus();
            else setActiveAsk(mine);
          } : undefined} />
      </div>}
      {item.holds.includes("limit") && <LimitHold board={board} item={item} who={who} unit={picker.workspace.spend_unit}
        settings={picker.manage && writable && <WorkspaceForm session={board} workspace={picker.workspace} picker={picker} />} />}
      {item.unknown_review && <p className={secondary}>{translateUi("Another kind of review")}</p>}
      {!item.unknown_review && (reviewer || item.leader_review) && <div className="flex flex-wrap items-center gap-x-2">
        <p className={secondary}>{[
          translateUi("Reviewer: {{name}}", { name: reviewer ? who(reviewer) : translateUi("Department lead") }),
          round && translateUi("Round {{number}}", { number: round }),
          last?.answer?.verdict && translateUi("Last review (round {{number}}): {{verdict}}",
            { number: last.body.round, verdict: label(last.answer.verdict) }),
        ].filter(Boolean).join(" · ")}{" "}
          {reviewer?.type === "agent" && <WorkspaceAgentChat id={reviewer.id} name={who(reviewer)} />}
        </p>
        {canPlan && !item.contract && !item.step && open && item.revision != null && (item.reviewer || item.leader_review) &&
          <WorkspaceReviewer board={board} item={id} revision={item.revision} inReview={item.status === "in_review"}
            canReview={!!member && !asked.has(member) && !workers.has(member)} problem={problem}
            choices={agents => reviewerChoices(itemPicker(picker, agents), new Set([...workers, ...asked]), item.status === "in_review")} />}
      </div>}
      {current?.to.type === "agent" && current.created_at && <p className={secondary}>
        {agentAskLine({ ...current, kind: current.body.kind }, item.key, picker.contact, now)}
      </p>}
      {canAssign(item) && !item.assignee && ["backlog", "queued"].includes(item.status) && <Unassigned />}
      <ServiceWait job={item.service_wait} />
      {!item.approval_review && <Capacity wait={item.local_wait} />}
      {away && <OfflineWork label={away} item={item} picker={picker} />}
      {writable && !open && item.revision && <div className="mt-3"><CopyWork board={board} item={item} member={member} /></div>}
      <div className="mt-3 flex flex-wrap gap-2 empty:hidden">
        <WorkspaceEdit board={board} item={item} problem={problem}
          notice={!picker.manage && identity.isError ? <Feedback query={identity} /> : detail.isError && <Feedback query={detail} />}
          allowed={canPlan && open && item.status !== "archived" && !!item.revision && !!item.edit_work} />
        {canPlan && canManageWork(item) && item.revision && canContinue(item, now) &&
          <ContinueNow board={board} item={item.id} revision={item.revision} picker={picker} />}
        {canPlan && canStart && <Change board={board} kind="start" item={item} target={id} restart={item.status === "failed"} picker={picker} current={item.assignee} />}
        {canPlan && canAssign(item) && ["queued", "backlog", "working"].includes(item.status) &&
          <Change board={board} kind="assign" item={item} target={id} picker={picker} current={item.assignee} working={item.status === "working"} />}
      </div>
      {writable && canManageWork(item) && item.status === "waiting" && item.waiting_for?.type === "authorization" && item.resume_run &&
        <ResumeWork key={item.resume_run} board={board} picker={picker} item={item} run={item.resume_run} />}
    </header>
    <div className="grid gap-8 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
      <div className="min-w-0 space-y-6">
        {(!repeatedGoal || item.acceptance_criteria.length > 0) && <section className="space-y-2">
          <h2 className="type-section-heading">{translateUi("Goal")}</h2>
          {!repeatedGoal && <WorkspaceText text={item.goal} />}
          {item.acceptance_criteria.length > 0 && <ul className="list-disc space-y-1 pl-5 text-14">
            {item.acceptance_criteria.map((line, i) => <li key={i}><WorkspaceText text={line} className="text-14" /></li>)}
          </ul>}
        </section>}
        {(item.result || item.failure) && <section className="space-y-2 rounded-lg bg-overlay p-4">
          <h2 className="type-section-heading">{item.failure?.code === "cannot_complete"
            ? translateUi("The agent couldn’t complete this work") : translateUi("Result")}</h2>
          <WorkspaceText text={item.failure ? failureMessage(item.failure) : item.result!.summary} />
        </section>}
        {workflows && item.contract?.state === "stopped" && item.result && <StoppedItem item={item} board={board} />}
        <ReportedFacts item={item} />
        {ask && <Feedback question query={selected} />}
        <Section title={translateUi("Questions and reviews")} query={questions} empty={translateUi("No questions yet.")}>
          {rows.map((q) => <Ask key={q.id} {...(q.body.closed && decision(q.id, q.body.choices))} itemKey={item.key} now={now} linked={q.id === ask} board={board} question={q} picker={picker} unknownReview={item.unknown_review}
            dialog={{ open: activeAsk === q.id, onOpen: value => setActiveAsk(value ? q.id : undefined) }}
            answerable={picker.canRespond() && open && !!member && q.state === "open" && q.to.type === "member" && q.to.id === member} />)}
        </Section>
        <Discussion key={comment} board={board} item={item} start={comment} picker={picker} open={open}
          writable={writable} canRestart={!!(canPlan && canStart && item.status === "failed")} />
        {writable && <WorkspaceReply board={board} item={item} agent={worker} problem={problem} closed={!open} hasAgent={!!workerId} runningHere={runningHere}
          recipients={picker.agents.rows.filter(a => a.state === "active" || a.state === "paused")
            .map(a => ({ id: a.id, name: who({ type: "agent", id: a.id }) }))} more={<More query={picker.agents} />}
          onGuidance={row => setSent(current => [row, ...current.filter(m => m.id !== row.id)])} />}
        <Section title={translateUi("Messages")} query={messages} empty={translateUi("No messages yet.")}
          recent={sent.map(m => messageRow(listed.get(m.id) ?? m))}>
          {messages.rows.filter(m => !recent.has(m.id)).map(messageRow)}
        </Section>
      </div>
      <div className="min-w-0 space-y-6">
        <Section title={translateUi("Plan parts")} query={parts} empty={translateUi("No plan parts yet.")}>
          {parts.rows.map((part) => <ItemLink key={part.id} item={part} writable={writable} board={board} picker={picker} />)}
        </Section>
        {item.cost && <section className="space-y-3 border-t border-hairline pt-5">
          <h2 className="type-section-heading">{translateUi("Costs")}</h2>
          <WorkCost cost={item.cost} unit={picker.workspace.spend_unit} />
        </section>}
        <Section title={translateUi("Runs")} query={runs} empty={translateUi("No runs yet.")}>
          {runs.rows.map((run) => <div key={run.id} className="space-y-1">
            <p className="type-secondary-emphasis">{who(run.holder)} · {label(run.state)}</p>
            {run.started_at && <p className={secondary}>{date(run.started_at)}</p>}
            <ModelLabel model={run.model} />
            {run.progress && <p className={prose}>{run.progress.percent != null && `${run.progress.percent}% · `}{run.progress.message}</p>}
            {run.note && <WorkspaceText text={run.note} />}
            {run.result && <WorkspaceText text={run.result.summary} />}
            {run.failure?.code === "cannot_complete" && <p className="type-secondary-emphasis">{translateUi("The agent couldn’t complete this work")}</p>}
            {run.failure && <WorkspaceText text={failureMessage(run.failure)} />}
          </div>)}
        </Section>
        {writable && open && <Change board={board} kind="cancel" item={item} picker={picker} target={id} />}
      </div>
    </div>
  </>;
}

type AskDialog = { open: boolean; onOpen: (value: boolean) => void };

function QuestionText({ text, failed, template }: { text: string; failed?: string[]; template?: boolean }) {
  return <>
    {failed?.map((name, index) => <p key={index} className="mb-2 flex items-center gap-2 type-body-strong text-stop [overflow-wrap:anywhere]">
      <CircleAlert className="size-4 shrink-0" aria-hidden />
      {translateUi("Check failed: {{name}}", { name: choiceLabel(name, template) })}
    </p>)}
    <WorkspaceText text={text} className="type-body [&_p]:whitespace-pre-line [&_li]:whitespace-pre-line" />
  </>;
}

function Ask({ board, question: q, picker, answerable, unknownReview, linked, dialog, itemKey, now, release, template, replan, failed }: {
  release?: string; template?: boolean; replan?: string; failed?: string[]; itemKey?: string; now?: number; dialog?: AskDialog; linked?: boolean; unknownReview?: boolean; board: Board; question: Question; picker: Picker; answerable: boolean }) {
  const { who } = picker;
  const reason = passReason(q.pass_reason);
  const question = template && q.body.text ? words(q.body.text) : q.body.text;
  const previous = q.state === "canceled" && q.to.type === "agent" ? q.to : q.escalated_from;
  const options = q.body.options?.filter((v): v is Decision => !(unknownReview && v === "accept") && ["accept","cancel","continue","reassign"].includes(v));
  useEffect(() => {
    if (linked && (!answerable || q.body.kind === "review")) document.getElementById(q.id)?.focus();
  }, [linked, answerable, q.body.kind, q.id]);
  return <article id={q.id} tabIndex={-1} className="space-y-2 [&>p]:max-w-[80ch] rounded-lg border border-hairline p-4 focus-visible:outline-violet-deep">
    <p className={secondary}>{who(q.from)}{" "}
      {q.from.type === "agent" && <WorkspaceAgentChat id={q.from.id} name={who(q.from)} />}
      {" → "}{who(q.to)}{" "}
      {q.to.type === "agent" && <WorkspaceAgentChat id={q.to.id} name={who(q.to)} />}
      {" · "}{label(q.state)}
      {q.body.kind === "review" && q.body.round && <> · {translateUi("Round {{number}}", { number: q.body.round })}</>}</p>
    {now != null && q.state === "open" && q.to.type === "agent" && q.created_at && <p className={secondary}>
      {agentAskLine({ ...q, kind: q.body.kind }, itemKey, picker.contact, now)}
    </p>}
    <Capacity wait={q.local_wait} />
    {reason && <p className="type-secondary-emphasis">{[
      q.state === "open" && (answerable
        ? translateUi("Waiting for you")
        : translateUi("Waiting for {{value1}}", { value1: who(q.to) })),
      previous && (q.state === "canceled"
        ? who(previous)
        : translateUi("Passed on by {{name}}", { name: who(previous) })),
      reason,
    ].filter(Boolean).join(" · ")}</p>}
    {q.pass_note && <p className={prose}>{translateUi("Agent note")} · <bdi>{q.pass_note}</bdi></p>}
    {q.body.kind === "decision" && q.body.reason && <p className="type-secondary-emphasis">{stopReason(q.body.reason)}</p>}
    {q.body.kind === "routing" && q.body.unclaimed && <p className="type-secondary-emphasis">{stopReason("unclaimed")}</p>}
    {q.body.kind === "question" && question ? <QuestionText text={question} failed={failed} template={template} />
      : <WorkspaceText text={question ?? q.body.detail ?? q.body.declined_reason ?? label(q.body.kind)} />}
    {q.answer && <>
      <p className={prose}>{[q.answer.verdict && label(q.answer.verdict), q.answer.choice && label(q.answer.choice),
        q.answer.assignee && who(q.answer.assignee)].filter(Boolean).join(" · ")}</p>
      {[q.answer.text, q.answer.feedback, q.answer.note].map((text, i) => text && <WorkspaceText key={i} text={text} />)}
    </>}
    {answerable && q.body.kind === "routing" && <Change board={board} kind="route" target={q.id} picker={picker}
      initialOpen={linked} dialog={dialog} question={[q.body.unclaimed && stopReason("unclaimed"), q.body.declined_reason].filter(Boolean).join("\n")} />}
    {answerable && q.body.kind === "decision" && !!options?.length && <Change board={board} kind="decide" target={q.id} picker={picker} options={options}
      initialOpen={linked} dialog={dialog} question={[q.body.reason && stopReason(q.body.reason), q.body.detail].filter(Boolean).join("\n")} />}
    {release && <p className="type-body-strong">{translateUi("Continues with {{choice}}", { choice: choiceLabel(release, template) })}</p>}
    {answerable && q.body.kind === "question" && <Change board={board} kind="answer" target={q.id} choices={q.body.choices} closed={q.body.closed} replan={replan} failed={failed} template={template} release={release} initialOpen={linked} dialog={dialog} question={question} />}
    {answerable && !unknownReview && q.body.kind === "review" && <div className="flex flex-wrap gap-2">
      <Change board={board} kind="accept" target={q.id} />
      <Change board={board} kind="revise" target={q.id} />
    </div>}
  </article>;
}

type Command = "start" | "assign" | "route" | "decide" | "create" | "cancel" | "answer" | "accept" | "revise";

// The dialog can load more agents than the workspace roster has loaded.
function itemPicker(directory: Picker, agents: Picker["agents"]): Picker {
  return { ...directory, agents, labels: directory.labelsFor(agents.rows) };
}

function agentChoices(picker: Picker, current?: Actor | null) {
  return picker.agents.rows.filter((a) => schema.mayReceiveWork(a) && current?.id !== a.id)
    .sort((a, b) => Number(!!a.may_start?.obstacles.length) - Number(!!b.may_start?.obstacles.length));
}

function duplicateNames(agents: Agent[]) {
  const seen = new Set<string>();
  const duplicates = new Set<string>();
  for (const a of agents) {
    if (seen.has(a.name)) duplicates.add(a.name);
    seen.add(a.name);
  }
  return duplicates;
}

/** Who may review. What only keeps an agent from doing the work does not count: that it reviews the work above, or returns no values. */
function reviewerChoices(picker: Picker, excluded: Set<string | null | undefined>, inReview: boolean) {
  const waits = ["paused", "disconnected", "offline"];
  const agents = picker.agents.rows.flatMap(a => {
    const obstacles = a.may_start?.obstacles.filter(code => code !== "reviewer" && code !== "values") ?? [];
    const accepts = a.may_start?.allowed || (a.may_start && obstacles.every(code => waits.includes(code)));
    // An open request moves on at once when its agent is paused.
    const free = a.state === "active" ? !inReview || !obstacles.includes("paused") : a.state === "paused" && !inReview;
    return !a.supports?.includes("commands") && !a.removed && accepts && free && !excluded.has(a.id)
      ? [{ ...a, may_start: { allowed: true, obstacles } }] : [];
  }).sort((a, b) => Number(!!a.may_start.obstacles.length) - Number(!!b.may_start.obstacles.length));
  const duplicates = duplicateNames(agents);
  return agents.map(a => ({
    id: a.id, label: agentLabel(a, picker, duplicates.has(a.name)), owner: picker.labels.lines.get(a.id),
  }));
}

function agentLabel(agent: Agent, picker: Picker, duplicate: boolean) {
  const owner = picker.labels.lines.get(agent.id) ?? (agent.owner.type === "workspace" ? translateUi("the workspace") : picker.who(agent.owner));
  const computer = picker.computers.has(agent.runtime_id) && agent.owner.type === "member";
  const product = computer
    ? picker.member && agent.owner.id === picker.member ? translateUi("Your computer") : translateUi("{{name}}’s computer", { name: owner })
    : agent.runtime_id === picker.runtime ? translateUi("NyxID") : translateUi("Other product");
  const obstacles = agent.may_start?.obstacles;
  const wait = obstacles?.includes("paused") ? translateUi("Paused")
    : obstacles?.includes("offline") ? offlineLabel(agent.last_seen_at)
    : obstacles?.includes("disconnected") ? translateUi("Waiting for a workspace connection")
      : obstacles?.length ? translateUi("Work may have to wait") : null;
  return [agent.name, product, !computer && owner, duplicate && agent.id.slice(-6), wait].filter(Boolean).join(" · ");
}

function decisionLabel(choice: Decision) {
  if (choice === "accept") return translateUi("Accept result");
  if (choice === "cancel") return translateUi("Cancel work");
  return label(choice);
}

function Change({ board, kind, trigger, item, target = "", picker: directory, choices = [], closed, release, template, replan, failed, options = [], restart, current, working, initialOpen, question, dialog }: {
  dialog?: AskDialog; trigger?: string;
  initialOpen?: boolean; question?: string; item?: Item;
  board: Board; kind: Command; target?: string; picker?: Picker; choices?: string[]; closed?: boolean; release?: string; template?: boolean; replan?: string; failed?: string[];
  options?: Decision[]; restart?: boolean; current?: Actor | null; working?: boolean;
}) {
  const navigate = useNavigate();
  const [localOpen, toggle] = useState(initialOpen ?? false);
  const open = dialog?.open ?? localOpen;
  const bounds = useVisualViewportBounds(open && !!question);
  const [revision, capture] = useState(item?.revision);
  const setOpen = (value: boolean) => {
    if (value) capture(item?.revision);
    if (dialog) dialog.onOpen(value);
    else toggle(value);
  };
  const [checks, setChecks] = useState(0);
  const submit = useWorkspaceChange(board, { onWorkChanged: directory?.onWorkChanged });
  const formId = useId();
  const form = useAppForm({ defaultValues: { title: "", text: "", assignee: "", choice: "", note: "" } });
  const requested = form.watch("choice");
  const choice = options.find((v) => v === requested);
  const pick = kind === "create" || kind === "assign" || kind === "route" || choice === "reassign";
  const assigning = open && pick && kind !== "create" ? item?.id ?? directory?.item : undefined;
  const eligible = useItemAgents(board, assigning);
  const picker = assigning && directory ? itemPicker(directory, eligible) : directory;
  const agents = picker && pick ? agentChoices(picker, current) : [];
  const duplicates = duplicateNames(agents);
  const startingAgent = kind === "start" && current?.type === "agent";
  const needsText = ["create","answer","cancel","accept","revise"].includes(kind);
  const assignee = form.watch("assignee");
  const startingDepartment = kind === "start" && current?.type === "department";
  const allowDepartments = pick && kind !== "route";
  const departments = picker && allowDepartments
    ? picker.departments.rows.filter((d) => d.state === "active" && d.routing !== "unknown" && current?.id !== d.id) : [];
  const department = startingDepartment ? picker?.departments.rows.find((d) => d.id === current.id)
    : departments.find((d) => d.id === assignee);
  const agent = startingAgent ? picker?.agents.rows.find((a) => a.id === current.id) : agents.find((a) => a.id === assignee);
  const selected = agent ?? department;
  const missing = pick && !!assignee && !selected;
  const reply = form.watch("text");
  // The graph or version can fail to reload after a refused answer. Keep
  // the draft tied to the exact choice that offered it on this question.
  const [noteChoice, setNoteChoice] = useState<string>();
  const planning = kind === "answer" && closed && choices.includes(reply) && reply === (replan ?? noteChoice);
  const tooLong = planning && Array.from(form.watch("note")).length > 2000;
  const blocked = tooLong || (closed && (!reply || !choices.includes(reply))) || checks > 0 || missing || (pick && kind !== "create" && !selected) || (kind === "decide" && !choice)
    || (startingAgent && !agent);
  const title = {
    start: restart ? translateUi("Start again") : translateUi("Start work"),
    assign: current ? translateUi("Reassign work") : translateUi("Assign work"),
    route: translateUi("Choose a worker"), decide: translateUi("Make a decision"),
    create: translateUi("Create work"), answer: translateUi("Answer"),
    accept: translateUi("Accept result"), revise: translateUi("Request changes"), cancel: translateUi("Cancel work"),
  }[kind];
  const field = {
    start: "", assign: "", route: "", decide: "",
    create: translateUi("Goal"), answer: translateUi("Your answer"),
    accept: translateUi("Feedback (optional)"), revise: translateUi("What should change?"), cancel: translateUi("Reason for canceling"),
  }[kind];
  const confirm = form.handleSubmit((values) => {
    if (blocked) return;
    const text = closed ? values.text : values.text.trim();
    let action: Action;
    switch (kind) {
      case "start": action = { kind, item: target, revision }; break;
      case "assign": action = { kind, item: target, assignee: selected!.id, revision }; break;
      case "route": action = { kind, ask: target, assignee: selected!.id }; break;
      case "decide": action = { kind, ask: target, choice: choice!, assignee: selected?.id }; break;
      case "create": action = { kind, title: values.title.trim(), goal: text, assignee: selected?.id }; break;
      case "cancel": action = { kind, item: target, reason: text, revision }; break;
      case "answer":
        action = { kind, ask: target, text, ...(planning && values.note.trim() ? { note: values.note } : {}) };
        break;
      default: action = { kind: "review", ask: target, approve: kind === "accept", feedback: text };
    }
    submit.mutate(action, { onError: (error) => {
      if (item && error instanceof ApiError && error.status === 412) {
        submit.reset();
        setOpen(false);
        return;
      }
      // A permission refresh may remove the control and its dialog.
      if (error instanceof ApiError && [403, 404, 409, 412].includes(error.status)) toast.error(translateErrorMessage(problem(error, kind)));
    }, onSuccess: (id) => {
      setOpen(false);
      form.reset();
      if (id) void navigate({ to: route, search: { workspace: board.workspace, item: id } });
    } });
  });
  const variant = kind === "cancel" ? "destructive" : kind === "create" || kind === "accept" ? "primary" : "default";
  return <>
    <Button variant={variant} onClick={() => setOpen(true)}>{kind === "create" && <Plus />}{trigger ?? title}</Button>
    <Dialog open={open} onOpenChange={(next) => { if (!submit.isPending) setOpen(next); }}>
      <DialogContent scrollMode={question ? "body" : "content"} style={bounds}
        className={question ? "workspace-question md:max-h-[96dvh] md:max-w-3xl md:pb-0 [&>div]:min-h-0 [&>div]:gap-3" : undefined}>
        <DialogHeader className={question ? "shrink-0 pr-10" : undefined}>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription className={question ? "sr-only" : undefined}>{kind === "cancel" ? translateUi("This also cancels unfinished plan parts.") :
            working ? translateUi("Reassigning stops the current run.") :
            restart ? translateUi("Check what the agent already did. Starting again may repeat those actions.") : translateUi("Review the details before sending.")}</DialogDescription>
        </DialogHeader>
        {question && <DialogBody role="region" tabIndex={0} aria-label={translateUi("Question")}
          className="max-h-[61dvh] flex-none border-b border-hairline pb-3 pr-2">
          {kind === "answer" ? <QuestionText text={question} failed={failed} template={template} /> : <WorkspaceText text={question} />}
        </DialogBody>}
        {pick && picker && !agents.length && !departments.length && !picker.agents.hasNextPage &&
          !picker.agents.isPending && !picker.agents.isError && <div className="min-h-0 space-y-2 overflow-y-auto rounded-lg bg-overlay p-3">
            {picker.setup}
            <Feedback query={picker.connections} /><More query={picker.connections} />
          </div>}
        <form id={formId} onSubmit={(event) => void confirm(event)}
          className={question ? "min-h-0 space-y-3 overflow-y-auto overscroll-contain" : "space-y-4"}>
          {kind === "decide" && <Label className="block space-y-2"><span>{translateUi("Decision")}</span>
            <NativeSelect required {...form.register("choice")}>
              <option value="">{translateUi("Choose an option")}</option>
              {options.map((c) => <option key={c} value={c}>{decisionLabel(c)}</option>)}
            </NativeSelect>
          </Label>}
          {kind === "create" &&
            <Label className="block space-y-2"><span>{translateUi("Title")}</span>
              <Input required maxLength={200} {...form.register("title")} /></Label>}
          {pick && picker && <>
            <Label className="block space-y-2"><span>{translateUi("Assign to")}</span>
              <NativeSelect className="truncate" required={kind !== "create"} {...form.register("assignee")}>
                <option value="">{kind === "create" ? translateUi("Unassigned") : allowDepartments
                  ? translateUi("Choose an agent or department") : translateUi("Choose an agent")}</option>
                {departments.length > 0 && <optgroup label={translateUi("Departments")}>
                  {departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
                </optgroup>}
                {agents.length > 0 && <optgroup label={translateUi("Agents")}>
                  {agents.map((a) => <option key={a.id} value={a.id}>{agentLabel(a, picker, duplicates.has(a.name))}</option>)}
                </optgroup>}
              </NativeSelect>
            </Label>
            {kind === "create" && !assignee && <Unassigned />}
            {missing && <p role="alert" className={secondary}>{translateUi("The assignee is no longer available.")}</p>}
            {!agents.length && picker.agents.hasNextPage && <p className={secondary}>{translateUi("No available agents on this page.")}</p>}
          </>}
          {(allowDepartments || startingDepartment) && picker && <>
            <DirectoryStatus query={picker.departments} kind="departments" />
            {(department || startingDepartment) && <div role="status" className="space-y-1 type-secondary text-text-secondary">
              {startingDepartment && <p>{picker.who(current)}</p>}
              {department && <DepartmentRouting routing={department.routing} />}
            </div>}
          </>}
          {(pick || startingAgent) && picker && <>
            <DirectoryStatus query={picker.agents} kind="agents" />
            {startingAgent && <p className={secondary}>{picker.who(current)}</p>}
            {startingAgent && !selected && picker.agents.hasNextPage && <p className={secondary}>
              {translateUi("Load more agents to check who pays before starting.")}
            </p>}
            {startingAgent && !selected && !picker.agents.hasNextPage && !picker.agents.isPending && !picker.agents.isError &&
              <p role="alert" className={secondary}>{translateUi("The assignee is no longer available.")}</p>}
            {pick && agent && picker.labels.lines.has(agent.id) && <p className={secondary}>
              <bdi>{picker.labels.lines.get(agent.id)}</bdi>
            </p>}
            {agent && <PublicDetails agent={agent} />}
          </>}
          {open && picker && (pick || kind === "start") && <WorkspaceCosts board={board} checks={setChecks}
            owner={agent?.owner} member={picker.member} item={item}
            department={department ?? picker.departments.rows.find(d => d.id === item?.department_id)}
            departmentId={department?.id ?? item?.department_id} />}
          {needsText && <>
            {!!choices.length && <fieldset className="space-y-2">
              <Label asChild><legend>{field}</legend></Label>
              {release && <p className={secondary}>{translateUi("Continues with {{choice}}", { choice: choiceLabel(release, template) })}</p>}
              <div className="flex flex-wrap gap-2">{choices.map((option, i) =>
                <Button key={i} type="button" variant={reply === option ? "primary" : "outline"}
                  className="h-auto whitespace-pre-wrap [overflow-wrap:anywhere]" aria-pressed={reply === option}
                  onClick={() => form.setValue("text", option)}><bdi>{template ? words(option) : option}</bdi></Button>)}</div>
            </fieldset>}
            {planning && <Label className="block space-y-2">
              <span>{translateUi("Note to the planner")} · {translateUi("Optional")}</span>
              <Textarea {...form.register("note", { onChange: () => setNoteChoice(reply) })}
                aria-invalid={!!tooLong} aria-describedby={formId + "-note"} />
              <span id={formId + "-note"} className={tooLong ? "text-stop" : undefined}>{translateUi("Use up to 2,000 characters.")}</span>
            </Label>}
            {!closed && <Label className="block space-y-2"><span>{field}</span>
              <Textarea required={kind !== "accept"} maxLength={kind === "cancel" ? 2000 : 20000} {...form.register("text")} />
            </Label>}
          </>}
          {submit.isError && <p role="alert" className="type-secondary text-destructive">{problem(submit.error, kind)}</p>}
        </form>
        <DialogFooter className={question ? "pt-0 md:shrink-0" : undefined}>
          <Button type="button" variant="ghost" disabled={submit.isPending} onClick={() => setOpen(false)}>{translateUi("Back")}</Button>
          <Button form={formId} variant={question ? "primary" : variant} type="submit" disabled={submit.isPending || blocked}>{title}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
}

function suggestedPrefix(name: string, rejected: string[] = []) {
  const ascii = name.normalize("NFKD").replace(/[^a-zA-Z0-9]/g, "").toUpperCase();
  const base = (/^[A-Z]/.test(ascii) ? ascii : "W" + ascii).padEnd(2, "S").slice(0, 10);
  if (!rejected.includes(base)) return base;
  for (let n = 2; ; n++) {
    const candidate = base.slice(0, 10 - String(n).length) + n;
    if (!rejected.includes(candidate)) return candidate;
  }
}

function WorkspaceForm({ session, organizations = [], workspace, picker, children, first, initiallyOpen = false }: {
  initiallyOpen?: boolean;
  first?: boolean;
  picker?: Picker;
  session: Session; organizations?: { id: string; name: string }[]; workspace?: WorkspaceInfo; children?: ReactNode;
}) {
  const navigate = useNavigate();
  const [open, setOpen] = useState(initiallyOpen);
  function close() {
    setOpen(false);
    if (initiallyOpen && workspace) void navigate({ to: route, search: { workspace: workspace.id }, replace: true });
  }
  const [manualPrefix, setManualPrefix] = useState(false);
  const [more, setMore] = useState(false);
  const [rejected, setRejected] = useState<string[]>([]);
  const [notice, setNotice] = useState("");
  const rangeId = useId();
  const { maximum, unlimited, spending } = useStartsMaximum(session, workspace, open);
  const credits = workspace?.spend_unit === "credit" && !!workspace.limits;
  const initial = spendFields(credits ? workspace.limits : undefined);
  const [refused, setRefused] = useState<bigint>();
  const submit = useWorkspaceChange({ ...session, workspace: workspace?.id });
  const title = workspace ? translateUi("Workspace settings") : translateUi("Create workspace");
  const initialAccess: Access | "unknown" = workspace ? workspace.organization_access ?? "invite_only" : "members";
  const defaults = {
    name: workspace?.name ?? "", prefix: "", organization: workspace?.owner.type === "organization" ? workspace.owner.id : "",
    spending: initial,
    starts: String(workspace ? workspace.limits?.max_runs_per_period ?? "" : 200),
    max_depth: String(workspace?.limits?.max_depth ?? ""),
    max_children: String(workspace?.limits?.max_children ?? ""),
    access: initialAccess, revision: workspace?.revision ?? 0, coordinator: workspace?.coordinator ?? "",
  };
  const form = useAppForm({ defaultValues: defaults });
  const amounts = form.watch("spending");
  const spend = spendChanges(initial, amounts, refused ?? spending);
  const name = form.watch("name");
  const prefix = form.watch("prefix");
  const suggestion = suggestedPrefix(name, rejected);
  function replacePrefix(value: string, taken: boolean) {
    const excluded = [...rejected, value];
    setRejected(excluded);
    const next = suggestedPrefix(name, excluded);
    setManualPrefix(true);
    form.setValue("prefix", next);
    setMore(true);
    setNotice(taken
      ? translateUi("That prefix is already in use. Try {{prefix}} or enter another one.", { prefix: next })
      : translateUi("That prefix isn’t valid. Try {{prefix}} or enter another one.", { prefix: next }));
  }
  const organization = form.watch("organization");
  const startCount = form.watch("starts");
  const split = [
    { field: "max_depth", value: form.watch("max_depth"), max: 10,
      title: translateUi("Levels below a goal"),
      help: translateUi("Choose how many levels a goal can have below it, from 1 to 10.") },
    { field: "max_children", value: form.watch("max_children"), max: 100,
      title: translateUi("Parts of one step"),
      help: translateUi("Set a limit of 1 to 100 direct parts per step, including open and closed parts.") },
  ] as const;
  const endless = startCount === String(unlimitedStarts);
  // Preserve existing counts outside the editor's range on spend-only changes.
  const keepStarts = credits && startCount === defaults.starts;
  const selected = form.watch("coordinator");
  const changing = !!workspace && (workspace.coordinator ?? "") !== selected;
  const candidates = picker?.agents.rows.filter(a => !a.supports?.includes("commands") && a.state === "active" && a.enabled) ?? [];
  const appoint = changing && selected ? appointment(candidates.find(a => a.id === selected)) : undefined;
  const changed = workspace && workspace.revision !== form.watch("revision");
  const confirm = form.handleSubmit((values) => {
    if (changed || appoint?.blocked || spend.invalid) return;
    const limits = credits ? { goal_credits: spend.goal_credits, period_credits: spend.period_credits } : {};
    const access = values.organization && values.access !== "unknown" && (!workspace || values.access !== initialAccess)
      ? values.access : undefined;
    const name = values.name.trim();
    const key = (manualPrefix ? prefix : suggestion).toUpperCase();
    if (!workspace && !/^[a-zA-Z][a-zA-Z0-9]{1,9}$/.test(manualPrefix ? prefix : suggestion)) {
      replacePrefix(key, false);
      return;
    }
    const starts = values.starts && values.starts !== defaults.starts ? Number(values.starts) : undefined;
    const edited = (field: "max_depth" | "max_children") =>
      defaults[field] && values[field] && Number(values[field]) !== Number(defaults[field]) ? Number(values[field]) : undefined;
    const action: Action = workspace
      ? { kind: "settings", name, access, starts, ...limits, revision: values.revision,
        max_depth: edited("max_depth"), max_children: edited("max_children"),
        coordinator: !changing ? undefined : selected
          ? { action: "appoint", agent: selected, reads_all: true, grant: appoint?.grant }
          : { action: "remove" } }
      : { kind: "new_workspace", name, starts, key_prefix: key, organization: values.organization || undefined, access };
    setNotice("");
    submit.mutate(action, { onError: (error) => {
      if (error instanceof ApiError && error.errorResponse.error === "limit_spend_ceiling") {
        setRefused(refusedMaximum(error.errorResponse));
      }
      if (!workspace && error instanceof ApiError && error.errorResponse.error === "already_exists") {
        replacePrefix(key, true);
      }
      if (error instanceof ApiError && [403, 404].includes(error.status)) toast.error(translateErrorMessage(problem(error)));
    }, onSuccess: (id) => {
      close();
      if (id) void navigate({ to: route, search: { workspace: id } });
    } });
  });
  return <>
    <Button variant={first ? "outline" : workspace ? "default" : "primary"} onClick={() => {
      setManualPrefix(false);
      setRefused(undefined);
      setMore(false);
      setNotice("");
      setRejected([]);
      form.reset(defaults);
      submit.reset();
      setOpen(true);
    }}>{!workspace && <Plus />}{first ? translateUi("Create it myself") : title}</Button>
    <Dialog open={open} onOpenChange={(next) => { if (!next && !submit.isPending) close(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{workspace?.stopped ? translateUi("This workspace is stopped by a platform administrator.") : workspace && workspace.state !== "active" ? label(workspace.state) : workspace ? translateUi("Review the details before sending.") : translateUi("Give your workspace a name. You can add agents after you create it.")}</DialogDescription>
        </DialogHeader>
        {(!workspace || (workspace.state === "active" && !workspace.stopped)) && <form onSubmit={(event) => void confirm(event)}
          className={workspace ? "flex-none! space-y-4" : "space-y-4"}>
          <Label className="block space-y-2"><span>{translateUi("Workspace name")}</span>
            <Input required maxLength={100} readOnly={submit.isPending} {...form.register("name")} />
          </Label>
          {!workspace && <button className="flex min-h-7 items-center gap-1 type-action-link text-violet-deep"
            type="button" aria-expanded={more} onClick={() => setMore(!more)}>
            <ChevronRight className={more ? "size-4 rotate-90" : "size-4"} />{translateUi("More settings")}
          </button>}
          <div className="space-y-4" hidden={!workspace && !more}>
            {!workspace && organizations.length > 0 && <Label className="block space-y-2"><span>{translateUi("Owner")}</span>
              <NativeSelect {...form.register("organization")}>
                <option value="">{translateUi("Personal")}</option>
                {organizations.map((org) => <option key={org.id} value={org.id}>{org.name}</option>)}
              </NativeSelect>
            </Label>}
            {!workspace && <Label className="block space-y-2"><span>{translateUi("Work item prefix")}</span>
              <Input className="uppercase" readOnly={submit.isPending} aria-describedby="prefix-help" {...form.register("prefix")}
                value={manualPrefix ? prefix : suggestion} onChange={e => {
                  setManualPrefix(true);
                  form.setValue("prefix", e.target.value);
                  setNotice("");
                  if (submit.isError) submit.reset();
                }} />
            </Label>}
            {!workspace && <p id="prefix-help" className={secondary}>{translateUi("Use 2–10 letters or numbers, starting with a letter. For example, OPS gives you OPS-1.")}</p>}
            {organization && <Label className="block space-y-2"><span>{translateUi("Who can enter")}</span>
              <NativeSelect {...form.register("access")}>
                {initialAccess === "unknown" && <option value="unknown" disabled>{translateUi("Unknown")}</option>}
                <option value="members">{translateUi("All organization members")}</option>
                <option value="invite_only">{translateUi("Invitation only")}</option>
              </NativeSelect>
            </Label>}
            {(!workspace || workspace.limits?.max_runs_per_period != null) && <div className="space-y-1">
              <Label className="block space-y-2">
                <span>{workspace?.limits?.period_seconds && workspace.limits.period_seconds !== 86400
                  ? translateUi("Starts in {{seconds}} seconds", { seconds: workspace.limits.period_seconds })
                  : translateUi("Starts in 24 hours")}</span>
                {!endless && <Input type="number" aria-describedby={rangeId} min={keepStarts ? 0 : 1} max={keepStarts ? Math.max(maximum, Number(startCount)) : maximum} onInvalid={() => setMore(true)} step={1} required {...form.register("starts")} />}
              </Label>
              {!endless && <p id={rangeId} className={secondary}>{startsRange(maximum)}</p>}
              {(unlimited || endless) && <Label className="flex min-h-7 items-center gap-2"><input type="checkbox" className="accent-violet-deep" checked={endless}
                onChange={e => form.setValue("starts", String(e.target.checked ? unlimitedStarts : 200))} />{translateUi("No limit")}</Label>}
              <p className={secondary}>{translateUi("Each run and each question to an agent counts as one start. Raising this limit can increase costs.")}</p>
            </div>}
            {split.map(({ field, value, max, title, help }) => {
              const current = workspace?.limits?.[field];
              if (current == null) return null;
              const unchanged = Number(value) === current;
              const limit = workspace?.agent_limits?.[field];
              const description = rangeId + field;
              return <div key={field} className="space-y-1">
                <Label className="block space-y-2">
                  <span>{title}</span>
                  <Input type="number" required step={1} readOnly={submit.isPending} aria-describedby={description}
                    min={unchanged ? Math.min(1, current) : 1} max={unchanged ? Math.max(max, current) : max}
                    {...form.register(field)} />
                </Label>
                <p id={description} className={secondary}>{help}
                  {limit != null && Number(value) > limit && <> {field === "max_depth"
                    ? translateUi("NyxID agents can split work into at most {{limit}} levels below a goal.", { limit })
                    : translateUi("NyxID agents can create at most {{limit}} parts per step.", { limit })}</>}
                </p>
              </div>;
            })}
            {credits && <WorkspaceSpendLimits values={amounts} checks={spend} maximum={refused ?? spending}
              seconds={workspace?.limits?.period_seconds} disabled={submit.isPending}
              change={value => {
                form.setValue("spending", value);
                if (submit.isError) submit.reset();
              }} />}
          </div>
          {workspace && picker && <div className="space-y-2">
            <Label className="block space-y-2"><span>{translateUi("Coordinator")}</span>
              <NativeSelect {...form.register("coordinator")}>
                <option value="">{translateUi("No coordinator")}</option>
                {workspace.coordinator && !candidates.some(a => a.id === workspace.coordinator) &&
                  <option disabled value={workspace.coordinator}>{picker.who({ type: "agent", id: workspace.coordinator })}</option>}
                {candidates.map(a => <option key={a.id} value={a.id}>{picker.who({ type: "agent", id: a.id })}</option>)}
              </NativeSelect>
            </Label>
            <More query={picker.agents} />
            {changing && selected && <p className={secondary}>{translateUi("The coordinator and the service that runs it can read all work in this workspace.")}</p>}
            <CreationNotice choice={appoint} />
          </div>}
          {notice ? <p role="alert" className="type-secondary text-destructive">{notice}</p>
            : changed ? <p role="alert" className={secondary}>{translateUi("Settings changed. Reopen this dialog to review them.")}</p>
            : submit.isError && <p role="alert" className="type-secondary text-destructive">{problem(submit.error, workspace ? undefined : "new_workspace")}</p>}
          <DialogFooter>
            <Button type="button" variant="ghost" disabled={submit.isPending} onClick={close}>{translateUi("Back")}</Button>
            <Button variant="primary" type="submit" disabled={!name.trim() || submit.isPending || changed || appoint?.blocked || spend.invalid}>{workspace ? translateUi("Save") : title}</Button>
          </DialogFooter>
        </form>}
        {workspace && workspace.state === "active" && !workspace.stopped &&
          <WorkspaceTemplates session={session} workspace={workspace.id} />}
        {children}
      </DialogContent>
    </Dialog>
  </>;
}
