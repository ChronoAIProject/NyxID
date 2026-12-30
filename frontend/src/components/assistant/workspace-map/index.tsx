import { useAskTime } from "@/lib/assistant/workspace-question";
import { offMessage, workspaceLabels } from "@/lib/assistant/workspace-labels";
import { useEffect, useState, type ReactNode } from "react";
import { Link, useNavigate } from "@tanstack/react-router";
import { MessageCircleOff } from "lucide-react";
import { WorkspaceAgentChat } from "../workspace-chat";
import { WorkspaceRefusal, type RefusedRead } from "../workspace-refusal";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useOpenWorkspaceChat } from "../workspace-chat-context";
import {
  retryWorkspaceRead, useReadRefused, useWorkspacePages, useWorkspaceRead, useWorkspaceSnapshot, useWorkspaceStream,
  type Board,
} from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { NativeSelect } from "@/components/ui/native-select";
import * as schema from "@/schemas/assistant_workspaces";
import { workStats } from "@/schemas/workspace-activity";
import { team, waitPage, personalNeeds, workTree, type Named } from "@/schemas/workspace-map";
import { AssistantButton as Button } from "../ui/button";
import { DepartmentDialog } from "../workspace-departments";
import { focus } from "./canvas";
import { WorkReview } from "../workspace-reviews";
import { myAsk, teamModel, type WaitViewer } from "./model";
import { WorkspaceStop } from "../workspace-stop";
import { WorkCost } from "../workspace-work";
import { statsProblem, taskTimes } from "../workspace-activity/format";
import { TeamDiagram } from "./team";
import { useMapView } from "./view";
import { WorkDiagram } from "./work";

type Props = {
  board: Board;
  refused: RefusedRead[];
  workspace: Pick<ReturnType<typeof schema.workspace.parse>, "name" | "state" | "stopped" | "spend_unit" | "nyxid_runtime" | "escalation_contact">;
  work: ReturnType<typeof useWorkspacePages<schema.Item>>;
  role?: string;
  identity: ReturnType<typeof useWorkspaceRead<string | null>>;
  canRespond: WaitViewer["canRespond"];
  organization?: string;
  mode: "team" | "work";
  tree: boolean;
  selected?: string;
  header: ReactNode;
  back: ReactNode;
  problem: (error: unknown) => string;
  label: (code: string) => string;
};

const teamLimit = 200;
const recentPages = 3;
const route = "/assistant/workspaces";

function CreateDepartment({ board, ...props }: Omit<React.ComponentProps<typeof DepartmentDialog>, "departments" | "editable">) {
  const departments = useWorkspacePages({ ...board, view: "departments" }, schema.department);
  return <DepartmentDialog board={board} departments={departments} editable {...props} />;
}

