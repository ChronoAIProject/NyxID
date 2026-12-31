import type { ReactNode } from "react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { WorkspaceRequest } from "@/schemas/workspace-request";
import { ASSISTANT_BOX } from "./ui/surfaces";

type Entry = WorkspaceRequest["requests"][number];

function operation(entry: Entry) {
  switch (entry.operation) {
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

export function RequestEntry({ entry, number, warning, compact }: { entry: Entry; number: number; warning?: string; compact?: boolean }) {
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
      {department_name && <Field label={t("Current department name")}>{department_name}</Field>}
      {department_id && <Field label={t("Department ID")}>{department_id}</Field>}
      {revision && <Field label={t("Requested revision")}>{revision}</Field>}
      {current_revision && <Field label={t("Current revision")}>{current_revision}</Field>}
      {Object.entries(fields(entry)).map(([name, value]) => <BodyField key={name} name={name} value={value} />)}
    </dl>
  </article>;
}
