import { useId, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, Circle, CircleDot, Clock3, Folder, Link2, Monitor, PauseCircle, Unplug, UserRound } from "lucide-react";
import { AgentSetup } from "../workspace-agent-setup";
import { AgentAvatar } from "../nyxbot-agent-avatar";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton as Button } from "../ui/button";
import type { Agent, Item, LocalWait } from "@/schemas/assistant_workspaces";
import { Capacity, ServiceWait } from "../workspace-capacity";
import { MapViewport, card, focus } from "./canvas";
import { departmentTree, type Branch } from "@/lib/assistant/department-tree";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";

type Activity = { text: string; tone: "working" | "waiting" | "idle" | "paused" | "offline" };
export type TeamAgent = {
  id: string;
  name: string;
  role: string;
  computer?: string;
  runsWith?: Agent["runs_with"];
  product?: string;
  kind?: "specialist" | "nyxbot";
  activity?: Activity;
  request?: string;
  wait?: LocalWait;
  job?: Item["service_wait"];
  task?: string;
};
export type PersonRequest = { item?: string; key?: string; text: string; ask?: string; card?: string };
export type TeamData = {
  name: string;
  coordinator?: string | null;
  agents: TeamAgent[];
  requests?: PersonRequest[];
  departments: {
    id: string; name: string; lead?: string | null; person?: boolean; unknown_leader?: boolean;
    agents: string[]; requests?: PersonRequest[];
  }[];
};
type Props = {
  data: TeamData;
  outline: boolean;
  showControls?: boolean;
  toolbar?: ReactNode;
  actions?: ReactNode;
  owners?: Map<string, string>;
  stats?: (id: string) => ReactNode;
  compactAgent?: (agent: TeamAgent, badge?: string, also?: string) => ReactNode;
  incomplete?: boolean;
  empty?: ReactNode;
  action?: (id: string) => ReactNode;
  open?: (id: string, title: ReactNode) => ReactNode;
  task?: (id: string, title: ReactNode) => ReactNode;
  requestLink?: (request: PersonRequest, title: ReactNode) => ReactNode;
};

export function Avatar({ agent, small }: { agent: Pick<TeamAgent, "name" | "id" | "kind">; small?: boolean }) {
  return <AgentAvatar size={small ? "md" : "lg"} agent={{ ...agent, kind: agent.kind ?? "specialist" }}
    className="whitespace-nowrap border-violet-deep/15! bg-lilac-soft! text-violet-deep!" />;
}

