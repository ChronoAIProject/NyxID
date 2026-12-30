import { workspaceLabels } from "@/lib/assistant/workspace-labels";
import { useState } from "react";
import { Link } from "@tanstack/react-router";
import {
  ArrowRightLeft, ChevronRight, CircleAlert, CircleCheck, CircleDot, Clock3, Gauge,
  MessageCircleQuestion, MessageCircleReply, Plus, ShieldCheck,
} from "lucide-react";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceSnapshot } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import type { Actor } from "@/schemas/assistant_workspaces";
import { history, type Entry } from "@/schemas/workspace-activity";
import { type Context, Feedback, More } from "./common";
import { Capacity } from "../workspace-capacity";
import { AgentSetup } from "../workspace-agent-setup";
import { WorkspaceAgentChat } from "../workspace-chat";
import { WorkspaceMessages } from "../workspace-messages";
import { LimitHold } from "./room";
import { Costs } from "./costs";
import { FinishedTasks } from "./finished-tasks";

function categories() {
  return new Map([
    ["created", t("Created")], ["assigned", t("Assigned")], ["started", t("Started")],
    ["message", t("Messages")], ["asked", t("Asked")], ["answered", t("Answered")], ["handed_off", t("Handed off")],
    ["waiting", t("Waiting")], ["finished", t("Finished")], ["failed", t("Failed")],
    ["limit", t("Limit reached")], ["access", t("Access changed")],
  ]);
}

function description(e: Entry, target: string) {
  switch (e.kind) {
    case "created":
      if (!e.item) return target ? t("Created the {{name}} department", { name: target }) : t("Created the workspace");
      return target ? t("Created work for {{name}}", { name: target }) : t("Created a work item");
    case "assigned": return target ? t("Assigned work to {{name}}", { name: target }) : t("Removed the assignment");
    case "started": return t("Started work");
    case "asked": return target ? t("Asked {{name}} for a response", { name: target }) : t("Asked a question");
    case "message": return target ? t("Sent a message to {{name}}", { name: target }) : t("Sent a message to the worker");
    case "answered": return t("Answered a request");
    case "handed_off": return target ? t("Handed work to {{name}}", { name: target }) : t("Handed off work");
    case "waiting": return t("Work is waiting");
    case "finished": return t("Work finished");
    case "failed": return t("Work failed");
    case "limit": return target ? t("Limit reached in {{name}}", { name: target }) : t("Limit reached");
    case "access": return target ? t("Changed access for {{name}}", { name: target }) : t("Workspace access changed");
    default: return t("Workspace updated");
  }
}

const glyphs: Record<string, typeof Plus> = {
  created: Plus, assigned: ArrowRightLeft, started: CircleDot,
  message: MessageCircleReply, asked: MessageCircleQuestion, answered: MessageCircleReply, handed_off: ArrowRightLeft,
  waiting: Clock3, finished: CircleCheck, failed: CircleAlert, limit: Gauge, access: ShieldCheck,
};

function Icon({ kind }: { kind: string }) {
  const Glyph = Object.hasOwn(glyphs, kind) ? glyphs[kind]! : CircleDot;
  const tone = kind === "finished" ? "text-success" : kind === "failed" ? "text-stop" :
    ["asked", "waiting", "limit"].includes(kind) ? "text-warning" : "text-text-tertiary";
  return <Glyph className={`size-4 shrink-0 ${tone}`} aria-hidden />;
}

function Filter({ title, choices, value, change }: {
  title: string; choices: Map<string, string>; value?: string; change: (next: string) => void;
}) {
  return <NativeSelect aria-label={title} className="assistant-ui max-w-52 truncate rounded-full border-none bg-quiet type-secondary-emphasis"
    value={value ?? ""} onChange={e => change(e.target.value)}>
    <option value="">{title}</option>
    {value && !choices.has(value) && <option value={value}>{t("Selected filter")}</option>}
    {Array.from(choices, ([id, name]) => <option key={id} value={id}>{name}</option>)}
  </NativeSelect>;
}

