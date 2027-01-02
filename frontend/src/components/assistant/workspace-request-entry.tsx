import type { ReactNode } from "react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { hasTemplateProblem, type SetupEntry as Entry } from "@/schemas/workspace-request";
import { assignmentLabels } from "@/lib/assistant/nyxbot-labels";
import { describeSchedule, localStart } from "./workspace-recurrence";
import { ASSISTANT_BOX } from "./ui/surfaces";

function operation(entry: Entry) {
  switch (entry.operation) {
    case "updateWorkspace": return t("Change workspace settings.");
    case "createTrigger": return t("Schedule recurring work.");
    case "updateTrigger": return t("Change this schedule.");
    case "createAgent": return t("Register an agent that signs in by itself.");
    case "createRuntime": return t("Register a computer.");
    case "rotateRuntimeSecret": return t("Replace this computer’s signing secret.");
    case "putConnection": return entry.runtime?.source === "new"
      ? t("Connect this new computer to the workspace.") : t("Connect a computer to the workspace.");
    case "createDepartment": return t("Create a department in the workspace.");
    case "updateDepartment": return t("Update this department in the workspace.");
  }
}

function raw(value: unknown) {
  return typeof value === "string" && value.trim() ? value : JSON.stringify(value, null, 2);
}

function target(name: string | undefined, id: string) {
  return name ? <><bdi>{name}</bdi> · <bdi className="text-muted-foreground">{id}</bdi></> : id;
}

function scope(value: unknown) {
  switch (value) {
    case "agents_manage": return t("Register, change and archive its own agents.");
    case "work_perform": return t("Act for its own agents.");
    case "work_create": return t("Create top-level work.");
    case "workspace_read": return t("Read what the workspace shows to all members and receive its events.");
    default: return raw(value);
  }
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return <div className="grid gap-1 py-2 sm:grid-cols-[minmax(0,14rem)_minmax(0,1fr)] sm:gap-4">
    <dt className="type-secondary text-muted-foreground"><bdi>{label}</bdi></dt>
    <dd className="min-w-0 whitespace-pre-wrap type-body" dir="auto">{children}</dd>
  </div>;
}

