import { useState, type ReactNode } from "react";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { StatsGroup, WorkStats } from "@/schemas/workspace-activity";
import { type Context, Feedback, More } from "./common";
import { dateRange, taskTimes } from "./format";
import { useWorkStats } from "./use-work-stats";

const select = "assistant-ui rounded-full border-none bg-quiet type-secondary-emphasis";
const columns = "@3xl:grid-cols-[1.8fr_1fr_1.2fr_1.2fr_repeat(3,0.85fr)] gap-x-3 py-3 text-right";
const isoDate = /^\d{4}-\d{2}-\d{2}$/;

function metric(label: string, value: ReactNode) {
  return <div>
    <dt className="text-muted-foreground @3xl:sr-only">{label}</dt>
    <dd>{value}</dd>
  </div>;
}

function TaskRow({ row, displayName, owner }: { row: WorkStats; displayName: string; owner?: string }) {
  const { timed, label, time, median } = taskTimes(row);
  return <dl className={`grid grid-cols-3 gap-y-2 tabular-nums ${columns}`}>
    <div className="col-span-3 text-left [overflow-wrap:anywhere] @3xl:col-span-1">
      <dt className="sr-only">{t("Name")}</dt>
      <dd className="type-secondary-emphasis"><bdi>{displayName}</bdi>
        {owner && <bdi className="block type-secondary text-muted-foreground">{owner}</bdi>}
      </dd>
    </div>
    {metric(t("Finished tasks"), <><span>{row.completed}</span>
      {timed && <span className="block text-muted-foreground">{timed}</span>}</>)}
    {median ? <>
      {metric(label, time)}
      {metric(t("Median"), median)}
    </> : <div className="col-span-2 @3xl:text-center">
      <dt className="text-muted-foreground">{t("Time taken")}</dt>
      <dd>{time ?? t("No time recorded")}</dd>
    </div>}
    {metric(t("Failed"), row.failed)}
    {metric(t("Canceled"), row.canceled)}
    {metric(t("Rejected"), row.rejected)}
  </dl>;
}

export function FinishedTasks({ board, owners, problem, fallbackName }: Pick<Context, "board" | "problem"> & {
  owners: Map<string, string>;
  fallbackName: (by: StatsGroup, id: string) => string;
}) {
  const [by, group] = useState<StatsGroup>("agent");
  const [period, choose] = useState("7");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const custom = period === "custom";
  const validFrom = isoDate.test(from);
  const validTo = isoDate.test(to);
  const ready = !custom || (validFrom && validTo && from <= to);
  const dates = custom ? { from, to } : period === "all" ? { all: "true" } :
    period === "30" ? dateRange(period, new Date()) : {};
  const query = useWorkStats(board, { by, ...dates }, ready);
  const { rows, message } = query;
  const averages = rows?.some(row => row.timed > 1);
  return <section aria-labelledby="finished-heading" className="@container min-w-0 space-y-3 type-secondary">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 className="type-section-heading" id="finished-heading">{t("Finished tasks")}</h2>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <NativeSelect aria-label={t("Group by")} className={select} value={by} onChange={e => group(e.target.value as StatsGroup)}>
          <option value="agent">{t("Agents")}</option>
          <option value="department">{t("Departments")}</option>
        </NativeSelect>
        <NativeSelect aria-label={t("Task period")} className={select} value={period} onChange={e => choose(e.target.value)}>
          <option value="7">{t("Last 7 days")}</option>
          <option value="30">{t("Last 30 days")}</option>
          <option value="custom">{t("Custom dates")}</option>
          <option value="all">{t("All time")}</option>
        </NativeSelect>
        {period !== "all" && <span className="text-muted-foreground">{t("UTC")}</span>}
      </div>
    </div>
    {custom && <div className="flex flex-wrap gap-3">
      <Label>{t("From")}<Input type="date" value={from} max={validTo ? to : "9999-12-31"} onChange={e => setFrom(e.target.value)} /></Label>
      <Label>{t("To")}<Input type="date" value={to} min={validFrom ? from : undefined} max="9999-12-31" onChange={e => setTo(e.target.value)} /></Label>
      {from && to && !ready && <p role="alert">{validFrom && validTo
        ? t("Choose an end date on or after the start date.") : t("Use a four-digit year for both dates.")}</p>}
    </div>}
    <p className="text-muted-foreground">{t("Only tasks without parts count. Time runs from the first agent’s start to the end, including waiting.")}</p>
    {ready && <Feedback query={query} problem={problem} />}
    {message && <p role="status" className="text-muted-foreground">{message}</p>}
    {rows?.length === 0 && !query.hasNextPage && !query.interrupted &&
      <p role="status" className="text-muted-foreground">{t("No finished tasks in this period.")}</p>}
    {!!rows?.length && <div className="divide-y divide-hairline rounded-2xl border border-hairline px-4 [overflow-wrap:anywhere]">
      <div aria-hidden className={`hidden text-muted-foreground @3xl:grid ${columns}`}>
        <span className="text-left">{t("Name")}</span>
        <span>{t("Finished tasks")}</span>
        {averages ? <><span>{t("Average time")}</span><span>{t("Median")}</span></> : <span className="col-span-2 text-center">{t("Time")}</span>}
        <span>{t("Failed")}</span><span>{t("Canceled")}</span><span>{t("Rejected")}</span>
      </div>
      {rows.map(row => <TaskRow key={row.id} row={row} owner={by === "agent" ? owners.get(row.id) : undefined}
        displayName={row.id === "unattributed" ? t("Unattributed") : row.name.trim() || fallbackName(by, row.id)} />)}
    </div>}
    <More query={query} label={t("Load more")} />
  </section>;
}
