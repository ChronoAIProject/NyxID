import { WorkspaceArchiveEffects } from "@/components/shared/workspace-archive-effects";
import { useContext, useEffect, useState, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { toast } from "sonner";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Textarea } from "@/components/ui/textarea";
import { useWorkspaceChange, useWorkspacePages, useWorkspaceRead, type Board, type Session } from "@/hooks/use-assistant-workspaces";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { ApiError } from "@/lib/api-error";
import { getAssistantIdentityRevision, subscribeAssistantIdentity } from "@/lib/assistant/identity";
import { workspaceLabels } from "@/lib/assistant/workspace-labels";
import { workspaceLimit } from "@/lib/assistant/workspace-limit";
import { id, agent, department, mayReceiveWork, member, memberId, workItem, workspace, workspaceId, type Action, type Item } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { CardLanguageContext, useCardTranslation } from "./card-language";
import { DecisionCardInteractionBlocked } from "./decision-card-presentation";
import { deliveryText } from "./workspace-edit";
import { WorkspaceCosts } from "./workspace-costs";
import { DirectoryStatus } from "./workspace-departments";
import { offlineLabel } from "./workspace-map/model";

const preview = z.object({
  workspace: workspaceId, name: z.string(), conversation: z.string(), button: z.boolean(),
  agent: z.object({ id: id("agt"), name: z.string(), revision: z.number().int().positive() }).optional(),
  key: z.string().optional(),
  edit: z.object({
    item: id("wrk"), revision: z.number().int().positive(), title: z.string().optional(), goal: z.string().optional(),
    acceptance_criteria: z.array(z.string()).optional(), restart: z.boolean(),
  }).strict().optional(),
  operation: z.enum(["edit_work", "archive", "restore", "copy", "restart", "remove_agent", "restore_agent"]), member: memberId, item: workItem.optional(),
});
type Operation = z.infer<typeof preview>["operation"];
type Card = { proposal: string; conversation?: string; disabled?: boolean; deny?: () => Promise<unknown>; onResult?: (result: ReactNode) => void };

function Outcome({ error }: { error: unknown }) {
  const { t } = useCardTranslation();
  const code = error instanceof ApiError ? error.errorResponse.error : "";
  return <p role="alert" className="type-secondary text-destructive">
    {code === "copy_reviewer_unavailable"
      ? t("The original reviewer is unavailable. Start a new item from the workspace page instead.")
      : workspaceLimit(code) || t("Check the current workspace and work before trying again.")}
  </p>;
}

function Restored() {
  const { t } = useCardTranslation();
  return <p>{t("Check agent sharing and review any permissions that need confirmation. Send new invitations and ask withdrawn questions again. Schedules resume at the next occurrence.")}</p>;
}

type Choice = { assignee?: string; due_at?: string; goal?: string };
type Review = {
  fromComment?: { assignee: string; text: string };
  edit?: z.infer<typeof preview>["edit"]; workKey?: string;
  target?: z.infer<typeof preview>["agent"]; operation: Operation; item?: Item; board: Board; me?: string | null; busy: boolean;
  send: (choice: Choice) => void; cancel?: ReactNode;
};

