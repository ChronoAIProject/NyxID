import { useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { ArrowRightLeft, CheckCircle2, Circle, CircleAlert, CircleDot, Clock3, FileCheck2, GitFork, Link2, MessageCircleQuestion, UserRound } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { AgentSetup } from "../workspace-agent-setup";
import type { Actor, Agent } from "@/schemas/assistant_workspaces";
import type { Named, TreeItem, WorkTree } from "@/schemas/workspace-map";
import { AssistantButton as Button } from "../ui/button";
import { Canvas, card, focus } from "./canvas";
import type { Vertex } from "./layout";
import { WorkReview } from "../workspace-reviews";
import { askedParties, awaitedParts, finishedParts, myAsk, waiting, type WaitViewer } from "./model";
import { Capacity, ServiceWait } from "../workspace-capacity";
import type { Board } from "@/hooks/use-assistant-workspaces";
import { WorkspaceMessages } from "../workspace-messages";
import { limitSummary } from "../workspace-activity/format";
import { Avatar } from "./team";

function workingAgent(item: TreeItem) {
  if (item.service_wait) return { type: "agent", id: item.service_wait.agent };
  return item.status === "working" && item.holder?.type === "agent" ? item.holder : undefined;
}

export function WorkDiagram({ pages, directory, owners, board, viewer, workspace, outline, incomplete, toolbar, actions, label, who, chat }: {
  board: Board;
  viewer: WaitViewer;
  pages: WorkTree[];
  directory: Map<string, Agent>;
  workspace: string;
  outline: boolean;
  incomplete: boolean;
  toolbar: ReactNode;
  actions: ReactNode;
  label: (code: string) => string;
  who: (a: Actor) => string;
  owners?: Map<string, string>;
  chat: (agent: Named) => ReactNode;
}) {
  const [hidden, setHidden] = useState(new Set<string>());
  const rows = pages.flatMap(page => page.items);
  const root = pages[0]?.root_id;
  const items = new Map(rows.map(i => [i.id, i]));
  const agents = new Map(pages.flatMap(p => p.agents).map(a => [a.id, a]));
  const outside = new Map(pages.flatMap(p => p.outside).map(a => [a.id, a]));
  const finished = finishedParts(rows);
  const awaited = awaitedParts(rows, id => !!agents.get(id)?.chat);
  const asked = new Map<string, ReturnType<typeof askedParties>[number]>();
  const nodes: Vertex[] = [];
  const setupFor = (actor?: Actor | null) => actor?.type === "agent" && actor.id
    ? directory.get(actor.id)?.runs_with : undefined;
  const setups = (item: TreeItem) => {
    const working = workingAgent(item);
    const assigned = item.assignee;
    return [working, assigned?.id !== working?.id ? assigned : undefined]
      .filter((a): a is Actor => a?.type === "agent");
  };
  const added = new Set<string>();
  const parents = new Set(rows.map(i => i.parent_id));
  const reviewAsk = (i: TreeItem) => myAsk(i.asks.slice(-20), viewer.member);
  const canReview = (i: TreeItem) => viewer.canRespond(i.approval_review) && !!(i.approval_review || reviewAsk(i));
  const visible = (id: string) => !hidden.has(id) || !finished.has(id);
  let missing = incomplete || items.size !== rows.length || pages.some(p => p.partial || p.left_out || p.root_id !== root);
  if (root && !items.has(root)) missing = true;
  for (const i of items.values()) {
    if (!visible(i.id)) continue;
    if (i.id !== root && !i.parent_id) missing = true;
    const parties = askedParties(i);
    const extraLines = setups(i).filter(setupFor).length + (owners?.has((workingAgent(i) ?? i.assignee)?.id ?? "") ? 1 : 0);
    nodes.push({ id: i.id, parent: i.parent_id, width: i.id === root ? 306 : 292,
      height: (i.local_wait ? 226 : 146) + (canReview(i) ? 38 : 0) + (i.service_wait ? 46 : 0) + extraLines * 22,
      awaited: awaited.has(i.id), waits: [...i.blocked_by.filter(visible), ...parties.map(p => p.id)] });
    for (const party of parties) {
      asked.set(party.id, party);
      nodes.push({ id: party.id, parent: i.id, width: 220, height: setupFor(party.to) ? 88 : 66, outside: true });
    }
    for (const id of i.blocked_by) {
      if (items.has(id) || added.has(id) || !outside.has(id)) continue;
      added.add(id);
      nodes.push({ id, parent: i.id, width: 264, height: 102, outside: true });
    }
  }
  const link = (id: string, title: ReactNode) => <Link to="/assistant/workspaces" search={{ workspace, item: id }}
    className={`${focus} block hover:text-violet-deep after:absolute after:inset-0 after:rounded-[14px]`}>{title}</Link>;
  function blockedBy(row: TreeItem) {
    return row.blocked_by.map(id => items.get(id)?.key ?? outside.get(id)?.key ?? t("Details unavailable")).join(", ");
  }
  function render(id: string) {
    const party = asked.get(id);
    if (party) {
      const name = who(party.to);
      const agent = party.to.type === "agent" && party.to.id ? agents.get(party.to.id) : undefined;
      return <article className="flex h-full items-center gap-2 rounded-[14px] border border-dashed border-ask bg-box px-3 py-2 type-secondary">
        {agent ? <Avatar agent={{ ...agent, kind: agent.chat?.kind }} small /> : <UserRound aria-hidden className="size-4 shrink-0 text-ask" />}
        <span className="min-w-0">
          <span className={`block type-secondary-emphasis text-ask ${outline ? "" : "truncate"}`} title={name}>
            {name}</span>
          <AgentSetup setup={setupFor(party.to)} />
          <span className="block truncate text-text-tertiary">{party.kinds.map(label).join(" · ")}</span>
        </span>
      </article>;
    }
    const item = items.get(id);
    if (!item) {
      const out = outside.get(id)!;
      return <article className="relative rounded-[14px] border border-dashed border-text-tertiary px-4 py-2.5 type-secondary text-text-tertiary">
        <p>{[out.key, t("Outside this plan")].filter(Boolean).join(" · ")}</p>
        <div className="type-secondary-strong text-foreground">{out.title && out.key
          ? link(id, <span className={outline ? "" : "truncate block"} title={out.title}>{out.title}</span>)
          : t("Details unavailable")}</div>
        {out.status && <p>{label(out.closed && out.status === "unknown" ? "closed" : out.status)}</p>}
      </article>;
    }
    const { assignee, holder, department_id: dept, status, handoffs } = item;
    const asks = item.asks.slice(-20);
    const omitted = (item.asks_left_out ?? 0) + item.asks.length - asks.length;
    const working = workingAgent(item);
    const workers = setups(item);
    const worker = working ?? assignee;
    const agent = worker?.type === "agent" && worker.id ? agents.get(worker.id) : undefined;
    const owner = agent && owners?.get(agent.id);
    const workerName = (actor: Actor) => owner && agent && agent.id === actor.id ? agent.name : who(actor);
    const split = parents.has(id);
    const name = [
      working && working.id !== assignee?.id && workerName(working),
      assignee ? workerName(assignee) : !working && t("Unassigned"),
    ].filter(Boolean).join(" · ");
    const by = [name, dept && dept !== assignee?.id && who({ type: "department", id: dept })].filter(Boolean).join(" · ");
    const coordinator = split && holder?.type === "agent" ? t("Coordinator · {{name}}", { name: who(holder) }) : null;
    const review = asks.some(a => a.kind === "review");
    const ask = waiting(asks, viewer, who);
    const needsAnswer = asks.some(a => a.kind === "decision");
    const blocker = item.blocked_by.length && t("Waits for {{name}}", { name: blockedBy(item) });
    const held = item.used_up_limit;
    const limit = held && limitSummary(held, who);
    const scope = held?.work_item_id && limit?.known ? items.get(held.work_item_id)?.key : undefined;
    const markers = [
      item.approval_owner && t("Waiting for {{name}}", { name: item.approval_owner }),
      item.approval_review && (viewer.canRespond(item.approval_review) ? t("Waiting for you") : t("Waiting for a person")),
      ask, needsAnswer && label("decision"), review && label("review"),
      asks.some(a => a.kind === "routing") && label("routing"),
      asks.some(a => a.kind === "question") && label("asks"), blocker, !!handoffs && t("Handoffs · {{number}}", { number: handoffs }), coordinator,
      ...item.holds.filter(h => h !== "blocked" || !blocker).map(h => h === "limit" && limit
        ? [limit.title, limit.owner, scope, limit.when].filter(Boolean).join(" · ") : label(h)),
    ].filter(Boolean).join(" · ");
    const Mark = review ? FileCheck2 : ask ? MessageCircleQuestion : blocker ? Link2 : handoffs ? ArrowRightLeft : GitFork;
    const parts = !item.local_working && status === "working" && item.waits_for_parts;
    const active = item.local_working || (status === "working" && !parts);
    const stuck = !item.local_working && (parts || item.local_wait || asks.length || status === "waiting" || item.holds.length || status === "failed");
    const Icon = status === "failed" ? CircleAlert : stuck ? Clock3 : active ? CircleDot : status === "completed" ? CheckCircle2 : Circle;
    return <article className={`${card} flex h-full flex-col justify-center gap-2 px-4 py-3`}>
      <div className="flex items-center gap-2 type-secondary">
        <span className="type-assistant-eyebrow text-text-tertiary">{item.key}</span>
        {root === id && <span className="rounded-md bg-lilac-soft px-1.5 text-violet-deep">{t("Goal")}</span>}
        <span className={`ml-auto flex min-w-0 items-center gap-1.5 ${stuck ? "text-ask" : active || status === "completed" ? "text-done" : "text-text-tertiary"}`}>
          <Icon className="size-3.5 shrink-0" /><span className="truncate">{item.local_working ? label("working") : item.holds.includes("blocked") ? label("blocked") : label(item.closed && status === "unknown" ? "closed" : parts ? "waiting" : status)}</span></span>
      </div>
      {link(id, <span className={`block type-body-strong ${outline ? "" : "truncate"}`} title={item.title}>{item.title}</span>)}
      <div className="flex min-w-0 items-center gap-1.5 type-secondary text-muted-foreground">
        {agent && <Avatar agent={{ ...agent, kind: agent.chat?.kind }} small />}
        <span className="min-w-0"><span className={outline ? "block" : "block truncate"} title={by}>{by}</span>
          {owner && <bdi className="block truncate" title={owner}>{owner}</bdi>}
        </span>
        <span className="relative ml-auto flex shrink-0 items-center">
          <WorkspaceMessages compact board={board} item={item} who={who} />
          {agent && chat(agent)}
        </span>
      </div>
      {workers.some(setupFor) && <div className="relative -mt-2 min-w-0">
        {workers.map(a => <AgentSetup key={a.id} setup={setupFor(a)} name={workers.length > 1 ? workerName(a) : undefined} />)}
      </div>}
      {markers && <div className="flex min-w-0 items-center gap-1.5 border-t border-line pt-1.5 type-secondary text-text-tertiary">
        <Mark className="size-3.5 shrink-0" /><span className={outline ? "" : "truncate"} title={markers}>{markers}</span>
        {omitted > 0 && <span className="shrink-0">{omitted === 1 ? t("1 more question") : t("{{number}} more questions", { number: omitted })}</span>}
      </div>}
      <ServiceWait job={item.service_wait} />
      {!item.approval_review && <Capacity wait={item.local_wait} />}
      {canReview(item) && <WorkReview key={item.approval_review?.card} board={board} item={id}
        approval={item.approval_review} ask={reviewAsk(item)} />}
      {outline && item.parent_id && <p className="type-secondary text-text-tertiary">
        {t("Part of {{key}}", { key: items.get(item.parent_id)?.key ?? t("Details unavailable") })}</p>}
    </article>;
  }
  return <>
    <Canvas nodes={nodes} outline={outline} incomplete={missing} toolbar={toolbar} render={node => render(node.id)}
      actions={<>{(hidden.size > 0 || finished.size > 0) &&
        <Button variant="text" onClick={() => setHidden(hidden.size ? new Set() : finished)}>
          {hidden.size ? t("Show finished parts") : t("Hide finished parts")}
        </Button>}{actions}</>} />
    {!rows.length && !missing && <p className="p-6 text-center type-secondary">{t("No work to show yet.")}</p>}
    {!outline && !!rows.length && <div className="flex justify-center gap-6 border-t border-line bg-slab p-4 type-secondary text-muted-foreground">
      {[t("Split into"), t("Waits for")].map((title, i) => <span key={title} className="flex items-center gap-2">
        <svg width="40" height="12" aria-hidden className={i ? "text-ask" : ""}><path d="M1 6H36" stroke="currentColor" strokeWidth="1.5" strokeDasharray={i ? "5 4" : undefined} /><path d="M32 2L37 6L32 10" stroke="currentColor" strokeWidth="1.5" fill="none" /></svg>{title}</span>)}
    </div>}
  </>;
}
