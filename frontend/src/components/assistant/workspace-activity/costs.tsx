import { useState } from "react";
import { Link } from "@tanstack/react-router";
import { ArrowDown, Bot, CalendarDays, Folder, MessageCircle, Target } from "lucide-react";
import { AssistantButton as Button } from "../ui/button";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { team } from "@/schemas/workspace-map";
import { NativeSelect } from "@/components/ui/native-select";
import { useWorkspaceSnapshot, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getCalendarDateFormatter } from "@/lib/formatting-locale";
import { report, type Group, type Usage } from "@/schemas/workspace-activity";
import { type Context, Feedback, More } from "./common";
import { creditHelp, creditNote, dateRange, localTime, number, reported, spend } from "./format";
import { Room } from "./room";

function useReport(board: Board, by: Group, dates: ReturnType<typeof dateRange>) {
  const query = useWorkspaceSnapshot({ ...board, view: "usage", filters: { by, ...dates } }, report(by));
  const pages = query.isSuccess ? query.data.pages : [];
  return { ...query, rows: pages.flatMap(page => page.items), since: pages[0]?.counted_since };
}

function payer(ctx: Context, row: Usage, group: Group) {
  if (group !== "agent") return t("By agent");
  const owner = ctx.agents.rows.find(agent => agent.id === row.id)?.owner;
  if (owner?.type === "workspace") {
    if (ctx.workspace.owner.type === "organization") return ctx.organization || t("Organization");
    return ctx.workspace.owner.id === ctx.board.user ? t("You") : t("Workspace owner");
  }
  if (owner?.type !== "member") return t("Unknown");
  if (owner.id && owner.id === ctx.me) return t("You");
  return ctx.members.rows.find(person => person.id === owner.id)?.display_name || t("Agent owner");
}

// Configured ceilings are not balances. In particular the goal's lifetime
// total includes work outside these dates and may have extra allowances.
function ceiling(ctx: Context, row: Usage, group: Group) {
  const format = (value: string) => spend(value, ctx.workspace.spend_unit);
  if (group === "agent") return t("Shared limits");
  if (group === "department") {
    const limits = ctx.departments.rows.find(d => d.id === row.id)?.limits;
    return !limits ? t("See current limits") : limits.period == null ? t("No separate limit") : format(limits.period);
  }
  const limits = ctx.work.rows.find(w => w.id === row.id)?.limits;
  if (!limits) return t("Unknown");
  const goal = limits.goal ?? ctx.workspace.limits?.goal;
  return <>{goal != null && <span className="block">{t("Per goal")} · {format(goal)}</span>}
    {limits.period != null && <span className="block">{t("Per period")} · {format(limits.period)}</span>}
    {goal == null && limits.period == null && t("Shared limits")}</>;
}

function Amount({ row, unit, agent }: { row: Usage; unit?: string | null; agent?: boolean }) {
  if (unit === "credit") {
    if (row.spend_micros == null) return <span>{t("Not visible to you")}</span>;
    const source = agent ? row.credit_source : undefined;
    const note = creditNote(row.runs_of_unknown_cost, source, row.tokens);
    return <>
      {!(source && note && row.spend_micros === "0") && <span className="tabular-nums">{spend(row.spend_micros, unit)}</span>}
      {note && <span className="block type-secondary text-muted-foreground">{note}</span>}
    </>;
  }
  return <>
    <span className="tabular-nums">{reported(row, unit)}</span>
    {row.runs_of_unknown_cost !== "0" && <span className="block type-secondary text-warning">
      {row.runs_of_unknown_cost === "1" ? t("Incomplete · cost missing for one run") : t("Incomplete · cost missing for {{total}} runs", { total: number(row.runs_of_unknown_cost) })}
    </span>}
  </>;
}

function Breakdown({ ctx, data, group, label, chats }: {
  chats?: Map<string, string>;
  ctx: Context; data: ReturnType<typeof useReport>; group: Group; label: string;
}) {
  const Glyph = group === "root" ? Target : group === "department" ? Folder : Bot;
  return <>
    {data.rows.map(row => <div key={row.id} className="grid min-w-0 gap-1 py-3 md:grid-cols-[2fr_1fr_1fr_1fr] md:items-center md:gap-4 md:py-2.5">
      <div className="flex min-w-0 items-center gap-2 type-secondary-emphasis">
        <Glyph className="size-4 shrink-0 text-text-tertiary" aria-hidden />
        <span className="sr-only">{label}</span>
        {group === "root" ? <Link className="hover:underline focus-visible:outline-2 focus-visible:outline-violet-deep"
          to="/assistant/workspaces" search={{ workspace: ctx.board.workspace, item: row.id }}>
          {row.key && row.key + " · "}{row.name || t("Goal")}</Link> : <span>{row.name || label}</span>}
        {chats?.has(row.id) && <Link to="/assistant" search={{ agent: chats.get(row.id) }}
          className="assistant-ui inline-flex min-h-6 shrink-0 items-center gap-1 rounded-lg px-1 text-violet-deep hover:bg-overlay focus-visible:outline-2"
          aria-label={t("Chat with {{name}}", { name: row.name })}>
          <MessageCircle className="size-3.5" aria-hidden />{t("Chat")}
        </Link>}
      </div>
      <div className="flex justify-between gap-2 md:block md:text-right">
        <span className="text-muted-foreground md:sr-only">{t("Spent")}</span>
        <span className="text-right"><Amount row={row} unit={ctx.workspace.spend_unit} agent={group === "agent"} /></span>
      </div>
      <div className="flex justify-between gap-2 md:block md:text-right">
        <span className="text-muted-foreground md:sr-only">{t("Configured limit")}</span>
        <span className="text-right tabular-nums">{ceiling(ctx, row, group)}</span>
      </div>
      <div className="flex justify-between gap-2 md:block md:text-right">
        <span className="text-muted-foreground md:sr-only">{t("Who pays today")}</span>
        <span className="text-right">{payer(ctx, row, group)}</span>
      </div>
    </div>)}
    {(data.hasNextPage || data.interrupted) && <div className="py-2">
      <More query={data} label={t("Load more · {{group}}", { group: label })} />
    </div>}
  </>;
}