function WorkReview({ board, me, item, busy, send, cancel, restart, fromComment }: Review & { item: Item; restart: boolean }) {
  const { t } = useCardTranslation();
  const [checks, setChecks] = useState(0);
  const form = useAppForm({ defaultValues: {
    assignee: fromComment?.assignee ?? "", date: "",
    goal: fromComment ? t("About {{key}} · {{title}}", { key: item.key, title: item.title }) + "\n" + fromComment.text : "",
  } });
  const goal = form.watch("goal");
  const tooLong = Array.from(goal).length > 20000;
  const invalidGoal = fromComment && (!goal.trim() || tooLong);
  const agents = useWorkspacePages({ ...board, view: "agents", filters: { may_start_for: "new" } }, agent, { staleTime: 0 });
  const members = useWorkspacePages({ ...board, view: "members" }, member);
  const departments = useWorkspacePages({ ...board, view: "departments" }, department);
  const { names, people } = workspaceLabels(agents.rows, members.rows, me);
  const choices = agents.rows.filter(a => a.id !== item.reviewer?.id && mayReceiveWork(a) &&
    !(!a.supports_expected_values && item.expected_values?.some(v => v.required)))
    .sort((a,b) => Number(!!a.may_start?.obstacles.length) - Number(!!b.may_start?.obstacles.length));
  const teams = departments.rows.filter(d => d.state === "active" && d.routing !== "unknown");
  const who = restart ? item.assignee?.id : form.watch("assignee");
  const selected = (restart ? agents.rows : choices).find(a => a.id === who);
  const team = teams.find(d => d.id === who);
  const reviewer = item.leader_review ? t("Department lead") : item.reviewer?.id &&
    (names.get(item.reviewer.id) ?? people.get(item.reviewer.id) ?? item.reviewer.id);
  function submit({ date }: { date: string }) {
    if (busy || invalidGoal || (!restart && !selected && !team)) return;
    const time = date ? new Date(date).getTime() : undefined;
    if (time !== undefined && (!Number.isFinite(time) || time <= Date.now())) {
      form.setError("date", { message: t("Choose a future date or leave it blank.") });
      return;
    }
    send(restart ? {} : { assignee: who, due_at: time ? new Date(time).toISOString() : undefined,
      goal: fromComment ? goal : undefined });
  }
  return <form onSubmit={event => void form.handleSubmit(submit)(event)} className="min-w-0 space-y-3 [overflow-wrap:anywhere]">
    <p className="type-body-strong"><bdi>{item.key} · {item.title}</bdi></p>
    {fromComment && <Label className="block space-y-1">
      <span>{t("Goal")}</span>
      <Textarea required rows={5} readOnly={busy} aria-invalid={tooLong} {...form.register("goal")} />
    </Label>}
    {tooLong && <p role="alert" className="type-secondary text-destructive">
      {t("Use at most {{limit}} characters.", { limit: 20000 })}
    </p>}
    <div className="max-h-52 space-y-1 overflow-auto whitespace-pre-wrap type-secondary">
      {!fromComment && <p>{item.goal}</p>}
      {item.acceptance_criteria.map((criterion, index) => <p key={index}>{criterion}</p>)}
      {reviewer && <p>{t("Reviewer: {{name}}", { name: reviewer })}</p>}
      {item.expected_values?.map(v => <p key={v.name}>{v.name} · {v.type}{v.required && " *"} {v.choices?.join(", ")} {v.description}</p>)}
    </div>
    {restart ? <>
      <p className="text-warning">{t("Check what the agent already did. Starting again may repeat those actions.")}</p>
      <p>{selected ? names.get(selected.id) : team?.name ?? who}</p>
    </> : <>
      <p>{t("This creates a separate item without comments, results or parts.")}</p>
      {item.unknown_review && <p className="text-warning">{t("This kind of review cannot be copied.")}</p>}
      <Label className="block space-y-1"><span>{t("Assign to")}</span>
        <NativeSelect required value={selected || team ? who : ""} {...form.register("assignee")}>
          <option value="">{t("Choose a worker")}</option>
          {choices.map(a => <option key={a.id} value={a.id}>{names.get(a.id)}{a.may_start?.obstacles.includes("offline")
            ? " · " + offlineLabel(a.last_seen_at) : a.may_start?.obstacles.includes("paused") ? " · " + t("Paused")
            : a.may_start?.obstacles.includes("disconnected") ? " · " + t("Waiting for a workspace connection")
              : a.may_start?.obstacles.length ? " · " + t("Work may have to wait") : ""}</option>)}
          {teams.map(d => <option key={d.id} value={d.id}>{t("Department · {{name}}", {name: d.name})}</option>)}
        </NativeSelect>
      </Label>
      {who && !selected && !team && agents.isSuccess && !agents.hasNextPage &&
        <p role="alert" className="type-secondary">{t("The assignee is no longer available.")}</p>}
      <Label className="block space-y-1"><span>{t("New due date and time (optional)")}</span>
        <Input type="datetime-local" {...form.register("date")} />
      </Label>
      {form.formState.errors.date && <p role="alert">{form.formState.errors.date.message}</p>}
    </>}
    <DirectoryStatus kind="agents" query={agents} />
    <DirectoryStatus kind="departments" query={departments} />
    {members.hasNextPage && <Button type="button" variant="ghost" onClick={() => void members.fetchNextPage()}>{t("Load more people")}</Button>}
    <WorkspaceCosts board={board} checks={setChecks} owner={selected?.owner} member={me} department={team}
      departmentId={restart ? item.department_id : undefined} item={restart ? item : undefined} />
    <div className="flex flex-wrap gap-2">{cancel}
      <Button type="submit" variant="primary" disabled={busy || checks > 0 || invalidGoal || (!restart && !selected && !team)}>
        {restart ? t("Start again") : t("Create work")}
      </Button>
    </div>
  </form>;
}