function fields({ operation, body }: Entry) {
  switch (operation) {
    case "createRuntime": return { ...body, principal: body.principal ?? null, visibility: body.visibility ?? "private" };
    case "rotateRuntimeSecret": return { ...body, overlap_seconds: body.overlap_seconds ?? 86_400 };
    case "putConnection": return { ...body, spend_reporter: body.spend_reporter };
    case "createDepartment": return "max_concurrent_runs" in body ? body : { ...body, max_concurrent_runs: 10 };
    default: return body;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function party(value: unknown) {
  if (isRecord(value) && typeof value.id === "string" && Object.keys(value).length === 2) {
    if (value.type === "agent") return t("Agent · {{id}}", { id: value.id });
    if (value.type === "member") return t("Member · {{id}}", { id: value.id });
  }
  return raw(value);
}

function limitLabel(key: string) {
  switch (key) {
    case "max_depth": return t("Levels below the goal");
    case "max_children": return t("Direct subtasks per work item");
    case "max_descendants": return t("Total subtasks per goal");
    case "max_handoffs": return t("Hand-offs per goal");
    case "max_messages": return t("Agent messages per goal including follow-ups");
    case "max_asks": return t("Agent questions per goal including follow-ups");
    case "max_follow_ups": return t("Follow-up goals per original goal");
    case "max_revisions": return t("Change requests per work item");
    case "max_attempts": return t("Attempts per work item");
    case "max_returns": return t("Returns to the queue without an attempt");
    case "max_unclaimed_seconds": return t("Time to claim work in seconds");
    case "max_runs_per_period": return t("Runs per period");
    case "period_seconds": return t("Period length in seconds");
    case "max_spend_micros_per_period": return t("Spending per period in millionths");
    case "max_spend_micros_per_root": return t("Spending per goal in millionths");
    default: return key;
  }
}

function BodyField({ name, value }: { name: string; value: unknown }) {
  switch (name) {
    case "name": return <Field label={t("Name")}>{raw(value)}</Field>;
    case "external_id": return <Field label={t("External ID")}>{raw(value)}</Field>;
    case "principal": return <Field label={t("Signs in as")}>{value === null ? t("You") : raw(value)}</Field>;
    case "visibility": return <Field label={t("Visibility")}>
      {value === "public" ? t("Public. Any workspace administrator can connect this computer. Only a platform administrator can make it public.")
        : value === "private" ? t("Private. Only you, the sign-in account and connected workspaces can see this computer.") : raw(value)}
    </Field>;
    case "delivery": {
      if (!isRecord(value) || !("type" in value)) return <Field label={t("Delivery")}>{raw(value)}</Field>;
      const { type, ...options } = value;
      if (type === "push") options.max_batch ??= 100;
      return <>
        <Field label={t("Delivery")}>
          {type === "stream" ? t("Stream. This computer keeps a connection open to receive work.")
            : type === "push" ? t("Push. Work goes to the address below.") : raw(type)}
        </Field>
        {Object.entries(options).map(([key, item]) =>
          <Field key={key} label={key === "url" ? t("Push address") : key === "max_batch" ? t("Maximum events per batch") : key}>
            {raw(item)}
          </Field>)}
      </>;
    }
    case "overlap_seconds": return <Field label={t("Old secret stays valid for (seconds)")}>{raw(value)}</Field>;
    case "scopes": return <Field label={t("Permissions")}>
      {Array.isArray(value) && value.length ? <ul className="list-disc space-y-1 ps-5">
        {value.map((item, i) => <li key={i}>{scope(item)}</li>)}
      </ul> : raw(value)}
    </Field>;
    case "spend_reporter": return <Field label={t("Who reports costs")}>
      {value === null ? t("The computer reports its own costs.") : value === undefined ? t("No change") : raw(value)}
    </Field>;
    case "description": return <Field label={t("Description")}>{raw(value)}</Field>;
    case "instructions": return <Field label={t("Instructions")}>{raw(value)}</Field>;
    case "leader": return <Field label={t("Department leader")}>{party(value)}</Field>;
    case "members": return <Field label={t("Members")}>
      {Array.isArray(value) && value.length ? value.map(party).join("\n") : raw(value)}
    </Field>;
    case "routing": return <Field label={t("Routing")}>
      {value === "leader" ? t("The department leader assigns work.")
        : value === "open" ? t("Any department member can claim work.") : raw(value)}
    </Field>;
    case "limits": return <Field label={t("Limits")}>
      {isRecord(value) && Object.keys(value).length
        ? Object.entries(value).map(([key, limit]) =>
          <div key={key} className="text-balance"><bdi>{limitLabel(key)}</bdi> · {raw(limit)}</div>)
        : raw(value)}
    </Field>;
    case "max_concurrent_runs": return <Field label={t("Maximum simultaneous runs")}>{raw(value)}</Field>;
    case "state": return <Field label={t("State")}>{raw(value)}</Field>;
    default: return <Field label={name}>{raw(value)}</Field>;
  }
}

function Schedule({ value }: { value: unknown }) {
  if (!isRecord(value) || value.type !== "schedule" || typeof value.cron !== "string" || typeof value.time_zone !== "string") {
    return raw(value);
  }
  const { cron, time_zone, missed = "skip", overlap = "skip", ...rest } = value;
  return <>
    <p>{describeSchedule(cron)} · <bdi>{time_zone}</bdi></p>
    <p>{overlap === "allow" ? t("A new item can start while the previous one is open.")
      : overlap === "skip" ? t("Skip the next start if the previous item is still open.") : raw(overlap)}</p>
    <p>{missed === "fire_once" ? t("Catch up once after a missed start.")
      : missed === "skip" ? t("Skip missed starts.") : raw(missed)}</p>
    {Object.entries(rest).filter(([key]) => key !== "type").map(([key, item]) =>
      <p key={key}><bdi>{key}</bdi> · {raw(item)}</p>)}
  </>;
}

type Template = Record<string, unknown>;

function department(value: Template) {
  return isRecord(value.assignee) && value.assignee.type === "department"
    ? value.assignee.id : value.department_id;
}

function retainedFields(previous: Template, next: Template) {
  const replaced = new Set(["title", "goal", "assignee", "department_id", "project_id", "priority",
    "review", "acceptance_criteria", "expected_values", "labels", "resources", "limits"]);
  const retained = Object.fromEntries(Object.entries(previous).filter(([key]) =>
    !replaced.has(key) && !Object.hasOwn(next, key)));
  const { assignee, review } = previous;
  if (isRecord(assignee) && assignee.type === "department" && assignee.role !== undefined
    && isRecord(next.assignee) && next.assignee.type === "department" && next.assignee.id === assignee.id
    && next.assignee.role === undefined) {
    retained["assignee.role"] = assignee.role;
  }
  if (isRecord(review) && review.type === "leader" && review.role !== undefined
    && isRecord(next.review) && next.review.type === "leader" && next.review.role === undefined
    && department(previous) === department(next)) {
    retained["review.role"] = review.role;
  }
  return retained;
}

function settings(values: Template) {
  return Object.entries(values).map(([key, item]) => <p key={key}><bdi>{key}</bdi> · <bdi>{raw(item)}</bdi></p>);
}

function Work({ value, names, coordinator, previous, retained = {}, missingReview }: {
  value: unknown;
  names: Pick<Entry, "assignee_name" | "department_name" | "reviewer_name">;
  coordinator?: boolean;
  previous?: Template;
  retained?: Template;
  missingReview?: boolean;
}) {
  if (!isRecord(value)) return raw(value);
  const { title, goal, assignee, department_id, priority = "normal", review = { type: "none" }, ...rest } = value;
  for (const key of ["acceptance_criteria", "expected_values", "labels", "resources"]) {
    if (previous?.[key] !== undefined) rest[key] ??= [];
  }
  if (previous?.project_id !== undefined) rest.project_id ??= t("None");
  if (previous && department(previous) && !department(value)) rest.department_id = t("None");
  for (const key of ["on_failure", "blocker_failed"]) {
    if (!Object.hasOwn(retained, key)) rest[key] ??= "ask";
  }
  const details: Template = { priority };
  if (!missingReview) {
    details.review = isRecord(review) && review.type === "none" && Object.keys(review).length === 1 ? "none" : review;
  }
  return <>
    <p className="type-body-strong"><bdi>{raw(title)}</bdi></p>
    <p dir="auto">{raw(goal)}</p>
    {department_id !== undefined && <p>{t("Department")} · {target(names.department_name, raw(department_id))}</p>}
    {assignee !== undefined ? <p>{t("Assigned to")} · {target(names.assignee_name, party(assignee))}</p>
      : coordinator !== undefined && <p>{coordinator ? t("The coordinator assigns the work.")
        : t("No one gets this work automatically. The person who set it up is notified.")}</p>}
    {names.reviewer_name && <p>{t("Reviewer")} · <bdi>{names.reviewer_name}</bdi></p>}
    {settings({ ...details, ...rest })}
  </>;
}

function ScheduleFields({ entry, preview }: { entry: Entry; preview: boolean }) {
  const { body, current, trigger_name, trigger_id, next_start, status, delivered_enabled } = entry;
  const { name, enabled, source, template, ...rest } = body;
  const pending = preview && (status === "not_sent" || status === "in_progress");
  const resuming = pending && enabled === true && current?.switched_off;
  const active = pending ? enabled ?? current?.enabled ?? (entry.operation === "createTrigger" ? true : undefined)
    : delivered_enabled;
  const state = (value: unknown) => value === true ? t("On") : value === false ? t("Off") : raw(value);
  const retained = current && isRecord(template) ? retainedFields(current.template, template) : {};
  const workLabel = !current ? t("Work") : template === undefined ? t("Stays as it is") : t("New work");
  return <>
    {trigger_id && <Field label={t("Schedule")}>{target(trigger_name, trigger_id)}</Field>}
    {current?.originator && <Field label={t("Runs on behalf of")}>
      {target(t("Set up by {{name}}", { name: current.originator_name ?? current.originator }), current.originator)}
    </Field>}
    {name !== undefined && <Field label={t("Name")}>{trigger_name
      ? t("From {{before}} to {{after}}", { before: trigger_name, after: raw(name) }) : raw(name)}</Field>}
    {resuming ? <Field label={t("State")}>
      {t("This asks to switch the schedule on. If someone else also switched it off, it stays off until they switch it back on.")}
    </Field> : active !== undefined && <Field label={t("State")}>{pending && current && enabled !== undefined
      ? t("From {{before}} to {{after}}", { before: state(current.enabled), after: state(enabled) }) : state(active)}</Field>}
    {current && source !== undefined && <Field label={t("Current schedule")}><Schedule value={current.source} /></Field>}
    {(source !== undefined || current) && <Field label={current && source !== undefined ? t("New schedule") : t("Schedule")}>
      <Schedule value={source ?? current?.source} />
    </Field>}
    {next_start && active === true && !resuming && <Field label={t("Next start in your time zone")}><time dateTime={next_start}>{localStart(next_start)}</time></Field>}
    {current && template !== undefined && <Field label={t("Current work")}>
      <Work value={current.template} names={current} coordinator={current.has_coordinator} />
    </Field>}
    {(template !== undefined || current) && <Field label={workLabel}>
      <Work value={template ?? current?.template} names={template === undefined && current ? current : entry}
        missingReview={entry.missing_template_fields?.includes("review")}
        coordinator={entry.has_coordinator} previous={template === undefined ? undefined : current?.template} retained={retained} />
    </Field>}
    {Object.keys(retained).length > 0 && <Field label={t("Stays as it is")}>{settings(retained)}</Field>}
    {Object.entries(rest).map(([key, item]) => <Field key={key} label={key}>{raw(item)}</Field>)}
  </>;
}

function AgentFields({ entry }: { entry: Entry }) {
  const { agent, key_id, ...extra } = entry.body;
  if (!isRecord(agent)) return <Field label={t("Agent")}>{raw(entry.body)}</Field>;
  const { access = "owner", scopes = ["work_perform"], owner, ...other } = agent;
  const labels = assignmentLabels();
  return <>
    <Field label={t("Signs in with this agent key")}>{target(entry.key_name, raw(key_id))}</Field>
    <Field label={t("Owner")}>{isRecord(owner) && owner.type === "person" && Object.keys(owner).length === 2
      ? target(t("You"), raw(owner.id)) : raw(owner)}</Field>
    <Field label={t("Who can assign work")}>{access === "owner" || access === "workspace" || access === "department"
      ? labels[access] : raw(access)}</Field>
    <BodyField name="scopes" value={scopes} />
    {Object.entries(other).map(([key, item]) => <BodyField key={key} name={key} value={item} />)}
    {Object.entries(extra).map(([key, item]) => <Field key={key} label={key}>{raw(item)}</Field>)}
  </>;
}

function WorkspaceFields({ entry }: { entry: Entry }) {
  const { coordinator_name: name, current_coordinator_name: previous, current_limits, default_limits } = entry;
  const { coordinator, coordinator_reads_all, limits, ...extra } = entry.body;
  return <>
    {entry.current_coordinator && <Field label={t("Current coordinator")}>{target(previous, entry.current_coordinator)}</Field>}
    {coordinator !== undefined && <Field label={t("Coordinator")}>
      {coordinator === null ? t("The workspace will have no coordinator.") : <>
        {name && <p>{previous ? t("{{name}} replaces {{previous}} as coordinator and can read all work in this workspace.", { name, previous })
          : t("{{name}} will coordinate the team and can read all work in this workspace.", { name })}</p>}
        <bdi>{raw(coordinator)}</bdi>
        {coordinator_reads_all === true && <p>{t("The coordinator and the service that runs it can read all work in this workspace.")}</p>}
      </>}
    </Field>}
    {isRecord(limits) && Object.entries(limits).map(([key, limit]) => {
      const before = current_limits?.[key];
      return <Field key={key} label={limitLabel(key)}>{before === undefined ? raw(limit) : default_limits?.includes(key)
        ? t("From {{before}} (default) to {{after}}", { before, after: raw(limit) })
        : t("From {{before}} to {{after}}", { before, after: raw(limit) })}</Field>;
    })}
    {Object.entries(extra).map(([key, item]) => <Field key={key} label={key}>{raw(item)}</Field>)}
  </>;
}

function Body({ entry, preview }: { entry: Entry; preview: boolean }) {
  switch (entry.operation) {
    case "updateWorkspace": return <WorkspaceFields entry={entry} />;
    case "createAgent": return <AgentFields entry={entry} />;
    case "createTrigger": case "updateTrigger": return <ScheduleFields entry={entry} preview={preview} />;
    default: return Object.entries(fields(entry)).map(([name, value]) => <BodyField key={name} name={name} value={value} />);
  }
}

export function RequestEntry({ entry, number, warning, compact, preview = true }: {
  entry: Entry; number: number; warning?: string; compact?: boolean; preview?: boolean;
}) {
  const { runtime, runtime_id, workspace_id, department_id, department_name, revision, current_revision } = entry;
  const status = {
    not_sent: t("Not sent"), in_progress: t("In progress"), sent: t("Sent"),
    refused: t("Refused"), outcome_unknown: t("Outcome unknown"),
  };
  return <article className={`${ASSISTANT_BOX} p-4 sm:p-5`}>
    <div className="flex flex-wrap items-center justify-between gap-2 type-secondary text-faint">
      <span>{t("Request {{number}}", { number })}</span>
      <span className={entry.status === "sent" ? "text-done" : entry.status === "refused" ? "text-stop" :
        entry.status === "outcome_unknown" ? "text-ask" : undefined}>{status[entry.status]}</span>
    </div>
    <h2 className={compact ? "mt-2 type-assistant-request-title-compact" : "mt-2 type-assistant-request-title"}>{operation(entry)}</h2>
    {hasTemplateProblem(entry) && <div role="alert" className="mt-3 type-body text-ask">
      {entry.missing_template_fields?.map(field => <p key={field}>{field === "review"
        ? t("The new work is missing the required review.")
        : t("The new work is missing the limit for {{limit}}.", { limit: limitLabel(field.slice("limits.".length)) })}</p>)}
      {entry.raised_template_limits?.map(({ key, before, after }) => <p key={key}>
        {t("The limit for {{limit}} would rise from {{before}} to {{after}}.", { limit: limitLabel(key), before, after })}
      </p>)}
      {entry.template_review_changed && <p>{t("The required review would change.")}</p>}
    </div>}
    {warning && <p role="alert" className="mt-3 whitespace-pre-wrap type-body text-ask">{warning}</p>}
    <dl className={compact ? "mt-2 divide-y divide-line [&>div]:grid-cols-[minmax(0,1fr)_minmax(0,2fr)] [&>div]:gap-3" : "mt-3 divide-y divide-line"}>
      {workspace_id && <Field label={entry.workspace_name ? t("Workspace") : t("Workspace ID")}>
        {target(entry.workspace_name, workspace_id)}
      </Field>}
      {runtime && runtime.source !== "missing" && <Field label={t("Computer")}>{runtime.name}</Field>}
      {runtime?.source === "owned" && <Field label={t("Computer ID")}>{runtime.id}</Field>}
      {typeof runtime_id === "string" ? <Field label={entry.runtime_name ? t("Computer") : t("Computer ID")}>
        {target(entry.runtime_name, runtime_id)}
      </Field> : runtime_id && <Field label={t("External computer ID")}>{runtime_id.external_id}</Field>}
      {department_id && department_name && <Field label={t("Current department name")}>{department_name}</Field>}
      {department_id && <Field label={t("Department ID")}>{department_id}</Field>}
      {revision && <Field label={t("Requested revision")}>{revision}</Field>}
      {current_revision && <Field label={t("Current revision")}>{current_revision}</Field>}
      <Body entry={entry} preview={preview} />
    </dl>
  </article>;
}