export default function WorkspaceActivity(ctx: Context) {
  const { board, agents, members, departments, me, work, problem } = ctx;
  const [filters, set] = useState<{ agent?: string; root?: string; kind?: string }>({});
  const query = useWorkspaceSnapshot({ ...board, view: "activity", filters }, history);
  const rows = query.isSuccess ? query.data.pages.flatMap(page => page.items) : [];
  const latest = new Set<string>();
  const visible = new Set(rows.map(e => e.item?.id));
  const waiting = work.rows.filter(w => !ctx.workspace.stopped && ctx.workspace.state === "active" && (w.holds.includes("limit") || (w.local_wait && !visible.has(w.id)))
    && (!filters.agent || filters.agent === w.assignee?.id)
    && (!filters.root || filters.root === (w.root_id ?? w.id))
    && (!filters.kind || filters.kind === "waiting" || (filters.kind === "limit" && w.holds.includes("limit"))));
  const { names: workers, lines, people } = workspaceLabels(agents.rows, members.rows, me, ctx.organization);
  const directory = new Map(agents.rows.map(a => [a.id, a]));
  const groups = new Map(departments.rows.map(d => [d.id, d.name]));
  function name(ref?: Actor | null, object = false) {
    if (!ref?.id) return "";
    if (ref.type === "member") {
      if (ref.id === me) return object ? t("you") : t("You");
      return people.get(ref.id) || t("A person");
    }
    return ref.type === "agent" ? workers.get(ref.id) || t("An agent") : groups.get(ref.id) || t("Department");
  }
  const goals = new Map(work.rows.filter(w => !w.parent_id).map(w => [w.id, w.key + " · " + w.title]));
  const lookups = [
    [agents, t("Load more agents")], [work, t("Load more work items")],
    [members, t("Load more names")], [departments, t("Load more departments")],
  ] as const;
  const time = new Intl.DateTimeFormat(getFormattingLocale(), { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  return <>
    <Costs {...ctx} />
    <FinishedTasks board={board} owners={lines} problem={problem}
      fallbackName={(by, id) => by === "agent" ? directory.get(id)?.name || t("Agent") : groups.get(id) || t("Department")} />
    <section aria-labelledby="workspace-events" className="space-y-3 pb-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="scroll-mt-16 type-section-heading" tabIndex={-1} id="workspace-events">{t("Events")}</h2>
        <div className="flex min-w-0 flex-wrap gap-2">
          <Filter title={t("All agents")} choices={workers} value={filters.agent} change={agent => set({ ...filters, agent })} />
          <Filter title={t("All goals")} choices={goals} value={filters.root} change={root => set({ ...filters, root })} />
          <Filter title={t("All events")} choices={categories()} value={filters.kind} change={kind => set({ ...filters, kind })} />
        </div>
      </div>
      {lookups.map(([list, label]) => list.hasNextPage || list.isError ? <div key={label}>
        <Feedback query={list} problem={problem} /><More query={list} label={label} />
      </div> : null)}
      <Feedback query={query} problem={problem} />
      {query.isSuccess && waiting.length > 0 && <section className="space-y-2">
        <h3 className="type-secondary-emphasis text-text-secondary">{t("Waiting")}</h3>
        {waiting.map(w => <div key={w.id}>
          <Link className="block type-body hover:bg-overlay focus-visible:outline-2 focus-visible:outline-violet-deep"
            to="/assistant/workspaces" search={{ workspace: board.workspace, item: w.id }}>
            {w.key} · {w.title}<Capacity wait={w.local_wait} />
          </Link>
          {w.holds.includes("limit") && <LimitHold board={board} item={w} who={name} unit={ctx.workspace.spend_unit} settings={ctx.settings} />}
        </div>)}
      </section>}
      {query.isSuccess && !rows.length && !waiting.length && <p role="status" className="type-secondary text-muted-foreground">
        {query.hasNextPage ? t("No matches on these pages. Try older events.") : t("No matching events.")}
      </p>}
      <ol className="divide-y divide-hairline">
        {rows.map(e => {
          const id = e.actor?.type === "agent" ? e.actor.id ?? "" : "";
          const actor = directory.get(id)?.name ?? name(e.actor);
          const target = e.target?.type === "agent" && e.target.id !== id ? e.target.id : undefined;
          const both = !!id && !!target;
          const current = e.item && !latest.has(e.item.id);
          if (e.item) latest.add(e.item.id);
          const body = <>
            <time dateTime={e.time} className="type-secondary tabular-nums text-muted-foreground sm:w-36 sm:shrink-0"
              title={new Date(e.time).toLocaleString(getFormattingLocale())}>{time.format(new Date(e.time))}</time>
            <span className="flex min-w-0 flex-1 items-start gap-3">
              <span className="pt-0.5"><Icon kind={e.kind} /></span>
              <span className="min-w-0 [overflow-wrap:anywhere]">{actor && <><strong className="font-semibold">{actor}</strong> · </>}{description(e, name(e.target, true))}
                {lines.has(id) && <bdi className="block type-secondary text-muted-foreground">{lines.get(id)}</bdi>}
                {id && <AgentSetup setup={directory.get(id)?.runs_with} name={both ? name(e.actor) : undefined} />}
                {target && <AgentSetup setup={directory.get(target)?.runs_with} name={both ? name(e.target) : undefined} />}
                {current && <Capacity wait={e.local_wait} />}</span>
            </span>
            {e.item && <span className="flex min-w-0 items-center justify-between gap-2 pl-7 type-secondary text-muted-foreground sm:max-w-[35%] sm:pl-0 sm:text-right">
              <span>{e.item.key} · {e.item.title}</span><ChevronRight aria-hidden className="size-4 shrink-0" />
            </span>}
          </>;
          const style = "flex flex-col gap-1.5 py-3 type-body sm:flex-row sm:items-center sm:gap-4";
          return <li key={e.position}>
            <div className="flex items-center gap-2">
              <div className="min-w-0 flex-1">{e.item
                ? <Link className={`${style} hover:bg-overlay focus-visible:outline-2 focus-visible:outline-violet-deep`}
                    to="/assistant/workspaces" search={{ workspace: board.workspace, item: e.item.id }}>{body}</Link>
                : <div className={style}>{body}</div>}
              </div>
              {id && <WorkspaceAgentChat id={id} name={actor} />}
            </div>
            {e.kind === "message" && e.item && <div className="pb-2 pl-5 sm:pl-40">
              <WorkspaceMessages board={board} item={e.item} who={name} />
            </div>}
          </li>;
        })}
      </ol>
      <More query={query} label={t("Load older events")} />
    </section>
  </>;
}
