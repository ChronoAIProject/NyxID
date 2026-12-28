import { useState, type ReactNode } from "react";
import { Building2, ChevronDown, ChevronRight, Circle, CircleDot, Clock3, Folder, Link2, PauseCircle, Unplug } from "lucide-react";
import { AgentAvatar } from "../nyxbot-agent-avatar";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AssistantButton as Button } from "../ui/button";
import type { Item, LocalWait } from "@/schemas/assistant_workspaces";
import { Capacity, ServiceWait } from "../workspace-capacity";
import { Canvas, card, focus } from "./canvas";
import type { Vertex } from "./layout";

type Activity = { text: string; tone: "working" | "waiting" | "idle" | "paused" | "offline" };
export type TeamAgent = {
  id: string;
  name: string;
  role: string;
  kind?: "specialist" | "nyxbot";
  activity?: Activity;
  wait?: LocalWait;
  job?: Item["service_wait"];
  task?: string;
};
export type TeamData = {
  name: string;
  coordinator?: string | null;
  agents: TeamAgent[];
  departments: { id: string; name: string; lead?: string | null; person?: boolean; unknown_leader?: boolean; agents: string[] }[];
};
type Props = {
  data: TeamData;
  outline: boolean;
  toolbar?: ReactNode;
  actions?: ReactNode;
  owners?: Map<string, string>;
  compactAgent?: (agent: TeamAgent, badge?: string, also?: string) => ReactNode;
  incomplete?: boolean;
  empty?: ReactNode;
  action?: (id: string) => ReactNode;
  open?: (id: string, title: ReactNode) => ReactNode;
  task?: (id: string, title: ReactNode) => ReactNode;
};

export function Avatar({ agent, small }: { agent: Pick<TeamAgent, "name" | "id" | "kind">; small?: boolean }) {
  return <AgentAvatar size={small ? "md" : "lg"} agent={{ ...agent, kind: agent.kind ?? "specialist" }}
    className="whitespace-nowrap border-violet-deep/15! bg-lilac-soft! text-violet-deep!" />;
}