function ReviewAction(props: Review) {
  const { t } = useCardTranslation();
  const { operation, item, cancel, busy, send } = props;
  if (operation === "edit_work") {
    const { edit, workKey } = props;
    if (!edit || !workKey) return <Outcome error={null} />;
    return <>
      <p className="type-body-strong"><bdi>{workKey}</bdi> · {t("Revision {{number}}", { number: edit.revision })}</p>
      <div className="max-h-96 space-y-2 overflow-y-auto whitespace-pre-wrap break-words">
        {edit.title != null && <><p className="type-secondary">{t("Title")}</p><p dir="auto">{edit.title}</p></>}
        {edit.goal != null && <><p className="type-secondary">{t("Goal")}</p><p dir="auto">{edit.goal}</p></>}
        {edit.acceptance_criteria && <>
          <p className="type-secondary">{t("Acceptance criteria")}</p>
          {edit.acceptance_criteria.length === 0 ? <p>{t("Remove all acceptance criteria")}</p>
            : <ol className="list-inside list-decimal">{edit.acceptance_criteria.map((text, i) => <li key={i} dir="auto">{text}</li>)}</ol>}
        </>}
      </div>
      {edit.restart && <p className="text-warning">{t("Start again with the new text")}</p>}
      <div className="flex flex-wrap gap-2">{cancel}
        <Button type="button" variant="primary" disabled={busy} onClick={() => send({})}>{t("Save changes")}</Button>
      </div>
    </>;
  }
  if (operation === "restart" || operation === "copy") {
    return item ? <WorkReview {...props} item={item} restart={operation === "restart"} /> : <Outcome error={null} />;
  }
  if (operation === "remove_agent" || operation === "restore_agent") {
    const remove = operation === "remove_agent";
    return props.target ? <>
      <p className="type-body-strong"><bdi>{props.target.name}</bdi></p>
      <p>{remove ? t("Active runs end and open work goes back for reassignment. History and results stay here.")
        : t("Its computer may have to share it again. Previous work stays where it is.")}</p>
      {remove && <p>{t("If this leaves a role vacant, choose a coordinator in Workspace settings or a lead in Departments.")}</p>}
      <div className="flex flex-wrap gap-2">{cancel}
        <Button variant={remove ? "destructive" : "primary"} disabled={busy} onClick={() => send({})}>
          {remove ? t("Remove from workspace") : t("Bring back")}
        </Button>
      </div>
    </> : <Outcome error={null} />;
  }
  const archive = operation === "archive";
  return <>
    {archive ? <WorkspaceArchiveEffects t={t} /> : <Restored />}
    <div className="flex flex-wrap gap-2">{cancel}
      <Button variant={archive ? "destructive" : "primary"} disabled={busy} onClick={() => send({})}>
        {archive ? t("Confirm archive") : t("Restore workspace")}
      </Button>
    </div>
  </>;
}

