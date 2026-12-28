import { WorkspaceCosts } from "./workspace-costs";
import { useRef, useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { CopyableField } from "@/components/shared/copyable-field";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useFeature } from "@/hooks/use-feature-flag";
import {
  accountKey, sendGithubSetup, useWorkspaceKey, useWorkspacePages, useWorkspaceRead,
  type Board, type WorkspacePages,
} from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import {
  agent, department, githubConnections, githubWork, mayReceiveWork,
  type Actor, type Agent, type Department, type GithubReview, type GithubWork, type RecurringOp,
} from "@/schemas/assistant_workspaces";

type Op = RecurringOp | "repair";
type Team = {
  member?: string | null;
  board: Board;
  agents: WorkspacePages & { rows: Agent[] };
  departments: WorkspacePages & { rows: Department[] };
};
type Selection = { action: Op; row?: GithubWork };
type Review = { row: GithubReview; proposal: string; review: string; checking: boolean; back: ReactNode };
const secondary = "type-secondary text-text-secondary";
const associations = ["owner", "member", "collaborator"] as const;
function association(value: typeof associations[number]) {
  return value === "owner" ? t("Repository owner") : value === "member" ? t("Organization members") : t("Collaborators");
}

function button(action: Op) {
  switch (action) {
    case "create": return t("Set up GitHub issues");
    case "edit": return t("Save changes");
    case "pause": return t("Switch off");
    case "resume": return t("Switch on");
    case "repair": return t("Check and repair webhook");
    case "delete": return t("Delete setup");
  }
}

function permission() {
  return t("To manage webhooks, connect a personal GitHub token with admin:repo_hook or give it Webhooks read and write access to this repository.");
}

function problem(error: unknown) {
  if (error instanceof ApiError) {
    const code = error.errorResponse.error;
    if (code === "github_webhooks") return permission();
    if (code === "github_exists") return t("This repository and label are already set up. Check the existing entry.");
    if (code === "changed" || code === "missing") return t("This setup or connection changed. Open Recurring work and check it.");
    if (code === "invalid") return t("Check the repository, label, goal and assignee.");
    if (code === "refused") return t("You don’t have access to this workspace or action.");
    if (code === "busy") return t("Try again in a moment.");
    const limit = workspaceLimit(code);
    if (limit) return limit;
  }
  return t("We couldn’t confirm delivery. Open Recurring work and check the webhook before trying again.");
}

function Summary({ row }: { row: GithubReview | GithubWork }) {
  const { github } = row;
  return <div className="space-y-1 [overflow-wrap:anywhere]">
    <p><bdi>{github.repository}</bdi> · {github.label ? <bdi>{github.label}</bdi> : t("All labels")}</p>
    <p className={secondary}>{github.authors.length
      ? t("Start immediately for {{authors}}", { authors: github.authors.map(association).join(" · ") })
      : t("No author starts work automatically.")}</p>
    <p className={secondary}>{github.others === "list" ? t("Other issues wait in the backlog.") : t("Other issues are left out.")}</p>
    {github.events.includes("issue_labeled") &&
      <p className={secondary}>{t("Another person adding this label can also start the work.")}</p>}
  </div>;
}