export function Costs(ctx: Context) {
  const [preset, choose] = useState("month");
  const dates = dateRange(preset, new Date());
  const summary = useReport(ctx.board, "workspace", dates);
  const roots = useReport(ctx.board, "root", dates);
  const departments = useReport(ctx.board, "department", dates);
  const agents = useReport(ctx.board, "agent", dates);
  const canChat = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const teamPage = useWorkspaceSnapshot({ ...ctx.board, view: "team" }, team, canChat && !!agents.rows.length);
  const chats = new Map<string, string>();
  if (canChat && teamPage.isSuccess) {
    for (const page of teamPage.data.pages) {
      for (const agent of page.agents) if (agent.chat) chats.set(agent.id, agent.chat.agent);
    }
  }
  const queries = [summary, roots, departments, agents];
  const groups = new Map(ctx.departments.rows.map(d => [d.id, d.name]));
  for (const row of departments.rows) groups.set(row.id, row.name);
  const total = summary.rows[0];
  // Nothing is missing before the workspace existed.
  const start = Math.max(Date.parse(dates.from), Date.parse(ctx.workspace.created_at ?? dates.from));
  const available = queries.find(q => q.since && Date.parse(q.since) > start)?.since;
  const date = getCalendarDateFormatter();
  const failed = queries.filter(q => q.isError);
  const loading = queries.some(q => q.isPending);
  return <section className="min-w-0 space-y-4" aria-labelledby="cost-heading">
    <div className="flex items-center justify-between gap-3">
      <h2 className="type-section-heading" id="cost-heading">{t("Costs")}</h2>
      <Button variant="text" onClick={() => {
        const events = document.getElementById("workspace-events");
        events?.focus({ preventScroll: true });
        events?.scrollIntoView({ block: "start" });
      }}>{t("Jump to events")}<ArrowDown aria-hidden /></Button>
    </div>
    <Room ctx={ctx} groups={groups} />
    <div className="flex flex-wrap items-center justify-between gap-2 border-t border-hairline pt-4">
      <h3 className="flex items-center gap-2 type-secondary-emphasis">
        <CalendarDays className="size-4" aria-hidden />
        {t("{{dates}} UTC", { dates: date.formatRange(new Date(dates.from), new Date(dates.to)) })}
      </h3>
      <NativeSelect aria-label={t("Cost period")} className="assistant-ui rounded-full border-none bg-quiet type-secondary-emphasis"
        value={preset} onChange={e => choose(e.target.value)}>
        <option value="month">{t("This month")}</option>
        <option value="previous">{t("Last month")}</option>
        <option value="7">{t("Last 7 days")}</option>
        <option value="30">{t("Last 30 days")}</option>
        <option value="92">{t("Last 92 days")}</option>
      </NativeSelect>
    </div>
    {loading && <p role="status" className="type-secondary">{t("Loading…")}</p>}
    {!!failed.length && <Feedback problem={ctx.problem} query={{ ...failed[0]!, refetch: () => Promise.all(failed.map(q => q.refetch())) }} />}
    {total && <div className="flex flex-wrap items-baseline gap-x-3">
      <span className="type-secondary text-muted-foreground">{t("Workspace spend")}</span>
      <strong className="type-section-heading"><Amount row={total} unit={ctx.workspace.spend_unit} /></strong>
    </div>}
    <More query={summary} label={t("Load more · {{group}}", { group: t("Workspace spend") })} />
    {ctx.workspace.spend_unit === "credit" && <p className="type-secondary text-muted-foreground">{creditHelp()}</p>}
    {available && (ctx.workspace.spend_unit === "credit"
      ? <p className="type-secondary text-muted-foreground">{t("For these dates, counting began {{time}}.", { time: localTime(available) })}</p>
      : <p className="type-secondary text-warning">{t("Incomplete · counting began {{time}}.", { time: localTime(available) })}</p>)}
    {!loading && !failed.length && !queries.some(q => q.rows.length || q.hasNextPage) &&
      <p className="type-secondary text-muted-foreground">{t("No use reported for these dates.")}</p>}
    <p className="type-secondary text-muted-foreground">
      {t("The organization pays for its agents. Each personal agent’s owner pays for its work.")}
    </p>
    {[roots, departments, agents].some(q => q.rows.length || q.hasNextPage || q.interrupted) && <>
      <div className="divide-y divide-hairline rounded-2xl border border-hairline px-4 type-secondary md:px-5">
        <div aria-hidden className="hidden grid-cols-[2fr_1fr_1fr_1fr] gap-4 py-2.5 text-right text-muted-foreground md:grid">
          <span className="text-left">{t("Goal, department or agent")}</span>
          <span>{t("Spent")}</span><span>{t("Configured limit")}</span><span>{t("Who pays today")}</span>
        </div>
        <Breakdown ctx={ctx} data={roots} group="root" label={t("Goals")} />
        <Breakdown ctx={ctx} data={departments} group="department" label={t("Departments")} />
        <Breakdown ctx={ctx} chats={chats} data={agents} group="agent" label={t("Agents")} />
      </div>
      {canChat && <More query={teamPage} label={t("Load more chat links")} />}
      <p className="type-secondary text-muted-foreground">{t("These groups overlap. Goal limits cover the whole plan. Check current limits for department balances.")}</p>
    </>}
  </section>;
}
