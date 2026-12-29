import { WorkspaceText } from "./workspace-text";
import { WorkspaceCosts } from "./workspace-costs";
import { useId, useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { CalendarClock, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useWorkspaceChange, useWorkspacePages, useWorkspaceRead, type Board, type WorkspacePages } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { GithubIssues, GithubProposal } from "./workspace-github-issues";
import { WORKSPACE_TAB_WIDTH } from "./ui/surfaces";
import { ApiError } from "@/lib/api-error";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { mayReceiveWork, recurring, recurringReview, type Actor, type Agent, type Department, type Recurring, type RecurringOp } from "@/schemas/assistant_workspaces";
import { dayName, describeSchedule, expression, frequencyLabel, intervals, localStart, timing } from "./workspace-recurrence";

const secondary = "type-secondary text-text-secondary";
type Props = {
  board: Board;
  agents: WorkspacePages & { rows: Agent[] };
  departments: WorkspacePages & { rows: Department[] };
  coordinator?: string | null;
  member: string | null;
  manage: boolean;
  participant: boolean;
  writable: boolean;
  label: (code: string) => string;
  who: (actor?: Actor | null) => string;
  initialOpen?: boolean;
};
type Selection = { action: RecurringOp; row?: Recurring };

function problem(error: unknown) {
  if (error instanceof ApiError) {
    const code = error.errorResponse.error;
    switch (code) {
      case "limit_triggers_per_workspace": return t("This workspace has reached its limit of 200 schedules and webhooks. Delete one first.");
      case "schedule_cron": return t("Use five cron fields and leave at least 5 minutes between starts.");
      case "schedule_zone": return t("Choose a valid time zone, such as Europe/London.");
      case "workspace_stopped": return t("This workspace is stopped by a platform administrator.");
      case "no_coordinator": return t("Choose a department or agent. This workspace has no coordinator.");
      case "invalid": return t("Check the name, goal and schedule.");
      case "refused": return t("You don’t have access to this workspace or action.");
      case "missing": case "changed": return t("This schedule or review changed or expired. Open recurring work to check it.");
    }
    const message = workspaceLimit(code);
    if (message) return message;
  }
  return t("We couldn’t confirm this change. Check recurring work before trying again.");
}

function actionText(action: RecurringOp) {
  switch (action) {
    case "create": return t("Add recurring work");
    case "edit": return t("Save changes");
    case "pause": return t("Switch off");
    case "resume": return t("Switch on");
    case "delete": return t("Delete schedule");
  }
}

function Details({ row }: { row: Pick<Recurring, "name" | "title" | "goal" | "cron" | "time_zone" | "overlap" | "missed"> }) {
  return <div className="space-y-2 [overflow-wrap:anywhere]">
    <p className="type-section-heading"><bdi>{row.name}</bdi></p>
    {row.title !== row.name && <p><bdi>{row.title}</bdi></p>}
    <WorkspaceText text={row.goal} className="" />
    <p>{describeSchedule(row.cron)} · <bdi>{row.time_zone}</bdi></p>
    <p className={secondary}>{row.overlap === "allow"
      ? t("A new item can start while the previous one is open.")
      : t("Skip the next start if the previous item is still open.")}</p>
    {row.missed === "fire_once" && <p className={secondary}>{t("Catch up once after a missed start.")}</p>}
  </div>;
}

function Explanation({ action }: { action: RecurringOp }) {
  if (action === "delete") return <>{t("This permanently deletes the schedule. Work it already started stays.")}</>;
  if (action === "pause") return <>{t("New starts stop. Work in progress continues.")}</>;
  return <>{t("The coordinator or department lead can check the work and give parts to other agents.")}</>;
}

// The children show the workspace after a review that was already confirmed.
export function RecurringReview({ board, proposal, children }: { board: Board; proposal: string; children: ReactNode }) {
  const review = useWorkspaceRead({ ...board, view: "recurring", filters: { proposal } }, recurringReview);
  const submit = useWorkspaceChange(board);
  const [checks, setChecks] = useState(0);
  const pending = review.data && "change" in review.data ? review.data : undefined;
  const row = pending?.change;
  const back = <Link className="type-action-link text-violet-deep" to="/assistant/workspaces"
    search={{ workspace: board.workspace }}>{t("Open workspace")}</Link>;
  if (submit.isSuccess) return <div className="space-y-4"><p role="status">{t("Recurring work updated.")}</p>{back}</div>;
  if (review.isPending) return <p role="status">{t("Loading…")}</p>;
  if (review.isSuccess && "confirmed_at" in review.data) return <div className={`mx-auto w-full ${WORKSPACE_TAB_WIDTH} space-y-6 [overflow-wrap:anywhere]`}>
    <p role="status">{t("You already confirmed this change. It won’t be applied again.")}</p>
    {submit.isError && <p role="alert">{problem(submit.error)}</p>}
    {children}
  </div>;
  if (!pending || !row || row.workspace !== board.workspace || review.isError) {
    return <div className="space-y-4"><p role="alert">{t("This review is unavailable. It may have expired or belong to another account.")}</p>{back}</div>;
  }
  const { review: digest } = pending;
  if ("github" in row) return <GithubProposal board={board} row={row} proposal={proposal} review={digest}
    back={back} checking={review.isFetching} />;
  return <section className="mx-auto w-full max-w-xl space-y-4 [overflow-wrap:anywhere]">
    <h1 className="type-section-heading">{t("Recurring work")} · <bdi>{row.workspace_name}</bdi></h1>
    <p><Explanation action={row.action} /></p>
    <Details row={row} />
    {row.target_name && <p>{t("Assigned to")} · {row.department_name && <><bdi>{row.department_name}</bdi> · </>}<bdi>{row.target_name}</bdi></p>}
    {row.action !== "pause" && row.action !== "delete" && <>
      <WorkspaceCosts board={board} checks={setChecks} owner={row.agent_owner} member={row.member} departmentId={row.department_id} />
      <p className={secondary}>{t("Agents on your computer can only work while it’s on.")}</p>
    </>}
    {submit.isError && <p role="alert">{problem(submit.error)}</p>}
    <div className="flex flex-wrap items-center gap-4">
      <Button disabled={submit.isPending || submit.isError || review.isFetching || checks > 0}
        onClick={() => submit.mutate({ kind: "recurring", proposal, review: digest })}>{actionText(row.action)}</Button>
      {back}
    </div>
  </section>;
}

function offReason(row: Recurring) {
  const off = row.switched_off;
  switch (off?.reason) {
    case "owner": return t("The person who set it up switched it off.");
    case "admin": return t("An administrator switched it off. An administrator must switch it back on.");
    case "originator_gone": return t("The person who set it up can no longer give work here.");
    case "new_owner": return t("The workspace owner changed.");
    default: return t("Off");
  }
}

function Row({ row, props, open }: { row: Recurring; props: Props; open: (value: Selection) => void }) {
  const { board, label, member, who, participant, manage, writable } = props;
  const own = !!member && member === row.originator;
  const resume = own && (!row.switched_off || ["owner", "originator_gone"].includes(row.switched_off.reason));
  const button = (action: RecurringOp) =>
    <Button size="sm" variant="outline" onClick={() => open({ action, row })}>{actionText(action)}</Button>;
  return <li className="space-y-2 border-t border-hairline py-4 [overflow-wrap:anywhere]">
    <div className="flex flex-wrap justify-between gap-2">
      <h3 className="type-section-heading"><bdi>{row.name}</bdi></h3>
      <span className={secondary}>{row.enabled ? t("On") : t("Off")}</span>
    </div>
    <p>{describeSchedule(row.cron)} · <bdi>{row.time_zone}</bdi></p>
    <p className={secondary}>{row.department_id && <><bdi>{who({ type: "department", id: row.department_id })}</bdi> · </>}
      <bdi>{who(row.assignee)}</bdi> · {t("Set up by {{name}}", { name: who({ type: "member", id: row.originator }) })}</p>
    {row.enabled && row.next_fire_at && <p>{t("Next start in your time zone")} · <time dateTime={row.next_fire_at}>{localStart(row.next_fire_at)}</time></p>}
    {!row.enabled && <p className={secondary}>{row.switched_off?.by && <><bdi>{who(row.switched_off.by)}</bdi> · </>}{offReason(row)}</p>}
    {row.last ? <div>
      <Link to="/assistant/workspaces" search={{ workspace: board.workspace, item: row.last.id }}
        className="type-action-link text-violet-deep">{t("Last result")} · {row.last.key} · {label(row.last.status)}</Link>
      {row.last.summary && <p dir="auto" className="line-clamp-3 max-w-[80ch] whitespace-pre-wrap">{row.last.summary}</p>}
    </div> : <p className={secondary}>{row.last_fired_at ? t("Last result unavailable.") : t("No starts yet.")}</p>}
    {member && participant && (own || manage) && <div className="flex flex-wrap gap-2">
      {writable && own && <Button size="sm" variant="outline" onClick={() => open({ action: "edit", row })}>{t("Edit")}</Button>}
      {writable && (row.enabled ? button("pause") : resume && button("resume"))}
      {button("delete")}
    </div>}
  </li>;
}

export function RecurringWork(props: Props) {
  const [open, setOpen] = useState(!!props.initialOpen);
  const github = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const [selection, setSelection] = useState<Selection>();
  const schedules = useWorkspacePages({ ...props.board, view: "recurring" }, recurring, { enabled: open, staleTime: 0 });
  return <section className="border-b border-hairline pb-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2><Button variant="ghost" aria-expanded={open} onClick={() => setOpen(!open)}>
        <CalendarClock aria-hidden className="size-4" />{t("Recurring work")}
        <ChevronDown aria-hidden className={open ? "size-4 rotate-180" : "size-4"} />
      </Button></h2>
      {open && props.writable && props.member && <Button size="sm" onClick={() => setSelection({ action: "create" })}>
        {t("Add recurring work")}</Button>}
    </div>
    {open && <>
      {schedules.isPending && <p role="status">{t("Loading…")}</p>}
      {(schedules.isError || schedules.interrupted) && <div role="alert">{t("Some entries couldn’t be loaded.")}
        <Button size="sm" onClick={() => void schedules.refetch()}>{t("Retry")}</Button></div>}
      <ul>{schedules.rows.map(row => <Row key={row.id} row={row} props={props} open={setSelection} />)}</ul>
      {!github && schedules.isSuccess && !schedules.rows.length && !schedules.hasNextPage && <p className={secondary}>{t("No recurring work yet.")}</p>}
      {schedules.hasNextPage && <Button disabled={schedules.isFetchingNextPage}
        onClick={() => void schedules.fetchNextPage()}>{t("Load more")}</Button>}
      {github && <GithubIssues {...props} />}
    </>}
    {selection && <Editor props={props} selection={selection} close={() => setSelection(undefined)} />}
  </section>;
}

function Editor({ props, selection: { row, action }, close }: {
  props: Props; selection: Selection; close: () => void;
}) {
  const zonesId = useId();
  const { board, member, coordinator, who, agents, departments } = props;
  const submit = useWorkspaceChange(board);
  const [checks, setChecks] = useState(0);
  const edit = action === "edit" || action === "create";
  const initial = row ? row.department_id ?? row.assignee?.id ?? "" : coordinator ?? "";
  const form = useAppForm({ defaultValues: {
    name: row?.name ?? "", title: row?.title ?? "", goal: row?.goal ?? "",
    assignee: initial, ...timing(row?.cron),
    zone: row?.time_zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone,
    overlap: row?.overlap === "allow", catchUp: row?.missed === "fire_once",
  } });
  const fields = form.watch();
  const save = form.handleSubmit(values => {
    if (!canSave || submit.isPending) return;
    const command = {
      action, id: row?.id, revision: row?.revision,
      ...(edit && {
        name: values.name || undefined, title: values.title, goal: values.goal,
        assignee: row && values.assignee === initial ? undefined : values.assignee,
        expected_lead: row && values.assignee === initial ? undefined : lead,
        cron: expression(values), time_zone: values.zone,
        overlap: values.overlap ? "allow" : "skip", missed: values.catchUp ? "fire_once" : "skip",
      }),
    };
    submit.mutate({ kind: "recurring", command }, { onSuccess: close });
  });
  const choices = agents.rows.filter(mayReceiveWork);
  const leads = departments.rows.flatMap(d =>
    d.state === "active" && d.leader?.type === "agent" ? [{ department: d, lead: d.leader.id }] : []);
  const lead = leads.find(d => d.department.id === fields.assignee)?.lead;
  const target = agents.rows.find(a => a.id === (row && fields.assignee === initial ? row.assignee?.id : lead ?? fields.assignee));
  const agentName = (id: string) => who({ type: "agent", id });
  // The coordinator can be on a later roster page. Keep the selection
  // stable until its eligibility is known. The server rechecks on save.
  const showCoordinator = coordinator && (choices.some(a => a.id === coordinator) ||
    (!agents.rows.some(a => a.id === coordinator) && (agents.isPending || agents.hasNextPage)));
  const offered = (showCoordinator && initial === coordinator) || choices.some(a => a.id === initial) ||
    leads.some(d => d.department.id === initial);
  const keeping = !!row && fields.assignee === initial;
  const canSave = action === "delete" ? props.participant : props.writable && checks === 0 &&
    (!edit || keeping || !!lead || choices.some(a => a.id === fields.assignee));
  const timeInput = fields.frequency !== "advanced" && fields.frequency !== "minutes";
  return <Dialog open onOpenChange={value => { if (!value && !submit.isPending) close(); }}>
    <DialogContent scrollMode="body">
      <DialogHeader>
        <DialogTitle>{action === "edit" ? t("Edit recurring work") : actionText(action)}</DialogTitle>
        <DialogDescription><Explanation action={action} /></DialogDescription>
      </DialogHeader>
      <form onSubmit={event => void save(event)}>
        <DialogBody className="space-y-4 pb-4">
          {edit ? <>
            <Label className="block space-y-1"><span>{t("Schedule name (optional)")}</span>
              <Input maxLength={100} {...form.register("name")} />
            </Label>
            <Label className="block space-y-1"><span>{t("Title")}</span>
              <Input required maxLength={200} {...form.register("title")} />
            </Label>
            <div className="space-y-1">
              <Label className="block space-y-1"><span>{t("Goal")}</span>
                <Textarea required rows={3} maxLength={20000} {...form.register("goal")} />
              </Label>
              <p className={secondary}>{t("Example: Look at our repository’s open issues. Pick the ones nobody is working on, check that they’re clear and give each to a suitable agent. Ask another agent to review the result.")}</p>
            </div>
            <Label className="block space-y-1"><span>{t("Who gets the work?")}</span>
              <NativeSelect required={!row || !!initial} {...form.register("assignee")}>
                {(!row || initial) && <option value="">{t("Choose a department or agent")}</option>}
                {showCoordinator && coordinator &&
                  <option value={coordinator}>{t("Coordinator · {{name}}", { name: agentName(coordinator) })}</option>}
                {row && !offered && <option value={initial}>{who(row.assignee)}</option>}
                {leads.map(({ department, lead }) => <option key={department.id} value={department.id}>
                  {t("{{department}} · Lead {{name}}", { department: department.name,
                    name: row?.department_id === department.id ? who(row.assignee) : agentName(lead) })}
                </option>)}
                <optgroup label={t("Individual agents")}>
                  {choices.filter(a => a.id !== coordinator).map(a =>
                    <option key={a.id} value={a.id}>{agentName(a.id)}</option>)}
                </optgroup>
              </NativeSelect>
            </Label>
            {!row && !coordinator && <p className={secondary}>{t("Choose a department or agent. This workspace has no coordinator.")}</p>}
            {[agents, departments].map((q, i) => q.hasNextPage &&
              <Button type="button" key={i} size="sm" variant="outline" disabled={q.isFetchingNextPage} onClick={() => void q.fetchNextPage()}>
                {i ? t("Load more departments") : t("Load more agents")}
              </Button>)}
            <div className="grid gap-3 sm:grid-cols-2">
              <Label className="block space-y-1"><span>{t("How often?")}</span>
                <NativeSelect {...form.register("frequency")}>
                  {(["minutes", "hourly", "daily", "weekdays", "weekly", "advanced"] as const).map(f =>
                    <option key={f} value={f}>{frequencyLabel(f)}</option>)}
                </NativeSelect>
              </Label>
              {fields.frequency === "minutes" && <Label className="block space-y-1"><span>{t("Interval")}</span>
                <NativeSelect {...form.register("minutes")}>
                  {intervals.map(minutes => <option key={minutes} value={minutes}>{t("Every {{minutes}} minutes", { minutes })}</option>)}
                </NativeSelect>
              </Label>}
              {fields.frequency === "weekly" && <Label className="block space-y-1"><span>{t("Day of the week")}</span>
                <NativeSelect {...form.register("weekday")}>
                  {["1", "2", "3", "4", "5", "6", "0"].map(d => <option key={d} value={d}>{dayName(d)}</option>)}
                </NativeSelect>
              </Label>}
              {timeInput && (fields.frequency === "hourly" ? <Label className="block space-y-1"><span>{t("Minute of the hour")}</span>
                <NativeSelect value={fields.time.slice(-2)} onChange={e => form.setValue("time", "00:" + e.target.value)}>
                  {Array.from({ length: 60 }, (_, i) => String(i).padStart(2, "0")).map(m =>
                    <option key={m} value={m}>{m}</option>)}
                </NativeSelect>
              </Label> : <Label className="block space-y-1"><span>{t("Time")}</span>
                <Input type="time" required {...form.register("time")} />
              </Label>)}
              <Label className="block space-y-1"><span>{t("Time zone")}</span>
                <Input required maxLength={64} list={zonesId} {...form.register("zone")} />
                <datalist id={zonesId}>{["UTC", ...(Intl.supportedValuesOf?.("timeZone") ?? [])].map(zone => <option key={zone} value={zone} />)}</datalist>
              </Label>
            </div>
            {fields.frequency === "advanced" && <div className="space-y-1">
              <Label className="block space-y-1"><span>{t("Cron expression")}</span>
                <Input required maxLength={256} placeholder="0 9 * * 1-5" {...form.register("cron")} />
              </Label>
              <p className={secondary}>{t("Use five cron fields and leave at least 5 minutes between starts.")}</p>
            </div>}
            <Label className="flex items-start gap-2">
              <Checkbox checked={fields.overlap} onCheckedChange={value => form.setValue("overlap", value === true)} />
              <span>{t("Start even if the previous item is still open.")}</span>
            </Label>
            <Label className="flex items-start gap-2">
              <Checkbox checked={fields.catchUp} onCheckedChange={value => form.setValue("catchUp", value === true)} />
              <span>{t("Catch up once after a missed start.")}</span>
            </Label>
          </> : row && <>
            <Details row={row} />
            <p>{t("Assigned to")} · <bdi>{who(row.assignee)}</bdi></p>
          </>}
          {action !== "pause" && action !== "delete" && <>
            <WorkspaceCosts board={board} checks={setChecks} owner={target?.owner} member={member}
              department={departments.rows.find(d => d.id === fields.assignee)} />
            <p className={secondary}>{t("Agents on your computer can only work while it’s on.")}</p>
          </>}
          {submit.isError && <p role="alert">{problem(submit.error)}</p>}
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={submit.isPending} onClick={close}>{t("Cancel")}</Button>
          <Button type="submit" disabled={submit.isPending || !canSave}>{actionText(action)}</Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>;
}