export default function WorkspaceMap({ board, refused, workspace, organization, work, role, identity, canRespond, mode, tree, selected, header, back, problem, label }: Props) {
  const id = board.workspace;
  const navigate = useNavigate();
  const { outline, toggle } = useMapView(tree);
  const [create, setCreate] = useState(false);
  const canChat = !!useOpenWorkspaceChat();
  const isTeam = mode === "team";
  const first = work.rows[0];
  const item = selected ?? first?.root_id ?? first?.id;
  const directory = useWorkspacePages({ ...board, view: "agents" }, schema.agent);
  const members = useWorkspacePages({ ...board, view: "members" }, schema.member);
  const groups = useWorkspaceSnapshot({ ...board, view: "team" }, team, isTeam, { staleTime: 0 });
  const agentStats = useWorkspaceSnapshot({ ...board, view: "work_stats", cacheScope: "team",
    filters: { by: "agent", limit: String(teamLimit) } }, workStats("agent"), isTeam);
  const departmentStats = useWorkspaceSnapshot({ ...board, view: "work_stats", cacheScope: "team",
    filters: { by: "department", limit: String(teamLimit) } }, workStats("department"), isTeam);
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const waits = useWorkspaceSnapshot({ ...board, view: "waits" }, waitPage, isTeam);
  const questions = isTeam ? waits.data?.pages.flatMap(p => p.items) ?? [] : [];
  const now = useAskTime(questions);
  const plans = useWorkspaceSnapshot({ ...board, view: "work_tree", item }, workTree, !isTeam && !!item);
  const showCost = !isTeam && !!item && workspace.spend_unit === "credit";
  const detail = useWorkspaceRead({ ...board, view: "item", item }, schema.workItem, { enabled: showCost });
  const departments = useWorkspaceSnapshot({ ...board, view: "departments" }, schema.page(schema.department), !isTeam && !!item);
  // The board list starts before these reads. Replay from that position so
  // changes while the lazy chunk or a snapshot loads also invalidate it.
  const live = useWorkspaceStream(board, work.data?.pages[0]?.as_of);
  const queries = [
    work, members, directory, ...(isTeam ? [groups, waits] : item ? [plans, departments] : []),
  ];
  // Each cursor depends on its predecessor. Limit concurrent continuations
  // across team, directory, owner, work and wait reads, including empty pages.
  const teamPages = isTeam ? groups.data?.pages ?? [] : [];
  const count = teamPages.reduce((n, page) => n + page.agents.length, 0);
  const errors = [...queries, identity, ...(showCost ? [detail] : [])].filter(q => q.isError);
  const denied = [
    ...refused,
    useReadRefused(detail, { target: item }) && detail, useReadRefused(plans, { target: item }) && plans,
    useReadRefused(groups) && groups, useReadRefused(waits) && waits,
    useReadRefused(directory) && directory, useReadRefused(members) && members,
    useReadRefused(departments) && departments,
  ].filter(q => q !== false);
  const pending = queries.filter(q => q.hasNextPage);
  const continuations = pending.filter(q => !q.isError &&
    (q.data?.pages.length ?? 0) < (q === work || q === waits ? recentPages : teamLimit) &&
    (q !== groups || count < teamLimit) && (q !== directory || directory.rows.length < teamLimit));
  useEffect(() => {
    if (!isTeam || denied.length || live === "refused") return;
    const slots = Math.max(0, 3 - queries.filter(q => q.isFetching).length);
    for (const query of continuations.filter(q => !q.isFetching).slice(0, slots)) {
      void query.fetchNextPage({ cancelRefetch: false });
    }
  });
  if (live === "refused") return <>{back}<p role="alert">{t("You don’t have access to this workspace or action.")}</p></>;
  if (denied.length) return <>{back}<WorkspaceRefusal reads={denied} problem={problem} /></>;
  const more = isTeam ? [] : pending;
  const loading = queries.some(q => q.isPending) || identity.isPending || (isTeam && !!continuations.length);
  // Older work can all be finished, and the work map loads a goal's parts by
  // themselves. So more pages of work don't mean that this map lacks any.
  const incomplete = !!errors.length || pending.some(q => q !== work) ||
    count > teamLimit || queries.some(q => q.interrupted);
  const pages = isTeam ? [] : plans.data?.pages ?? [];
  // The snapshot has no switch reasons. Use the agent directory for these and ownership.
  const snapshot = new Map([...teamPages.flatMap(p => p.agents), ...pages.flatMap(p => p.agents)]
    .map(a => [a.id, a.name]));
  const labels = workspaceLabels(directory.rows.map(a => ({ ...a, name: snapshot.get(a.id) ?? a.name })),
    members.rows, identity.data, organization);
  const names = new Map([
    ...labels.people,
    ...snapshot,
    ...labels.names,
    ...(departments.isEnabled ? departments.data?.pages ?? [] : []).flatMap(p => p.items).map(d => [d.id, d.name] as const),
  ]);
  const who = (actor: schema.Actor) => names.get(actor.id ?? "") || (actor.type === "member" ? t("A person") : label(actor.type));
  const chat = (agent: Named) => canChat && agent.chat
    ? <WorkspaceAgentChat agent={agent.chat.agent} name={agent.name} />
    : isTeam ? <span title={t("Chat unavailable here")} className="shrink-0 text-text-tertiary">
      <MessageCircleOff className="size-3.5" /><span className="sr-only">{t("Chat unavailable here")}</span>
    </span> : <span className="min-w-0 text-right type-group-label text-text-tertiary" title={t("Chat unavailable here")}>{t("Chat unavailable here")}</span>;
  const goals = new Map<string, string>();
  for (const row of work.rows) {
    if (!row.parent_id) goals.set(row.id, row.key + " · " + row.title);
  }
  const goal = pages[0]?.root_id ?? item;
  const root = pages.flatMap(p => p.items).find(row => row.id === goal);
  if (goal && !goals.has(goal)) goals.set(goal, root ? root.key + " · " + root.title : t("Goal"));
  const search = { workspace: id, map: mode, item: isTeam ? undefined : item, tree: tree || undefined };
  const reports = [agentStats, departmentStats];
  const reportError = reports.find(q => q.isError);
  const emptyReport = reports.every(q => q.isSuccess && !q.hasNextPage && !q.data.pages[0]?.items.length);
  const toolbar = <>
    <nav aria-label={t("Map view")} className="flex gap-1 rounded-full bg-quiet p-1">
      {(["team", "work"] as const).map(tab =>
        <Link key={tab} to={route} search={{ ...search, map: tab, item: tab === "work" ? item : undefined }}
          aria-current={tab === mode ? "page" : undefined}
          className={`${focus} rounded-full px-4 py-1.5 type-secondary-emphasis ${tab === mode ? "bg-box text-foreground shadow-box" : "text-muted-foreground hover:bg-overlay"}`}>
          {tab === "team" ? t("Team") : t("Work")}
        </Link>)}
    </nav>
    {isTeam && <span className="type-secondary text-muted-foreground" role="status">
      {t("Last 7 days")} · {emptyReport ? t("No finished tasks in this period.") : t("Finished tasks")}
      {reportError && <> · {statsProblem(reportError.error, problem)}</>}
      {reports.some(q => q.hasNextPage) && <> · <Link className={`${focus} underline`} to={route}
        search={{ workspace: id, activity: 1 }}>{t("See Activity for the full report.")}</Link></>}
    </span>}
    {!isTeam && goals.size > 1 && <div className="order-last w-full md:order-none md:w-60">
      <NativeSelect aria-label={t("Goal")} value={goal} onChange={e => void navigate({ to: route, search: { ...search, item: e.target.value } })}>
        {[...goals].map(([key, text]) => <option key={key} value={key}>{text}</option>)}
      </NativeSelect>
    </div>}
  </>;
  const actions = toggle && <Button variant="text" asChild>
    <Link to={route} search={{ ...search, tree: tree ? undefined : true }}>
      {toggle}
    </Link>
  </Button>;
  const main = isTeam ? groups : item ? plans : null;
  const ready = !main?.isPending && (!isTeam || !loading);
  const editable = !workspace.stopped && workspace.state === "active" && (role === "owner" || role === "admin");
  const viewer = { member: identity.isSuccess ? identity.data : null, people: labels.people, canRespond };
  const directoryById = new Map(directory.rows.map(row => [row.id, row]));
  function hierarchy() {
    let remaining = teamLimit;
    const visible = teamPages.map(page => {
      const agents = page.agents.slice(0, remaining);
      remaining -= agents.length;
      return { ...page, agents };
    });
    const needs = guild ? personalNeeds(waits.data?.pages[0]?.needs_you, viewer.member, canRespond) : undefined;
    const contact = workspace.escalation_contact;
    const model = teamModel(visible, directory.rows.slice(0, teamLimit), work.rows, questions, viewer, who, label,
      workspace.nyxid_runtime, needs?.rows, contact ? { id: contact, name: labels.people.get(contact) } : undefined, now);
    const { agents, tasks } = model;
    const totals = new Map(reports.flatMap(q => q.isSuccess ? q.data.pages[0]!.items : []).map(row => [row.id, row]));
    function stats(key: string) {
      const report = agents.has(key) ? agentStats : departmentStats;
      const row = totals.get(key);
      if (!report.isSuccess || (!row && report.hasNextPage)) return null;
      const times = row && taskTimes(row);
      return <span className="block type-secondary tabular-nums text-text-secondary text-pretty">
        {t("{{total}} finished", { total: row?.completed ?? 0 })}
        {times?.timed && <> · {times.timed}</>}
        {times?.time && <> · <span className="inline-block max-w-full">{times.label} · {times.time}</span></>}
      </span>;
    }
    for (const card of model.data.agents) {
      const row = directoryById.get(card.id);
      if (row && !row.enabled && !agents.get(card.id)?.enabled) card.activity = { tone: "paused", text: offMessage(row) };
    }
    return <TeamDiagram owners={labels.lines} stats={emptyReport ? undefined : stats}
      data={{ ...model.data, name: workspace.name }} outline={outline} toolbar={toolbar} actions={actions}
      incomplete={incomplete || model.incomplete || needs?.partial}
      empty={!groups.hasNextPage && !model.incomplete && <div className="flex flex-wrap items-center justify-center gap-3 px-3 pb-4 type-secondary text-text-tertiary">
        {agents.size ? t("No departments yet.") : workspace.stopped ? t("No agents in this workspace.") : t("No agents yet. Open List to see how to add one.")}
        {editable && !!agents.size && <Button size="sm" onClick={() => setCreate(true)}>{t("Create department")}</Button>}
      </div>}
      action={key => chat(agents.get(key)!)}
      requestLink={({ item, ask, card }, title) => {
        if (ask || card) {
          const approval = card ? needs?.rows.find(n => n.approval_review?.card === card)?.approval_review : undefined;
          return <WorkReview board={board} item={item} ask={ask} approval={approval}>{title}</WorkReview>;
        }
        const row = work.rows.find(w => w.id === item);
        return <div className="flex flex-wrap items-center gap-1">
          <Link to={route} className={`${focus} block hover:underline`} search={{ workspace: id, item }}>{title}</Link>
          {canRespond(row?.approval_review) && <WorkReview key={row?.approval_review?.card} board={board} item={item}
            approval={row?.approval_review} ask={myAsk(questions.filter(q => q.item === item), viewer.member, row?.unknown_review)} />}
        </div>;
      }}
      open={(key, title) => tasks.has(key) ? <Link to={route} className={`${focus} min-w-0 hover:text-violet-deep`}
        search={{ workspace: id, item: tasks.get(key) }}>{title}</Link> : title}
      task={(key, title) => {
        const primary = tasks.get(key);
        const links = (agents.get(key)?.work ?? []).filter(row => row.id !== primary);
        return <>
          <Link to={route} className={`${focus} block hover:underline`}
            search={{ workspace: id, item: primary, map: "work", tree: tree || undefined }}>{title}</Link>
          {outline && links.map(row => <Link key={row.id} to={route}
            className={`${focus} block type-secondary text-muted-foreground hover:underline`}
            search={{ workspace: id, item: row.id, map: "work", tree: tree || undefined }}>{row.title}</Link>)}
        </>;
      }} />;
  }
  return <>
    <div className="flex flex-wrap items-center justify-between gap-3">
      {back}
      <span role="status" className="flex items-center gap-2 type-secondary text-text-tertiary">
        <span className={`size-1.5 rounded-full ${live === "live" ? "bg-success" : "bg-warning"}`} />
        {live === "limited" ? t("Live update limit reached. Retrying automatically.") :
          live === "live" ? t("Live") : live === "connecting" ? t("Connecting…") : t("Reconnecting")}
      </span>
    </div>
    <WorkspaceStop stopped={workspace.stopped} />
    <header className="flex flex-wrap items-center justify-between gap-3">{header}</header>
    {!!errors.length && <div role="alert" className="flex items-center gap-2 type-secondary">
      {problem(errors[0]!.error)}
      <Button variant="quiet" onClick={() => errors.forEach(retryWorkspaceRead)}>{t("Retry")}</Button>
    </div>}
    <section className="min-w-0 md:overflow-hidden md:rounded-[18px] md:border md:border-line md:bg-background/75">
      {!ready || (main?.isError && !main.isFetchNextPageError) ? <div className="flex flex-wrap items-center gap-3 p-4">
        {toolbar}{!ready && <span role="status">{t("Loading…")}</span>}
      </div> : isTeam ? hierarchy() :
        <WorkDiagram directory={directoryById} viewer={viewer} owners={labels.lines} key={item} board={board} workspace={id} who={who} label={label} pages={pages} chat={chat}
          outline={outline} toolbar={toolbar} actions={actions} incomplete={incomplete || loading} />}
      {!!more.length && <div className="flex justify-center py-3">
        <Button variant="quiet" disabled={more.some(q => q.isFetching)}
          onClick={() => more.forEach(q => void q.fetchNextPage())}>{t(more.every(q => q === work) ? "Load older goals" : "Load more")}</Button>
      </div>}
    </section>
    {showCost && plans.isSuccess && detail.isSuccess && detail.data.id === item && detail.data.cost && <section className="space-y-3">
      <h2 className="type-section-heading">{t("Costs")} · {detail.data.key}</h2>
      <div className="max-w-md"><WorkCost cost={detail.data.cost} unit={workspace.spend_unit} /></div>
    </section>}
    {editable && create && isTeam && <CreateDepartment board={board} agents={directory} who={who} owners={labels.lines} close={() => setCreate(false)} />}
  </>;
}