function PageAction({ board, name, operation, revision, item, me, fromComment }: {
  board: Board; name: string; operation: "archive" | "restore" | "copy"; revision?: number; item?: Item; me?: string | null;
  fromComment?: Review["fromComment"];
}) {
  const { t } = useCardTranslation();
  // A live update must not replace the source revision under an edited goal.
  const [opened, setOpened] = useState<{ item?: Item }>();
  const open = !!opened;
  const submit = useWorkspaceChange(board);
  // The archived list carries no revision. Read it only for the opened row.
  const current = useWorkspaceRead({ ...board, view: "workspace" }, workspace,
    { enabled: open && revision === undefined, staleTime: 0 });
  const reviewed = opened?.item?.revision ?? revision ?? (current.data?.state === "archived" && !current.data.stopped && !current.isError
    ? current.data.revision : undefined);
  const navigate = useNavigate();
  const title = operation === "copy" ? t("Use as new work") : operation === "archive" ? t("Archive workspace") : t("Restore workspace");
  return <>
    <Button type="button" variant={operation === "archive" ? "destructive" : "default"} onClick={() => { submit.reset(); setOpened({ item }); }}>
      {fromComment ? t("Continue as new work") : title}
    </Button>
    <Dialog open={open} onOpenChange={next => { if (!next && !submit.isPending) setOpened(undefined); }}>
      <DialogContent className="max-h-[90dvh] overflow-auto">
        <DialogHeader><DialogTitle>{title} · <bdi>{name}</bdi></DialogTitle></DialogHeader>
        {revision === undefined && current.isFetching ? <p role="status">{t("Loading…")}</p>
          : !reviewed ? <Outcome error={current.error} /> : <ReviewAction operation={operation} board={board} me={me} item={opened?.item} fromComment={fromComment} busy={submit.isPending}
          cancel={<Button type="button" variant="ghost" disabled={submit.isPending} onClick={() => setOpened(undefined)}>{t("Back")}</Button>}
          send={({assignee, due_at, goal}) => {
            const action: Action | undefined = operation === "copy"
              ? (assignee && opened?.item ? { kind: operation, item: opened.item.id, revision: reviewed, assignee, due_at, goal } : undefined)
              : { kind: operation, revision: reviewed };
            if (!action) return;
            submit.mutate(action, { onSuccess: id => {
                setOpened(undefined);
                if (operation === "copy" && id) void navigate({ to: "/assistant/workspaces", search: { workspace: board.workspace, item: id } });
                if (operation === "restore") toast.success(t("Workspace restored."), { description: <Restored /> });
                if (operation === "archive") toast.success(t("Workspace archived."));
              } });
          }} />}
        {submit.isError && <Outcome error={submit.error} />}
      </DialogContent>
    </Dialog>
  </>;
}

export function CopyWork({ board, item, member, fromComment }: {
  board: Board; item: Item; member?: string | null; fromComment?: Review["fromComment"];
}) {
  return item.revision && <PageAction board={board} name={item.key} operation="copy" revision={item.revision} item={item} me={member} fromComment={fromComment} />;
}

export function WorkspaceLifecycle({ board, workspace }: { board: Board; workspace: { name: string; state: string; revision?: number } }) {
  return <PageAction board={board} name={workspace.name} revision={workspace.revision}
    operation={workspace.state === "archived" ? "restore" : "archive"} />;
}

function EditNotice({ board, item, result }: { board: Board; item: string; result: string }) {
  const { t } = useCardTranslation();
  const current = useWorkspaceRead({ ...board, view: "item", item }, workItem, { enabled: false });
  const message = deliveryText(result, t, current.data);
  return message ? <p role="status">{message}</p> : null;
}

function EditDelivery({ board, edit, editKey, result }: {
  board: Board; edit: NonNullable<Review["edit"]>; editKey: string; result: "cannot_hear" | "not_told";
}) {
  const { t } = useCardTranslation();
  useEffect(() => subscribeAssistantIdentity(() => toast.dismiss(editKey)), [editKey]);
  const retry = useWorkspaceChange(board, { editKey, onConfirmed: outcome => {
    const notice = deliveryText(outcome, t);
    if (notice) toast.success(notice, { id: editKey });
    else if (outcome === "told" || outcome === "none") toast.dismiss(editKey);
  } });
  const outcome = retry.data ?? result;
  if (outcome.startsWith("effect:")) return <EditNotice board={board} item={edit.item} result={outcome} />;
  if (outcome === "told" || outcome === "none") return null;
  if (retry.error instanceof ApiError && retry.error.status === 412) return <Outcome error={retry.error} />;
  const restart = edit.restart || outcome === "cannot_hear" || (retry.variables?.kind === "edit_work" && retry.variables.restart);
  return <div className="space-y-2">
    <p role="alert">{outcome === "cannot_hear"
      ? t("The new text was saved. This agent can’t take messages while it works. It will keep using the old text unless you start again.")
      : t("The text was saved, but the agent wasn’t told.")}</p>
    {retry.isError && <Outcome error={retry.error} />}
    <Button type="button" disabled={retry.isPending}
      onClick={() => retry.mutate({ kind: "edit_work", ...edit, restart })}>
      {restart ? t("Start again with the new text") : t("Tell the agent again")}
    </Button>
  </div>;
}