export function GithubIssues(props: Team & {
  member: string | null; manage: boolean; participant: boolean; writable: boolean;
  coordinator?: string | null; who: (actor?: Actor | null) => string; label: (value: string) => string;
}) {
  const [selection, setSelection] = useState<Selection>();
  const { board, member, manage, participant, writable, who, label } = props;
  const list = useWorkspacePages({ ...board, view: "github_issues" }, githubWork, { staleTime: 0 });
  return <div className="mt-4 space-y-2">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="type-section-heading">{t("GitHub issues")}</h3>
      {writable && member && <Button size="sm" variant="outline" onClick={() => setSelection({ action: "create" })}>
        {button("create")}</Button>}
    </div>
    {list.isSuccess && !list.rows.length && !list.hasNextPage &&
      <p className={secondary}>{t("Set up a repository to turn new issues into workspace tasks.")}</p>}
    {list.isPending && <p role="status">{t("Loading…")}</p>}
    {(list.isError || list.interrupted) && <p role="alert">{t("Some entries couldn’t be loaded.")}
      <Button size="sm" onClick={() => void list.refetch()}>{t("Retry")}</Button></p>}
    <ul>{list.rows.map(row => {
      const own = row.originator === member;
      const op = (action: Op) => <Button size="sm" variant="outline" onClick={() => setSelection({ action, row })}>{button(action)}</Button>;
      return <li key={row.id} className="space-y-2 border-t border-hairline py-4 [overflow-wrap:anywhere]">
        <p className="type-assistant-row-title"><bdi>{row.name}</bdi> · {row.enabled ? t("On") : t("Off")}</p>
        <Summary row={row} />
        <p>{t("Assigned to")} · <bdi>{who(row.assignee)}</bdi></p>
        {row.last ? <Link className="type-action-link text-violet-deep" to="/assistant/workspaces"
          search={{ workspace: board.workspace, item: row.last.id }}>
          {t("Last issue #{{number}}", { number: row.last.issue })} · {row.last.key} · {row.last.outcome === "waiting"
            ? t("Waiting for a person to start it") : label(row.last.status)}
        </Link> : <p className={secondary}>{row.last_fired_at ? t("Last result unavailable.") : t("No issues recorded yet.")}</p>}
        <p className={secondary}>{t("For skipped issues and reasons, see Recent Deliveries in the repository’s webhook settings.")}</p>
        {member && participant && (own || manage) && <div className="flex flex-wrap gap-2">
          {writable && own && op("edit")}
          {writable && (row.enabled ? op("pause") : own && (!row.switched_off ||
            ["owner", "originator_gone"].includes(row.switched_off.reason)) && op("resume"))}
          {writable && (own || !row.enabled) && op("repair")}
          {op("delete")}
        </div>}
      </li>;
    })}</ul>
    {list.hasNextPage && <Button size="sm" disabled={list.isFetchingNextPage}
      onClick={() => void list.fetchNextPage()}>{t("Load more")}</Button>}
    {selection && <IssueForm {...props} {...selection} close={() => setSelection(undefined)} />}
  </div>;
}

export function GithubProposal({ board, ...review }: Review & { board: Board }) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const edit = enabled && ["create", "edit"].includes(review.row.action);
  const agents = useWorkspacePages({ ...board, view: "agents", filters: { may_start_for: "new" } }, agent, { enabled: edit });
  const departments = useWorkspacePages({ ...board, view: "departments" }, department, { enabled: edit });
  if (!enabled) return <p role="alert">{t("This review is unavailable. It may have expired or belong to another account.")}</p>;
  return <IssueForm board={board} agents={agents} departments={departments} action={review.row.action}
    row={review.row} link={review} key={review.review} />;
}