// The diagram also accepts local plan references. It knows nothing about
// workspace requests, account identity, or which destinations can be opened.
export function TeamDiagram({ data, owners, stats, outline, actions, toolbar, showControls, incomplete, empty, action, open, task, requestLink, compactAgent }: Props) {
  const { departments, coordinator } = data;
  const agents = new Map(data.agents.map(a => [a.id, a]));
  const { roots, memberships } = departmentTree(departments, new Set(agents.keys()));
  const other = data.agents.filter(a => !memberships.has(a.id) && coordinator !== a.id);
  const [chosen, setFolded] = useState<Set<string>>();
  const folded = chosen ?? new Set(outline && !compactAgent ? roots.slice(1).map(r => r.department.id) : []);
  const collapsed = departments.every(d => folded.has(d.id));
  const missing = incomplete || !!(coordinator && !agents.has(coordinator)) ||
    [...memberships.keys()].some(id => !agents.has(id));

  function personRequests(requests?: PersonRequest[]) {
    if (!requests?.length) return null;
    const links = requests.map(request => {
      const { item, key, text, ask, card } = request;
      const title = <span className="flex items-start gap-1.5 type-secondary-emphasis text-ask">
        <UserRound aria-hidden className="mt-0.5 size-3.5 shrink-0" />
        <span className="min-w-0 [overflow-wrap:anywhere]"><span>{text}</span>{key && <> · {key}</>}</span>
      </span>;
      return <div key={ask ?? card ?? item}>{requestLink?.(request, title) ?? title}</div>;
    });
    return <>{links[0]}{links.length > 1 && <details>
      <summary className={`cursor-pointer type-secondary text-ask ${focus}`}>{t("and {{value1}} more", { value1: links.length - 1 })}</summary>
      {links.slice(1)}
    </details>}</>;
  }

  function agentRow(agent: TeamAgent, badge?: string, { also, sharedComputer, requests }: {
    also?: string; sharedComputer?: boolean; requests?: PersonRequest[];
  } = {}) {
    if (compactAgent) return compactAgent(agent, badge, also);
    const { id, name, role, activity } = agent;
    const title = <span title={name} className="block truncate type-assistant-row-title">{name}</span>;
    const job = agent.task && <span title={agent.task} className={`block type-secondary text-muted-foreground ${outline ? "" : "truncate"}`}>{agent.task}</span>;
    return <article className="min-w-0 px-3 py-2">
      <div className="flex min-w-0 items-center gap-2">
        <Avatar agent={agent} small />
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            {open?.(id, title) ?? title}
            {badge && <span className="shrink-0 rounded-md bg-lilac-soft px-1.5 type-group-label text-violet-deep">{badge}</span>}
          </div>
          {owners?.has(id) && <bdi className="block truncate type-secondary text-muted-foreground" title={owners.get(id)}>{owners.get(id)}</bdi>}
        </div>
        {!requests?.length && activity?.tone === "idle" && <Status activity={activity} />}
        {action?.(id)}
      </div>
      <div className="min-w-0 pl-8">
        {role && <Tooltip>
          <TooltipTrigger asChild><span tabIndex={0} className={`block truncate type-secondary text-text-secondary ${focus}`}>{role}</span></TooltipTrigger>
          <TooltipContent className="max-w-[min(22rem,85vw)] [overflow-wrap:anywhere]">{role}</TooltipContent>
        </Tooltip>}
        {agent.computer && !sharedComputer && <Computer name={agent.computer} />}
        {agent.product && <span className="block type-secondary text-text-tertiary">{agent.product}</span>}
        <AgentSetup setup={agent.runsWith} />
        {personRequests(requests)}
        {job && (task?.(id, job) ?? job)}
        {activity && activity.tone !== "idle" && <Status activity={activity} />}
        {agent.request && <Status activity={{ text: agent.request, tone: "waiting" }} />}
        <ServiceWait job={agent.job} />
        <Capacity wait={agent.wait} />
        {stats?.(id)}
        {also && <div className="flex items-center gap-1.5 type-secondary text-text-tertiary">
          <Link2 className="size-3.5 shrink-0" /><span>{t("Also in {{name}}", { name: also })}</span>
        </div>}
      </div>
    </article>;
  }

  type Group = Branch<TeamData["departments"][number]>;
  // Folded descendants and members drawn under another lead still count
  // when deciding whether a single computer describes the whole branch.
  const summaries = new Map<Group, { count: number; computer?: string; needsPerson: boolean }>();
  function summarize(group: Group) {
    const ids = new Set(group.rows.map(row => row.id));
    const labels = new Set(group.department.agents.map(id => agents.get(id)?.computer));
    for (const child of group.children) {
      for (const id of summarize(child)) ids.add(id);
      labels.add(summaries.get(child)?.computer);
    }
    for (const row of group.rows) labels.add(agents.get(row.id)?.computer);
    const needsPerson = !!group.department.requests?.length || group.children.some(child => summaries.get(child)?.needsPerson);
    summaries.set(group, { count: ids.size, needsPerson, computer: !missing && labels.size === 1 ? labels.values().next().value : undefined });
    return ids;
  }
  roots.forEach(summarize);

  const descriptionId = useId();
  function branch(group: Group, depth: number, parent?: string, inherited = false): ReactNode {
    const { department: d, label, children, rows } = group;
    const { count, computer, needsPerson } = summaries.get(group)!;
    const closed = folded.has(d.id);
    const leadLabel = d.lead ? undefined : d.unknown_leader ? t("Lead · Someone else") : t("No leader");
    const belongsTo = !outline && parent ? descriptionId + d.id : undefined;
    const descendants = !closed && children.map((child, i) => {
      const next = branch(child, depth + 1, d.name, !!computer);
      if (outline) return next;
      // Each rail starts at the previous box or subtree. The last one ends
      // level with the child heading, even when a sibling changes height.
      const last = i === children.length - 1;
      // Below four levels a small step keeps long chains readable.
      const deep = depth >= 4;
      return <li key={child.department.id} className={`relative pt-3 ${deep ? "pl-1.5" : "pl-6"}`}>
        <span aria-hidden className={`pointer-events-none absolute top-0 border-l-2 border-line-strong ${deep ? "left-0 w-1.5" : "left-3 w-3"} ${last ? "h-8 rounded-bl-lg border-b-2" : "h-full"}`}>
          {!last && <span className="absolute right-0 top-8 w-full border-t-2 border-line-strong" />}
        </span>
        {next}
      </li>;
    });
    const box = <section key={d.id} aria-label={d.name} aria-describedby={belongsTo} className={depth && outline
      ? `min-w-0 border-t border-line ${depth <= 4 ? "ml-3 border-l" : ""}`
      : `${card} min-w-0`}>
      {belongsTo && <span id={belongsTo} className="sr-only">{t("Part of {{key}}", { key: parent })}</span>}
      <button type="button" aria-expanded={!closed} aria-describedby={belongsTo}
        className="assistant-ui flex min-h-10 w-full cursor-pointer items-center gap-2 rounded-[10px] px-3 py-2 text-left hover:bg-overlay focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
        onClick={() => {
          const next = new Set(folded);
          if (closed) next.delete(d.id); else next.add(d.id);
          setFolded(next);
        }}>
        <Folder className="size-4 shrink-0 text-text-tertiary" />
        <span className="min-w-0">
          <span className={`block ${depth ? "type-body-strong" : "type-assistant-row-title"}`} title={d.name}>
            {label === d.name ? label : <><span aria-hidden>{label}</span><span className="sr-only">{d.name}</span></>}
          </span>
          {leadLabel && <span className="block type-secondary text-text-tertiary">{leadLabel}</span>}
          {(closed ? needsPerson : !!d.requests?.length) && <span className="flex items-center gap-1 type-secondary-emphasis text-ask">
            <UserRound aria-hidden className="size-3.5 shrink-0" />{t("Needs a person")}
          </span>}
        </span>
        <span className="type-secondary tabular-nums text-text-tertiary">{count}</span>
        {closed ? <ChevronRight className="ml-auto size-4 shrink-0" /> : <ChevronDown className="ml-auto size-4 shrink-0" />}
      </button>
      {stats && <div className="-mt-1 px-3 pb-2 pl-9 empty:hidden">{stats(d.id)}</div>}
      {computer && !inherited && <div className="-mt-1 px-3 pb-2 pl-9"><Computer name={computer} /></div>}
      {!closed && <>
        <div className={outline ? "space-y-1" : "grid grid-cols-[repeat(auto-fit,minmax(min(100%,260px),1fr))]"}>
          {rows.map(({ id, also }) => {
            const agent = agents.get(id);
            return agent && <div key={id} className="min-w-0 border-t border-line">
              {agentRow(agent, id === d.lead ? t("Lead") : undefined, {
                also, sharedComputer: !!computer, requests: id === d.lead ? d.requests : undefined,
              })}
            </div>;
          })}
        </div>
        {outline && descendants}
      </>}
    </section>;
    if (outline) return box;
    return <>{box}{!closed && children.length > 0 && <ul>{descendants}</ul>}</>;
  }

  const chief = coordinator && agents.get(coordinator);
  return <TooltipProvider>
    <MapViewport outline={outline} showControls={showControls} columns={roots.length} toolbar={toolbar} incomplete={missing}
      actions={<>{(outline || departments.length > 3) && departments.length > 0 && <Button variant="text" onClick={() => setFolded(
        collapsed ? new Set() : new Set(departments.map(d => d.id)))}>
        {collapsed ? t("Expand all") : t("Collapse all")}</Button>}{actions}</>}>
      {across => <div className={outline ? "space-y-3 py-3 md:px-4" : "p-4"}>
        {!outline && <div className="mb-2 text-center type-secondary text-text-tertiary">
          {t("Departments")} · {departments.length}<span className="ml-3">{t("Agents")} · {agents.size}{missing && "+"}</span>
        </div>}
        {(coordinator || !!data.requests?.length) && <div className={`mx-auto max-w-[416px] ${compactAgent ? "" : card}`}>
          {chief ? agentRow(chief, t("Coordinator"), { requests: data.requests }) : <div className="p-4">
            {coordinator && <p className="text-center type-secondary">{t("Coordinator details unavailable")}</p>}
            {personRequests(data.requests)}
          </div>}
        </div>}
        {!!roots.length && <>
          {!outline && <div aria-hidden className="mx-auto h-4 w-px bg-line-strong" />}
          <div className={outline ? "space-y-3" : "relative grid items-start gap-3"}
            style={{ gridTemplateColumns: `repeat(${across}, minmax(0, 1fr))` }}>
            {roots.map((root, index) => <div key={root.department.id} className="relative min-w-0">
              {!outline && index < across && <div aria-hidden className="relative h-4">
                <div className="mx-auto h-full w-px bg-line-strong" />
                <div className="absolute top-0 border-t border-line-strong"
                  style={{ left: index === 0 ? "50%" : -6, right: index === across - 1 ? "50%" : -6 }} />
              </div>}
              {branch(root, 0)}
            </div>)}
          </div>
        </>}
        {!departments.length && empty}
        {!!other.length && <section className="mt-4 space-y-2">
          <h3 className="type-secondary-emphasis text-text-tertiary">{t("No department")}</h3>
          <div className={outline ? "space-y-2" : "grid grid-cols-[repeat(auto-fit,minmax(min(100%,260px),1fr))] gap-3"}>
            {other.map(a => <div key={a.id} className={compactAgent ? "" : card}>{agentRow(a)}</div>)}
          </div>
        </section>}
      </div>}
    </MapViewport>
  </TooltipProvider>;
}

function Computer({ name }: { name: string }) {
  return <span className="flex min-w-0 items-center gap-1.5 type-secondary text-text-tertiary">
    <Monitor aria-label={t("Computer")} className="size-3.5 shrink-0" /><bdi className="truncate" title={name}>{name}</bdi>
  </span>;
}

function Status({ activity }: { activity: Activity }) {
  const { tone, text } = activity;
  const Icon = { working: CircleDot, waiting: Clock3, idle: Circle, paused: PauseCircle, offline: Unplug }[tone];
  return <span className={`flex min-w-0 items-start gap-1 type-secondary ${tone === "working" ? "text-done" : tone === "waiting" ? "text-ask" : "text-text-tertiary"}`}>
    <Icon className="mt-0.5 size-3.5 shrink-0" /><span className="min-w-0 [overflow-wrap:anywhere]">{text}</span>
  </span>;
}
