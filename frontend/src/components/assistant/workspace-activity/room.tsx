import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { NativeSelect } from "@/components/ui/native-select";
import type { Actor, Item } from "@/schemas/assistant_workspaces";
import { useWorkspaceRead } from "@/hooks/use-assistant-workspaces";
import { unlimitedStarts } from "@/hooks/use-workspace-starts";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { period, type Meter } from "@/schemas/workspace-activity";
import { type Context, Feedback } from "./common";
import { limitSummary, localTime, number, spend, windowLength } from "./format";

function Limit({ meter, label, unit }: { meter: Meter; label: string; unit?: string | null }) {
  const money = meter.metric === "spend";
  const format = (v: string) => money ? spend(v, unit)
    : meter.metric === "runs" ? t("{{value}} starts", { value: number(v) }) : number(v);
  const visible = meter.used != null && meter.left != null;
  const endless = meter.metric === "runs" && Number(meter.limit) >= unlimitedStarts;
  const percent = visible && !endless && meter.limit !== "0" ? Math.min(100, 100 * Number(meter.used) / Number(meter.limit)) : undefined;
  const when = meter.used_up
    ? meter.resets_at ? t("Room again {{time}}", { time: localTime(meter.resets_at) }) : t("Waiting won’t free up room.")
    : meter.next_room_at ? t("More room {{time}}", { time: localTime(meter.next_room_at) }) : null;
  return <div className="max-w-2xl space-y-1.5 tabular-nums">
    <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
      <span>{label} · {windowLength(meter.seconds)}</span>
      <span>{t("Limit")} · {meter.metric === "unknown" && t("Unknown") + " · "}{endless ? t("No limit") : format(meter.limit)}</span>
    </div>
    {visible && percent != null && <div aria-hidden className="h-1.5 overflow-hidden rounded-full bg-quiet">
      <div className={`h-full rounded-full ${meter.used_up ? "bg-warning" : "bg-violet-deep"}`} style={{ width: percent + "%" }} />
    </div>}
    <div className="flex flex-wrap justify-between gap-x-4 gap-y-1 text-muted-foreground">
      {visible ? <>
        <span>{money && meter.used === "0" ? t("No spend reported") :
          <>{money ? t("Reported spend") : t("Used")} · {format(meter.used!)}</>}</span>
        {!endless && <span className="type-secondary-emphasis text-foreground">{t("{{value}} left", { value: format(meter.left!) })}</span>}
      </> : <span>{t("Used and left")} · {t("Not visible to you")}</span>}
    </div>
    {(when || meter.used_up) && <p className={meter.used_up ? "text-warning" : "text-muted-foreground"}>
      {meter.used_up && t("Limit reached")} {when}
    </p>}
  </div>;
}

function editable(m: Meter) {
  return !m.daily && !m.department && m.metric === "runs";
}

export function LimitHold({ board, item, unit, settings, who }: Pick<Context, "board" | "settings"> & {
  item: Item; unit?: string | null; who: (actor: Actor) => string;
}) {
  const department = item.department_id ?? "";
  const held = item.used_up_limit;
  const query = useWorkspaceRead({ ...board, view: "period_use", filters: { department } }, period, { enabled: !held });
  if (held) {
    const { reason, agent_id, department_id, work_item_id } = held;
    const { title, owner, starts, money, known, when } = limitSummary(held, who);
    const amount = (v: string) => money ? spend(v, unit) : starts ? t("{{value}} starts", { value: number(v) }) : number(v);
    return <div className="mt-2 space-y-1 type-secondary">
      <p className="type-secondary-emphasis">{[title, owner, known && work_item_id === item.id && item.key].filter(Boolean).join(" · ")}
        {known && work_item_id && work_item_id !== item.id && <> · <Link className="type-action-link text-primary-text"
          to="/assistant/workspaces" search={{ workspace: board.workspace, item: work_item_id }}>
          {t("Parent work · {{id}}", { id: work_item_id.slice(-6) })}
        </Link></>}
      </p>
      <p>{t("Limit")} · {amount(held.limit)} · {t("Used")} · {held.used == null ? t("Not visible to you") : amount(held.used)}</p>
      <p className="text-warning">{when}</p>
      {reason === "runs_per_period" && !agent_id && !work_item_id && !department_id && settings}
    </div>;
  }
  const full = query.data?.limits.filter(m => m.used_up) ?? [];
  return <div className="mt-2 space-y-2 type-secondary">
    {full.map((meter, i) => <Limit key={i} meter={meter} unit={unit}
      label={meter.department ? t("Department") : meter.daily ? t("Daily cap") : t("Workspace")} />)}
    {!query.isPending && !full.length && <p>{t("Work is waiting for a limit. The workspace did not report which one.")}</p>}
    {full.some(editable) && settings}
  </div>;
}

export function Room({ ctx, groups }: { ctx: Context; groups: Map<string, string> }) {
  const [selected, select] = useState("");
  const department = groups.has(selected) ? selected : "";
  const query = useWorkspaceRead({ ...ctx.board, view: "period_use", filters: { department } }, period);
  const current = query.isSuccess ? query.data : undefined;
  const meters = current?.limits ?? [];
  const main = meters.find(m => !m.daily && !m.department && m.metric === "spend");
  const unknown = meters.filter(m => m.metric === "unknown" && !m.department);
  const rest = meters.filter(m => m !== main && !m.department && m.metric !== "unknown");
  const own = meters.filter(m => !!department && m.department === department);
  const show = (m: Meter, index = 0) => <Limit key={[m.metric, m.daily, m.department, index].join("-")} meter={m}
    unit={ctx.workspace.spend_unit} label={m.department ? groups.get(department)! : m.daily ? t("Daily cap") : t("Workspace")} />;
  return <section className="space-y-3 type-secondary" aria-labelledby="room-heading">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="type-assistant-row-title" id="room-heading">{t("Current limits")}</h3>
      {!!groups.size && <NativeSelect aria-label={t("Department limits")} value={department} onChange={e => select(e.target.value)}
        className="assistant-ui max-w-60 truncate rounded-full border-none bg-quiet type-secondary-emphasis">
        <option value="">{t("Department limits")}</option>
        {Array.from(groups, ([id, name]) => <option key={id} value={id}>{name}</option>)}
      </NativeSelect>}
    </div>
    <Feedback query={query} problem={ctx.problem} />
    {current && <>
      {current.used_up && <p role="status" className="text-warning">{current.resets_at
        ? t("All current limits have room again {{time}}.", { time: localTime(current.resets_at) })
        : t("A limit has been reached. Waiting alone won’t free up room.")}</p>}
      {meters.some(m => m.used_up && editable(m)) && ctx.settings}
      {main && show(main)}
      {unknown.map(show)}
      {own.map(show)}
      {department && !own.length && !!meters.length && <p>{groups.get(department)} · {t("No separate limit")}</p>}
      {!meters.length && <p>{t("No limit")}</p>}
      {!!rest.length && <details open={rest.some(m => m.used_up) || undefined}>
        <summary className="cursor-pointer py-1 text-violet-deep">{t("Run limits and daily caps")}</summary>
        <div className="space-y-4 pt-2">{rest.map(show)}</div>
      </details>}
      <p className="text-muted-foreground">{t("Room is based on reported use in rolling windows. Changing the dates below doesn’t change these limits.")}</p>
    </>}
  </section>;
}