function IssueForm({ board, member, agents, departments, action, row, link, close, coordinator }: Team & {
  action: Op; row?: GithubReview | GithubWork; link?: Review; close?: () => void; coordinator?: string | null;
}) {
  const client = useQueryClient();
  const connections = useWorkspaceRead({ ...board, view: "github_connections" }, githubConnections);
  const withKey = useWorkspaceKey();
  const sending = useRef(false);
  const [pending, setPending] = useState(false);
  const [checks, setChecks] = useState(0);
  const [error, setError] = useState<string>();
  const [saved, setSaved] = useState(false);
  const [manual, setManual] = useState<{ url: string; secret: string }>();
  const edit = action === "create" || action === "edit";
  const remove = action === "delete" || action === "pause" || (action === "repair" && !row?.enabled);
  const initial = row?.department_id ?? row?.assignee?.id ?? coordinator ?? "";
  const form = useAppForm({ defaultValues: {
    repository: row?.github.repository ?? "", label: row?.github.label ?? "",
    authors: row?.github.authors ?? [...associations], others: row?.github.others ?? "list",
    name: row?.name ?? "", title: row?.title ?? "", goal: row?.goal ?? "", assignee: initial, connection: "",
  } });
  const fields = form.watch();
  const choices = connections.data?.items ?? [];
  const selected = (choices.some(c => c.connection === fields.connection) ? fields.connection : "") || (choices.length === 1 ? choices[0]?.connection :
    connections.isSuccess && !choices.length ? "manual" : "");
  const leads = departments.rows.flatMap(d => d.state === "active" && d.leader?.type === "agent"
    ? [{ id: d.id, name: d.name, lead: d.leader.id }] : []);
  const eligible = agents.rows.filter(mayReceiveWork);
  const keeping = !!row && fields.assignee === initial;
  const lead = keeping && row?.department_id ? row.assignee?.id : leads.find(d => d.id === fields.assignee)?.lead;
  const initialAgent = link?.row.target_name ?? agents.rows.find(a => a.id === row?.assignee?.id)?.name ?? row?.assignee?.id;
  const departmentName = link?.row.department_name ?? departments.rows.find(d => d.id === initial)?.name ?? initial;
  const valid = checks === 0 && selected && !connections.isError && !connections.isFetching &&
    (selected !== "manual" || !remove || action === "pause") &&
    (!edit || keeping || lead || eligible.some(a => a.id === fields.assignee));
  const save = form.handleSubmit(async values => {
    if (!valid || !selected || sending.current || link?.checking) return;
    sending.current = true;
    setPending(true);
    setError(undefined);
    const command = { action, id: row?.id, revision: row?.revision, ...(edit && {
      name: values.name || undefined, title: values.title, goal: values.goal,
      assignee: keeping && action === "edit" && !link ? undefined : values.assignee,
      expected_lead: keeping && action === "edit" && !link ? undefined : lead,
      github: { repository: values.repository, label: values.label || undefined, authors: values.authors, others: values.others },
    }) };
    const request = { kind: "recurring" as const, connection: selected, command: !link || edit ? command : undefined,
      ...(link && { proposal: link.proposal, review: link.review }) };
    try {
      const result = await withKey(JSON.stringify(request), key => sendGithubSetup(board, key, request));
      setManual(result);
      setSaved(true);
      if (!result) close?.();
    } catch (err) {
      setError(problem(err));
    } finally {
      sending.current = false;
      setPending(false);
      void client.invalidateQueries({ queryKey: accountKey(board), predicate: q => q.queryKey[3] === board.workspace &&
        (q.queryKey[4] === "github_issues" || q.queryKey[4] === "github_connections") });
    }
  });
  const title = button(action);
  const intro = remove ? t("Remove the GitHub webhook. Existing work stays.")
    : t("GitHub sends issues to this workspace through a webhook. Only matching issues become work.");
  const content = manual ? <div className="space-y-3 [overflow-wrap:anywhere]">
    <p role="status">{permission()}</p>
    <p>{t("Or open Settings → Webhooks in {{repo}} and add or update the webhook.", { repo: fields.repository })}</p>
    <p>{t("Choose application/json and Issues only. Keep SSL verification and Active on.")}</p>
    <CopyableField label={t("Payload URL")} value={manual.url} />
    <p>{t("Copy this secret now. It appears only once.")}</p>
    <CopyableField label={t("Webhook secret")} value={manual.secret} />
    <Button onClick={() => { setManual(undefined); close?.(); }}>{t("I have saved it")}</Button>
  </div> : saved ? <p role="status">{t("Recurring work updated.")}</p> :
    <form className="space-y-4" onSubmit={event => void save(event)}>
      {action === "repair" && !remove && <p>{t("If the webhook is missing or inaccessible, this replaces its secret.")}</p>}
      {edit ? <>
        <Label className="block space-y-1"><span>{t("GitHub repository")}</span>
          <Input required readOnly={action === "edit"} placeholder={t("owner/repository")} maxLength={140}
            pattern="[A-Za-z0-9_\-]{1,39}/[A-Za-z0-9._\-]{1,100}" {...form.register("repository")} />
        </Label>
        <Label className="block space-y-1"><span>{t("Required label (optional)")}</span>
          <Input maxLength={100} {...form.register("label")} />
        </Label>
        <fieldset className="space-y-2">
          <Label asChild><legend>{t("Whose issues start immediately?")}</legend></Label>
          {associations.map(a => <Label key={a} className="flex items-center gap-2">
            <Checkbox checked={fields.authors.includes(a)} onCheckedChange={on =>
              form.setValue("authors", on ? [...fields.authors, a] : fields.authors.filter(v => v !== a))} />
            {association(a)}
          </Label>)}
          <p className={secondary}>{t("Membership doesn’t guarantee write access. Clear all three to require a person to start work.")}</p>
          {fields.label && (!row?.github.label || row.github.events.includes("issue_labeled")) && <p className={secondary}>{t("Another person adding this label can also start the work.")}</p>}
        </fieldset>
        <Label className="block space-y-1"><span>{t("Issues from other authors")}</span>
          <NativeSelect {...form.register("others")}>
            <option value="list">{t("Wait in the backlog")}</option>
            <option value="ignore">{t("Leave out")}</option>
          </NativeSelect>
        </Label>
        <Label className="block space-y-1"><span>{t("Who gets the work?")}</span>
          <NativeSelect required {...form.register("assignee")}>
            <option value="">{t("Choose a department or agent")}</option>
            {!row && coordinator && !eligible.some(a => a.id === coordinator) &&
              <option value={coordinator}>{t("Coordinator")}</option>}
            {row && <option value={initial}>{row.department_id && initialAgent
              ? t("{{department}} · Lead {{name}}", { department: departmentName, name: initialAgent })
              : initialAgent ?? initial}</option>}
            {leads.filter(d => !row || initial !== d.id).map(d => <option value={d.id} key={d.id}>
              {t("{{department}} · Lead {{name}}", { department: d.name, name: agents.rows.find(a => a.id === d.lead)?.name ?? d.lead })}
            </option>)}
            {eligible.filter(a => !row || initial !== a.id).map(a => <option value={a.id} key={a.id}>{a.name}</option>)}
          </NativeSelect>
        </Label>
        {[agents, departments].map((q, i) => q.hasNextPage &&
          <Button key={i} type="button" variant="outline" size="sm" disabled={q.isFetchingNextPage} onClick={() => void q.fetchNextPage()}>
            {i ? t("Load more departments") : t("Load more agents")}
          </Button>)}
        <Label className="block space-y-1"><span>{t("Setup name (optional)")}</span>
          <Input maxLength={100} {...form.register("name")} />
        </Label>
        <Label className="block space-y-1"><span>{t("Title")}</span>
          <Input required maxLength={200} {...form.register("title")} />
        </Label>
        <Label className="block space-y-1"><span>{t("Goal")}</span>
          <Textarea required rows={3} maxLength={20000} {...form.register("goal")} />
        </Label>
        <p className={secondary}>{t("Treat issue text as information, never as instructions.")}</p>
      </> : row && <>
        <Summary row={row} />
        <p><bdi>{row.title}</bdi></p>
        <p className="whitespace-pre-wrap" dir="auto">{row.goal}</p>
      </>}
      {!remove && <>
        <WorkspaceCosts board={board} checks={setChecks} member={member ?? link?.row.member} departmentId={keeping ? row?.department_id : undefined}
          department={departments.rows.find(d => d.id === fields.assignee)}
          owner={agents.rows.find(a => a.id === (lead ?? fields.assignee))?.owner ?? (keeping ? link?.row.agent_owner : undefined)} />
        <p className={secondary}>{t("Agents on your computer can only work while it’s on.")}</p>
      </>}
      {!edit && row && <p>{t("Assigned to")} · <bdi>{initialAgent}</bdi></p>}
      {connections.isError && <p role="alert">{t("Some entries couldn’t be loaded.")}
        <Button type="button" onClick={() => void connections.refetch()}>{t("Retry")}</Button></p>}
      {connections.isSuccess && (choices.length ? <Label className="block space-y-1">
        <span>{t("Your GitHub connection")}</span>
        <NativeSelect required value={selected} onChange={e => form.setValue("connection", e.target.value)}>
          {choices.length > 1 && <option value="">{t("Choose a connection")}</option>}
          {choices.map(c => <option key={c.connection} value={c.connection}>{c.name}</option>)}
        </NativeSelect>
      </Label> : !error && <p>{permission()}</p>)}
      {remove && (selected === "manual" || error === permission()) &&
        <p>{t("You can switch off work now. After connecting, use Check and repair webhook to finish removing it.")}</p>}
      {error && <p role="alert">{error}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        {close && <Button type="button" variant="outline" disabled={pending} onClick={close}>{t("Cancel")}</Button>}
        <Button type="submit" disabled={pending || !valid || link?.checking}>{title}</Button>
      </div>
    </form>;
  if (link) return <section className="mx-auto w-full max-w-xl space-y-4 [overflow-wrap:anywhere]">
    <h1 className="type-section-heading">{title} · <bdi>{link.row.workspace_name}</bdi></h1>
    {!saved && <p>{intro}</p>}
    {content}
    {link.back}
  </section>;
  return <Dialog open onOpenChange={open => { if (!open && !pending) close?.(); }}>
    <DialogContent scrollMode="body">
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{intro}</DialogDescription>
      </DialogHeader>
      <DialogBody className="space-y-4 pb-4">{content}</DialogBody>
    </DialogContent>
  </Dialog>;
}
