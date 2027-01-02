import { useEffect, useId, useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { CheckCircle2, CircleAlert, CircleDashed, CircleDot, CircleSlash2, Clock3, FileCheck2, Hand } from "lucide-react";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { useMediaQuery } from "@/hooks/use-media-query";
import { retryWorkspaceRead, useReadRefused, useWorkspacePages, useWorkspaceSnapshot, type Board, type WorkspacePages } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { workspaceDate } from "@/lib/assistant/workspace-question";
import { scheduleDeadline } from "@/lib/schedule-deadline";
import { formatRelativeTime } from "@/lib/utils";
import { workItem, type Actor, type Agent, type Department, type Item } from "@/schemas/assistant_workspaces";
import { team, waitPage } from "@/schemas/workspace-map";
import { AssistantButton as Button } from "../ui/button";
import { duration } from "../workspace-activity/format";
import { Capacity, ServiceWait } from "../workspace-capacity";
import { card, focus } from "../workspace-map/canvas";
import { WorkReview } from "../workspace-reviews";
import { WorkspaceRefusal, type RefusedRead } from "../workspace-refusal";
import { WorkFailure, WorkTime } from "../workspace-work";
import { canAnswer, myAsk, waiting, type WaitViewer } from "../workspace-map/model";
import { Avatar } from "../workspace-map/team";
import { asksByItem, claims, columnOf, columns, defaultPeriod, finishedIn, latest, openStatuses, periods, sorted, waitFacts, waitGroups, type Column, type Period, type WaitFacts } from "./model";

const route = "/assistant/workspaces";
const secondary = "type-secondary text-text-tertiary";
const openPages = 4;
const askPages = 5;
const teamPages = 7;
const doneAtFirst = 20;

type ListState = Pick<ReturnType<typeof useWorkspaceSnapshot>, "isPending" | "isFetching" | "isError" | "hasNextPage" | "interrupted">;

function complete(q: ListState) {
  return !q.isPending && !q.isError && !q.hasNextPage && !q.interrupted && !q.isFetching;
}

type Props = {
  board: Board;
  stopped: boolean;
  refused: RefusedRead[];
  work: WorkspacePages & { rows: Item[] };
  agents: ListState & { rows: Agent[] };
  repair: (item: Item, action: NonNullable<WaitFacts["action"]>) => ReactNode;
  departments: { rows: Department[] };
  viewer: WaitViewer;
  who: (actor?: Actor | null) => string;
  label: (code: string) => string;
  /** What this work waits for, in words. */
  reason: (item: Item, offline: boolean) => string;
  /** An approval in NyxID that only this person can give. */
  approves: (item: Item) => boolean;
  problem: (error: unknown) => string;
};

function heading(column: Column) {
  switch (column) {
    case "todo": return { title: t("To do"), Icon: CircleDashed, tone: "text-text-tertiary" };
    case "working": return { title: t("In progress"), Icon: CircleDot, tone: "text-primary-text" };
    case "waiting": return { title: t("Waiting"), Icon: Clock3, tone: "text-text-tertiary" };
    case "you": return { title: t("Needs you"), Icon: Hand, tone: "text-warning" };
    case "review": return { title: t("In review"), Icon: FileCheck2, tone: "text-primary-text" };
    case "done": return { title: t("Done"), Icon: CheckCircle2, tone: "text-success" };
  }
}

function periodName(period: Period) {
  switch (period) {
    case "1": return t("Last 24 hours");
    case "7": return t("Last 7 days");
    case "30": return t("Last 30 days");
    case "date": return t("Since a date");
    case "": return t("Any time");
  }
}

function useWork(board: Board, status: string) {
  const query = useWorkspacePages({ ...board, view: "work", filters: { status } }, workItem);
  return { ...query, workStatus: status, refused: useReadRefused(query) };
}

function Filter({ title, all, choices, value, change }: {
  title: string; all: string; choices: [string, string][]; value: string; change: (next: string) => void;
}) {
  if (choices.length < 2 && !value) return null;
  return <NativeSelect aria-label={title} value={value} onChange={e => change(e.target.value)}
    className={`assistant-ui max-w-52 truncate rounded-full border-none bg-quiet type-secondary-emphasis focus-visible:outline-solid ${focus}`}>
    <option value="">{all}</option>
    {value && !choices.some(([id]) => id === value) && <option value={value} disabled>{t("Unavailable")}</option>}
    {choices.map(([id, name]) => <option key={id} value={id}>{name}</option>)}
  </NativeSelect>;
}

export default function WorkspaceBoard({ board, stopped, refused, work, agents, departments, viewer, who, label, reason, repair, approves, problem }: Props) {
  const [grouped, setGrouped] = useState(false);
  const [now, setNow] = useState(Date.now);
  const desktop = useMediaQuery("(min-width: 768px)");
  const [filters, setFilters] = useState({ department: "", agent: "", goal: "", goals: false });
  const [chosen, choose] = useState<Column>();
  const [shown, show] = useState(doneAtFirst);
  const [period, setPeriod] = useState<Period>(defaultPeriod);
  const [day, setDay] = useState("");
  const headings = useId();
  const [backlog, queued, working, paused, review] = [
    useWork(board, openStatuses[0]), useWork(board, openStatuses[1]), useWork(board, openStatuses[2]),
    useWork(board, openStatuses[3]), useWork(board, openStatuses[4]),
  ];
  const finished = [useWork(board, "completed"), useWork(board, "failed"), useWork(board, "canceled"), useWork(board, "rejected")];
  const waits = useWorkspaceSnapshot({ ...board, view: "waits" }, waitPage);
  const groups = useWorkspaceSnapshot({ ...board, view: "team" }, team, true, { staleTime: 0 });
  const open = [backlog, queued, working, paused, review];
  const limits = new Map<unknown, number>([...open.map(q => [q, openPages] as const), [waits, askPages], [groups, teamPages]]);
  const queries = [
    ...open, ...finished,
    { ...waits, refused: useReadRefused(waits) },
    { ...groups, refused: useReadRefused(groups) },
  ];
  const errors = queries.filter(q => q.isError);
  const denied = [...refused, ...queries.filter(q => q.refused)];
  const continued = [...open, waits, groups].filter(q => q.hasNextPage && !q.isError &&
    (q.data?.pages.length ?? 0) < limits.get(q)!);
  // Each cursor needs the page before it. Limit concurrent continuations to three.
  useEffect(() => {
    if (denied.length) return;
    const slots = Math.max(0, 3 - queries.filter(q => q.isFetching).length);
    for (const query of continued.filter(q => !q.isFetching).slice(0, slots)) {
      void query.fetchNextPage({ cancelRefetch: false });
    }
  });

  // A move can put a task beyond the loaded pages of its new status.
  // Use List only until the corresponding Board list has loaded.
  const lists = [...open, ...finished];
  const loaded = new Set(lists.filter(q => q.data).map(q => q.workStatus));
  const items = latest([...work.rows.filter(row => !loaded.has(row.status)), ...lists.flatMap(q => q.rows)]);
  let next = now + 60_000;
  for (const item of items.values()) {
    if (item.status !== "queued" || !item.not_before) continue;
    const start = Date.parse(item.not_before);
    if (start > now) next = Math.min(next, start);
  }
  useEffect(() => scheduleDeadline(next, setNow), [next]);
  if (denied.length) return <WorkspaceRefusal reads={denied} problem={problem} />;
  const questions = waits.data?.pages.flatMap(p => p.items) ?? [];
  const asks = asksByItem(questions);
  const teams = groups.data?.pages ?? [];
  const held = claims(teams);
  const roster = new Map(teams.flatMap(p => p.agents).map(a => [a.id, a]));
  const names = new Map([...teams.flatMap(p => p.departments), ...departments.rows].map(d => [d.id, d.name]));
  const agentNames = new Map([...roster].map(([id, a]) => [id, a.name]));
  for (const a of agents.rows) agentNames.set(a.id, who({ type: "agent", id: a.id }));
  const holder = (item: Item) => item.approval_agent ?? item.service_wait?.agent ?? held.get(item.id) ??
    (item.assignee?.type === "agent" ? item.assignee.id : undefined);
  const group = (item: Item) => item.department_id ?? (item.assignee?.type === "department" ? item.assignee.id : undefined);
  const goal = (item: Item) => item.root_id ?? item.id;
  const mine = (item: Item) => viewer.canRespond(item.approval_review) && !item.closed_at && (!!item.approval_review || approves(item) ||
    item.local_wait?.reason === "review" || !!asks.get(item.id)?.some(ask => canAnswer(ask, viewer.member, item.unknown_review)));

  const every = [...items.values()];
  const position = open[0]?.data?.pages[0]?.as_of;
  const samePosition = !!position && open.every(q => q.data?.pages.every(page => page.as_of === position));
  const facts = waitFacts(every, questions, teams, agents.rows, {
    statuses: new Set(open.filter(complete).map(q => q.workStatus)),
    snapshot: samePosition && open.every(complete), asks: complete(waits),
    team: complete(groups) && !teams.some(p => p.partial), agents: complete(agents),
  }, now);
  const visible = every.filter(item =>
    (!filters.department || group(item) === filters.department) &&
    (!filters.agent || holder(item) === filters.agent) &&
    (!filters.goal || goal(item) === filters.goal) &&
    (!filters.goals || !item.parent_id));
  const filtered = !!(filters.department || filters.agent || filters.goal || filters.goals);
  const lanes = new Map<Column, Item[]>(columns.map(column => [column, []]));
  for (const item of visible) lanes.get(columnOf(item, mine(item)))!.push(item);
  const everFinished = lanes.get("done")!;
  lanes.set("done", everFinished.filter(finishedIn(period, day)));

  const byName = (a: [string, string], b: [string, string]) => a[1].localeCompare(b[1]);
  const groupChoices = [...new Set(every.map(group))].filter(id => id !== undefined)
    .map((id): [string, string] => [id, names.get(id) ?? t("Department")]).sort(byName);
  const agentChoices = [...agentNames].sort(byName);
  const goals = new Map<string, string>();
  for (const item of every) {
    if (!item.parent_id) goals.set(item.id, item.key + " · " + item.title);
    else if (item.root_id && !goals.has(item.root_id)) goals.set(item.root_id, t("Goal of {{key}}", { key: item.key }));
  }
  const goalChoices = [...goals].sort(([a], [b]) => a < b ? 1 : -1);

  // Waiting items with live jobs can appear in progress, and a goal that only
  // waits for its parts can still be working in Guild. A question or
  // approval can refer to work beyond any open list’s last loaded page.
  const more = { todo: [backlog, queued], working: [working, paused], waiting: [paused, working], you: [waits, ...open], review: [review], done: finished };
  const unread = (column: Column) => more[column].some(q => q.hasNextPage || q.isError || q.interrupted);

  function person(item: Item) {
    const agent = holder(item);
    const name = agent ? agentNames.get(agent) ?? who({ type: "agent", id: agent }) : item.assignee?.type === "department" ? undefined : who(item.assignee);
    const department = names.get(group(item) ?? "");
    return <div className="flex min-w-0 items-center gap-2">
      {agent && <Avatar small agent={{ id: agent, name: name!, kind: roster.get(agent)?.chat?.kind }} />}
      <div className="min-w-0">
        {name && <bdi className="block type-secondary-emphasis">{name}</bdi>}
        {department && <bdi className={`block ${secondary}`}>{department}</bdi>}
      </div>
    </div>;
  }

  function stuckReason(stuck: NonNullable<WaitFacts["stuck"]>) {
    if (stuck === "no_open_parts") return t("No open parts remain.");
    if (stuck === "holder_offline") return t("The agent working on this has been offline for an hour or more.");
    if (stuck === "agent_unavailable") return t("The assigned agent is unavailable.");
    if (stuck === "department_unavailable") return t("Nobody in this department can take the work.");
    if (stuck === "service_wait") return t("The service has not returned a result for over an hour.");
  }

  function explanation(fact: WaitFacts) {
    const { source, waiting_on: key, until, position, busy, stuck } = fact;
    const agent = holder(source);
    const name = agent && agentNames.get(agent);
    const part = key && name ? t("{{key}} ({{name}})", { key, name }) : key;
    if (stuck) return stuckReason(stuck);
    if (part && fact.waiting_on_stuck) return t("Waits for {{key}} · {{reason}}", { key: part, reason: stuckReason(fact.waiting_on_stuck) });
    if (until && (fact.reason === "scheduled" || fact.reason === "time")) {
      const time = workspaceDate(until);
      if (part) return fact.reason === "scheduled"
        ? t("Waits for {{part}}, which can start no earlier than {{time}}", { part, time })
        : t("Waits for {{part}}, which waits until {{time}}", { part, time });
      return fact.reason === "scheduled" ? t("Work can start no earlier than {{time}}", { time }) : t("Waits until {{time}}", { time });
    }
    if (fact.reason === "capacity" && name && busy) {
      const line = position ? t("Number {{position}} in line at {{name}}", { position, name }) : t("In line at {{name}}", { name });
      const queue = t("{{line}}, who is working on {{key}}", { line, key: busy });
      return key ? t("Waits for {{key}} · {{reason}}", { key, reason: queue }) : queue;
    }
    if (!part) return fact.reason === "answer" ? "" : reason(source, fact.offline);
    if (fact.reason === "working") return t("Waits for {{part}}, which is in progress", { part });
    if (fact.reason === "queued") return t("Waits for {{part}}, which is in the queue", { part });
    if (fact.reason === "backlog") return t("Waits for {{part}}, which has not started", { part });
    const answer = waiting(asks.get(source.id) ?? [], viewer, who, source.unknown_review);
    const why = answer || (source.service_wait ? t("Waiting for {{name}}", { name: source.service_wait.service }) : reason(source, fact.offline));
    return why ? t("Waits for {{key}} · {{reason}}", { key: part, reason: why }) : t("Waiting for {{name}}", { name: part });
  }

  function elapsed({ since, basis }: WaitFacts) {
    const seconds = Math.floor((now - Date.parse(since ?? "")) / 1000);
    if (!(seconds >= 0)) return;
    const time = duration(seconds >= 60 ? seconds - seconds % 60 : seconds);
    if (basis === "queue") return t("In the queue for at least {{time}}", { time });
    if (basis === "minimum") return t("Paused for at least {{time}}", { time });
    return time;
  }

  function entry(item: Item, column: Column) {
    const parent = item.parent_id ? items.get(item.parent_id) : undefined;
    const questions = item.closed_at ? [] : asks.get(item.id) ?? [];
    const answers = waiting(questions, viewer, who, item.unknown_review);
    const topics = [...new Set(questions.map(ask => label(ask.kind)))];
    const unfamiliar = !openStatuses.some(status => status === item.status);
    const fact = facts.get(item.id);
    const lines = !fact ? [] : [...new Set([unfamiliar && label("unknown"), explanation(fact), answers, ...(answers ? topics : [])].filter(Boolean))];
    const age = fact && elapsed(fact);
    if (fact?.basis === "ask" && age) lines.push(age);
    const action = !stopped && fact?.action;
    const control = action && repair(item, action);
    const ended = column === "done" && item.status !== "completed";
    const time = item.closed_at ?? item.updated_at;
    return <li key={item.id} className={`${card} min-w-0 space-y-2 p-3`}>
      <div className="min-w-0">
        <span className={`block ${secondary}`}>{item.key}{item.parent_id && " · " +
          (parent ? t("Part of {{key}}", { key: parent.key }) : t("Part of a goal"))}</span>
        <Link to={route} search={{ workspace: board.workspace, item: item.id, board: 1 }}
          className={`${focus} line-clamp-3 type-secondary-emphasis [overflow-wrap:anywhere] hover:text-violet-deep after:absolute after:inset-0 after:rounded-[14px]`}>
          {item.title}
        </Link>
      </div>
      {person(item)}
      {fact?.stuck && <p className="flex items-center gap-1 type-secondary-emphasis text-warning">
        <CircleAlert className="size-4" aria-hidden />{t("Stuck")}
      </p>}
      {column === "done" && <WorkTime item={item} />}
      {ended && <p className={`flex items-center gap-1.5 type-secondary ${item.status === "failed" ? "text-stop" : "text-text-tertiary"}`}>
        {item.status === "failed" ? <CircleAlert aria-hidden className="size-3.5" /> : <CircleSlash2 aria-hidden className="size-3.5" />}{label(item.status)}
      </p>}
      {column === "done" && <WorkFailure item={item} />}
      {!!lines.length && <p className={`type-secondary ${column === "you" ? "text-warning" : "text-text-secondary"}`}>{lines.join(" · ")}</p>}
      {column !== "done" && <>{!item.approval_review && <Capacity wait={item.local_wait} />}<ServiceWait job={item.service_wait} /></>}
      {age && fact?.basis !== "ask" && <p className={secondary}>{age}</p>}
      {control ? <div className="relative w-fit max-w-full">{control}</div> : action === "assign" &&
        <p className={secondary}>{t("Ask the person who started this work, a lead or an administrator to reassign it.")}</p>}
      {column === "you" && <WorkReview key={item.approval_review?.card} board={board} item={item.id}
        approval={item.approval_review} ask={myAsk(questions, viewer.member, item.unknown_review)} fromBoard />}
      {time && !age && <time dateTime={time} title={new Date(time).toLocaleString(getFormattingLocale())} className={`block ${secondary}`}>
        {column === "done" ? t("Finished {{time}}", { time: formatRelativeTime(time) }) : t("Updated {{time}}", { time: formatRelativeTime(time) })}
      </time>}
    </li>;
  }

  function lane(column: Column) {
    const { title, Icon, tone } = heading(column);
    const rows = sorted(column, lanes.get(column)!);
    const visibleRows = column === "done" ? rows.slice(0, shown) : rows;
    const next = more[column].filter(q => q.hasNextPage && !q.isError);
    const hidden = rows.length > visibleRows.length;
    const loading = more[column].some(q => q.isPending);
    let body: ReactNode = null;
    if (column === "waiting" && grouped && rows.length) {
      const labels = { people: t("Needs somebody"), stuck: t("Stuck"), work: t("Waits for other work"), time: t("Waits for a time") };
      body = waitGroups.map(group => {
        const groupRows = rows.filter(item => facts.get(item.id)?.group === group);
        return !!groupRows.length && <div key={group} className="space-y-2">
          <h3 className="px-1 type-secondary-emphasis">{labels[group]}</h3>
          <ul className="space-y-2">{groupRows.map(item => entry(item, column))}</ul>
        </div>;
      });
    } else if (rows.length) body = <ul className="space-y-2">{visibleRows.map(item => entry(item, column))}</ul>;
    else if (loading) body = <p role="status" className={`px-1 ${secondary}`}>{t("Loading…")}</p>;
    else if (column === "done" && everFinished.length) body = <p className={`px-1 ${secondary}`}>{t("Nothing finished in this time")}</p>;
    else if (!unread(column)) body = <p className={`px-1 ${secondary}`}>{t("Nothing here")}</p>;
    return <section key={column} aria-labelledby={headings + column}
      className="flex min-w-0 flex-col gap-2 rounded-[18px] bg-quiet p-2 md:w-64 md:shrink-0">
      <h2 id={headings + column} className="flex items-center gap-2 px-1 pt-1 type-section-heading">
        <Icon aria-hidden className={`size-4 ${tone}`} />{title}
        <span className={secondary}>{rows.length}{unread(column) && "+"}</span>
      </h2>
      {column === "done" && period && (period !== "date" || day) && <p className={`px-1 ${secondary}`}>
        {period === "date" ? t("Since {{date}}", { date: new Date(day + "T00:00").toLocaleDateString(getFormattingLocale()) }) : periodName(period)}
      </p>}
      {column === "waiting" && rows.length > 0 && <Button variant={grouped ? "tint" : "quiet"} aria-pressed={grouped}
        onClick={() => setGrouped(!grouped)}>{t("Group by reason")}</Button>}
      {body}
      {(hidden || (!!next.length && (column === "done" || !continued.length))) && <Button variant="quiet"
        disabled={next.some(q => q.isFetchingNextPage)}
        onClick={() => {
          if (column === "done") show(shown + doneAtFirst);
          if (!hidden) next.forEach(q => void q.fetchNextPage());
        }}>{t("Load more")}</Button>}
    </section>;
  }

  if (queries.every(q => q.isError && !q.data)) return <p role="alert" className="flex flex-wrap items-center gap-2 type-secondary">
    {problem(errors[0]!.error)}<Button variant="quiet" onClick={() => queries.forEach(retryWorkspaceRead)}>{t("Retry")}</Button>
  </p>;
  const current = chosen ?? columns.find(c => c !== "todo" && lanes.get(c)!.length && c !== "done") ?? "todo";
  return <div className="min-w-0 space-y-4">
    <div className="flex flex-wrap items-center gap-2">
      <Filter title={t("Department")} all={t("All departments")} choices={groupChoices} value={filters.department}
        change={department => setFilters({ ...filters, department })} />
      <Filter title={t("Agent")} all={t("All agents")} choices={agentChoices} value={filters.agent}
        change={agent => setFilters({ ...filters, agent })} />
      <Filter title={t("Goal")} all={t("All goals")} choices={goalChoices} value={filters.goal}
        change={next => setFilters({ ...filters, goal: next })} />
      <Button variant={filters.goals ? "tint" : "quiet"} aria-pressed={filters.goals}
        onClick={() => setFilters({ ...filters, goals: !filters.goals })}>{t("Goals only")}</Button>
      <NativeSelect aria-label={t("Finished in")} value={period} onChange={e => { setPeriod(e.target.value as Period); show(doneAtFirst); }}
        className={`assistant-ui max-w-60 truncate rounded-full border-none bg-quiet type-secondary-emphasis focus-visible:outline-solid ${focus}`}>
        {periods.map(choice => <option key={choice} value={choice}>{t("Done: {{time}}", { time: periodName(choice) })}</option>)}
      </NativeSelect>
      {period === "date" && <Input type="date" aria-label={t("Finished since")} value={day} className="assistant-ui w-auto"
        onChange={e => { setDay(e.target.value); show(doneAtFirst); }} />}
      {filtered && <Button variant="text" onClick={() => setFilters({ department: "", agent: "", goal: "", goals: false })}>{t("Clear filters")}</Button>}
    </div>
    {!!errors.length && <p role="alert" className="flex flex-wrap items-center gap-2 type-secondary">
      {t("Some work couldn’t be loaded.")}
      <Button variant="quiet" onClick={() => errors.forEach(retryWorkspaceRead)}>{t("Retry")}</Button>
    </p>}
    {!desktop && <nav aria-label={t("Columns")} className="flex gap-1 overflow-x-auto pb-1">
      {columns.map(column => <button key={column} type="button" aria-pressed={column === current} onClick={() => choose(column)}
        className={`${focus} shrink-0 rounded-full px-3 py-1.5 type-secondary-emphasis ${column === current ? "bg-lilac-soft text-violet-deep" : "bg-quiet text-muted-foreground"}`}>
        {heading(column).title} {lanes.get(column)!.length}{unread(column) && "+"}
      </button>)}
    </nav>}
    {desktop ? <div tabIndex={0} role="group" aria-label={t("Board")} className={`${focus} flex items-start gap-3 overflow-x-auto pb-3`}>
      {columns.map(lane)}
    </div> : lane(current)}
  </div>;
}