// The diagram also accepts local plan references. It knows nothing about
// workspace requests, account identity, or which destinations can be opened.
export function TeamDiagram({ data, owners, outline, actions, toolbar, incomplete, empty, action, open, task, compactAgent }: Props) {
  const { departments, coordinator } = data;
  const [chosen, setFolded] = useState<Set<string>>();
  const folded = chosen ?? new Set(outline && !compactAgent ? departments.slice(1).map(d => d.id) : []);
  const agents = new Map(data.agents.map(a => [a.id, a]));
  const memberships = new Map<string, typeof departments>();
  const groups = departments.map(d => {
    const ids = new Set(d.agents);
    if (d.lead) ids.add(d.lead);
    for (const id of ids) {
      const list = memberships.get(id) ?? [];
      list.push(d);
      memberships.set(id, list);
    }
    return { ...d, ids: [...ids] };
  });
  const other = data.agents.filter(a => !memberships.has(a.id) && coordinator !== a.id);
  const nodes: Vertex[] = [];
  const cards = new Map<string, ReactNode>();
  const add = (node: Vertex, content: ReactNode) => {
    nodes.push(node);
    cards.set(node.id, content);
  };
  function agentCard(agent: TeamAgent, badge?: string, also?: string, chief = false) {
    if (compactAgent) return compactAgent(agent, badge, also);
    const { id, name, role, activity } = agent;
    const title = <span title={name} className={outline ? "block type-body-strong" : "block truncate type-body-strong"}>{name}</span>;
    const job = agent.task && <span title={agent.task} className={`block type-secondary text-muted-foreground ${outline ? "" : "truncate"}`}>{agent.task}</span>;
    const info = <>
      {job && (task?.(id, job) ?? job)}
      <div className="flex min-w-0 items-center justify-between gap-1">
        {activity && <Status activity={activity} />}{!chief && !outline && action?.(id)}
      </div>
    </>;
    return <article className={`${card} flex h-full min-w-0 flex-col justify-center gap-1.5 px-3.5 py-2.5`}>
      <div className="flex min-w-0 items-center gap-2.5">
        <Avatar agent={agent} />
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            {open?.(id, title) ?? title}
            {badge && <span className="shrink-0 rounded-md bg-lilac-soft px-1.5 type-group-label text-violet-deep">{badge}</span>}
          </div>
          {owners?.has(id) && <bdi className="block truncate type-secondary text-muted-foreground" title={owners.get(id)}>{owners.get(id)}</bdi>}
          {chief && !outline ? info : role && <div title={role} className={`type-secondary text-text-tertiary ${outline ? "" : "truncate"}`}>{role}</div>}
        </div>
        {(chief || outline) && action?.(id)}
      </div>
      {(!chief || outline) && <div className={outline ? "pl-10" : ""}>{info}</div>}
      <ServiceWait job={agent.job} />
      <Capacity wait={agent.wait} />
      {also && <div className="flex items-center gap-1.5 border-t border-line pt-1.5 type-secondary text-text-tertiary">
        <Link2 className="size-3.5 shrink-0" /><span title={also} className={outline ? "" : "truncate"}>{t("Also in {{name}}", { name: also })}</span>
      </div>}
    </article>;
  }
  let missing = !!incomplete;
  const root = outline ? undefined : "workspace";
  if (root) add({ id: root, width: compactAgent ? 224 : 282, height: compactAgent ? 42 : 64 },
    <div className={`${card} flex h-full items-center justify-center gap-3 px-4`}>
      <Building2 className="size-5 shrink-0 text-text-tertiary" /><div className="min-w-0"><div title={data.name} className="truncate type-body-strong">{data.name}</div>
        {!compactAgent && <p className="type-secondary text-text-tertiary">{t("Departments")} · {groups.length}<span className="ml-3">{t("Agents")} · {agents.size}{missing && "+"}</span></p>}</div>
    </div>);
  if (coordinator) {
    const agent = agents.get(coordinator);
    if (!agent) missing = true;
    add({ id: "coordinator", width: 416, height: compactAgent ? 68 : (agent?.wait ? 162 : 94) + (agent?.job ? 46 : 0) + (owners?.has(coordinator) ? 22 : 0), parent: root },
      agent ? agentCard(agent, t("Coordinator"), undefined, true)
        : <p className={`${card} p-4 text-center type-secondary`}>{t("Coordinator details unavailable")}</p>);
  }
  for (const d of groups) {
    const closed = folded.has(d.id);
    const parent = "dept/" + d.id;
    const leadLabel = d.lead ? undefined : d.unknown_leader ? t("Lead · Someone else") : t("No leader");
    add({ id: parent, parent: coordinator ? "coordinator" : root, width: 224, height: leadLabel ? 66 : compactAgent ? 38 : 46 },
      <button type="button" aria-expanded={!closed} className={`assistant-ui ${focus} flex h-full w-full cursor-pointer items-center gap-2.5 text-left ${outline ? "border-t border-line py-3" : card + " px-4"}`}
        onClick={() => {
          const next = new Set(folded);
          if (closed) next.delete(d.id); else next.add(d.id);
          setFolded(next);
        }}>
        <Folder className="size-4 shrink-0 text-text-tertiary" />
        <span className="min-w-0"><span className="block truncate type-body-strong" title={d.name}>{d.name}</span>
          {leadLabel && <span className="block type-secondary text-text-tertiary">{leadLabel}</span>}</span>
        <span className="rounded-md bg-quiet px-1.5 type-secondary text-muted-foreground">{d.ids.length}{incomplete && "+"}</span>
        {closed ? <ChevronRight className="ml-auto size-4 shrink-0" /> : <ChevronDown className="ml-auto size-4 shrink-0" />}
      </button>);
    for (const id of d.ids) {
      const agent = agents.get(id);
      if (!agent) { missing = true; continue; }
      const lead = id === d.lead;
      const also = memberships.get(id)?.filter(group => group.id !== d.id).map(group => group.name).join(", ");
      add({ id: parent + "/" + id, parent: lead || !d.lead ? parent : parent + "/" + d.lead,
        width: compactAgent ? 334 : lead ? 270 : 222, height: compactAgent ? (also ? 90 : 68) : (also ? 154 : 122) + (agent.wait ? 100 : 0) + (agent.job ? 46 : 0) + (owners?.has(id) ? 22 : 0) },
      agentCard(agent, lead ? t("Lead") : undefined, also));
    }
  }
  const collapsed = new Set([...folded].map(id => "dept/" + id));
  return <>
    <Canvas team embedded={!!compactAgent} outline={outline} nodes={nodes} folded={collapsed} toolbar={toolbar} incomplete={missing}
      actions={<>{(outline || departments.length > 3) && departments.length > 0 && <Button variant="text" onClick={() => setFolded(
        folded.size === departments.length ? new Set() : new Set(departments.map(d => d.id)))}>
        {folded.size === departments.length ? t("Expand all") : t("Collapse all")}</Button>}{actions}</>}
      render={box => cards.get(box.id)} />
    {!departments.length && empty}
    {!!other.length && <section className={compactAgent ? "flex flex-wrap items-center gap-2 p-3" : "flex flex-wrap items-center gap-3 border-t border-line py-4 md:gap-6 md:bg-slab md:px-6"}>
      <h3 className="type-secondary-emphasis text-text-tertiary">{t("No department")}</h3>
      {other.map(a => outline || a.task || a.wait || a.job || owners?.has(a.id) || !departments.length
        ? <div key={a.id} className={compactAgent ? "w-full" : "w-full md:w-60"}>{agentCard(a)}</div>
        : <div key={a.id} className="flex min-w-0 items-center gap-2 type-secondary-emphasis">
          <Avatar agent={a} small /><span className="truncate" title={a.role}>{a.name}{a.role && <span className="text-text-tertiary"> · {a.role}</span>}</span>
          {a.activity && <Status activity={a.activity} />}{action?.(a.id)}
        </div>)}
    </section>}
  </>;
}

function Status({ activity }: { activity: Activity }) {
  const { tone, text } = activity;
  const Icon = { working: CircleDot, waiting: Clock3, idle: Circle, paused: PauseCircle, offline: Unplug }[tone];
  return <span className={`flex min-w-0 items-center gap-1 type-secondary ${tone === "working" ? "text-done" : tone === "waiting" ? "text-ask" : "text-text-tertiary"}`}>
    <Icon className="size-3.5 shrink-0" /><span className="truncate" title={text}>{text}</span>
  </span>;
}