function Done({ row, session, editKey, result }: { row: z.infer<typeof preview>; session: Session; editKey?: string; result?: string }) {
  const { t } = useCardTranslation();
  if (row.operation === "edit_work" && row.edit) {
    const board = { ...session, workspace: row.workspace };
    return <>{result?.startsWith("effect:") && <EditNotice board={board} item={row.edit.item} result={result} />}
      {editKey && (result === "cannot_hear" || result === "not_told") &&
      <EditDelivery board={board} edit={row.edit} editKey={editKey} result={result} />}
      <Link to="/assistant/workspaces" search={{ workspace: row.workspace, item: row.edit.item }}>{t("Open work")}</Link>
    </>;
  }
  if (row.operation === "remove_agent" || row.operation === "restore_agent") {
    return <>{row.operation === "remove_agent" ? t("Agent removed.") : t("Agent restored.")}{" "}
      <Link to="/assistant/workspaces" search={{ workspace: row.workspace }}>{t("Open workspace")}</Link></>;
  }
  return row.operation === "archive" ? t("Workspace archived.")
    : row.operation === "restore" ? <><p>{t("Workspace restored.")}</p><Restored /></>
    : <Link to="/assistant/workspaces" search={{ workspace: row.workspace, item: result ?? row.item?.id }}>{t("Open work")}</Link>;
}

function Decision({ session, proposal, conversation, disabled, deny, onResult }: Card & { session: Session }) {
  const { t, language } = useCardTranslation();
  const [editKey] = useState(() => crypto.randomUUID());
  const query = useWorkspaceRead({ ...session, view: "workspace_action", filters: { proposal } }, preview, { staleTime: Infinity });
  const submit = useWorkspaceChange(session, { editKey, onConfirmed: result => {
    if (!query.data) return;
    const done = <Done row={query.data} session={session} editKey={editKey} result={result} />;
    // A history refresh removes the approval card as soon as the person confirms it.
    const notice = deliveryText(result, t);
    if (deny && notice) toast.success(notice);
    if (deny && (result === "cannot_hear" || result === "not_told")) {
      toast.warning(<CardLanguageContext value={language}>{done}</CardLanguageContext>,
        { id: editKey, duration: Infinity, closeButton: true });
    }
    onResult?.(done);
  } });
  const client = useQueryClient();
  const [declining, decline] = useState(false);
  const [failed, fail] = useState(false);
  const busy = useContext(DecisionCardInteractionBlocked) || disabled || declining || submit.isPending || query.isFetching;
  const cancel = deny && <Button type="button" variant="secondary" disabled={busy} onClick={async () => {
    decline(true);
    try { await deny(); } catch { fail(true); } finally { decline(false); }
  }}>{t("Deny")}</Button>;
  if (query.isPending) return <p role="status">{t("Loading…")}</p>;
  const row = query.data;
  if (!row || query.isError || row.button !== !deny || (row.button && row.conversation !== conversation) || submit.isError)
    return <><Outcome error={submit.error ?? query.error} />{cancel}</>;
  if (submit.isSuccess) return <div role="status"><Done row={row} session={session} editKey={deny ? undefined : editKey} result={submit.data} /></div>;
  return <>
    <p className="type-body-strong"><bdi>{row.name}</bdi></p>
    {failed && <p role="alert">{t("Try again")}</p>}
    <ReviewAction edit={row.edit} workKey={row.key} target={row.agent} operation={row.operation} item={row.item} board={{ ...session, workspace: row.workspace }} me={row.member}
      cancel={cancel} busy={busy} send={fields => submit.mutate({ kind: "workspace_action", proposal, expected: row.operation, ...fields }, {
        onSuccess: () => {
          if (deny) {
            void client.invalidateQueries({ queryKey: nyxBotQueryKeys.history(session.user, row.conversation) });
            void client.invalidateQueries({ queryKey: nyxBotQueryKeys.threads(session.user) });
          }
        },
      })} />
  </>;
}

export function WorkspaceDecision(props: Card) {
  const { language } = useCardTranslation();
  const user = useAuthStore(state => state.user?.id);
  const revision = getAssistantIdentityRevision();
  if (!user) return null;
  return <section lang={language} className="space-y-3 rounded-xl border border-line bg-box p-4 type-body">
    <Decision key={JSON.stringify([user, revision, props.proposal])} session={{ user, revision }} {...props} />
  </section>;
}
