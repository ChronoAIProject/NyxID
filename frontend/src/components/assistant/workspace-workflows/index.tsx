import { useSearch, useNavigate } from "@tanstack/react-router";
import { WorkspaceStreamStatus } from "../workspace-stream-status";
import { SectionState } from "./section";
import { workspaceDate } from "@/lib/assistant/workspace-question";
import { workflowAssignments } from "@/lib/assistant/workflow-assignments";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, BadgeCheck, ChevronRight, GitBranch, Play, RotateCcw } from "lucide-react";
import { useUiTranslation, translateUi as t } from "@/i18n/use-ui-translation";
import { retryWorkspaceRead, useWorkspaceStream, type Board, type LiveState, type WorkspacePages } from "@/hooks/use-assistant-workspaces";
import { ApiError } from "@/lib/api-error";
import type { Item } from "@/schemas/assistant_workspaces";
import { retryable, workflowError, workflowMessage, useWorkflowList, useWorkflows, type ListAction, type ListQuery, type Page, type Recent, type WorkflowAction, type WorkflowData, type WorkflowService } from "@/hooks/use-workflows";
import { approved, hasProof, provenPromises, knownStep, knownInput, supported, type Candidate, type Version, type Workflow } from "@/schemas/workspace-contracts";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { NativeSelect } from "@/components/ui/native-select";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_QUIET_BOX, ASSISTANT_ROW_PRESS } from "../ui/surfaces";
import { WorkflowGraph } from "./graph";
import { checksBy, copyId, templateCatalog, type Catalog } from "./catalog";
import { RunPage } from "./run";
import { ApproveForm, StartForm, type Draft } from "./forms";
import { choiceLabel, isolate, labels, promiseHeading, other, nameOf, status, summary, words } from "./words";

type Open = (page: Page) => void;
type Access = { write: boolean; manage: boolean };
const panel = `${ASSISTANT_BOX} min-w-0 space-y-3 p-4 type-body`;
const row = `${ASSISTANT_ROW_PRESS} flex w-full items-center gap-3 p-4 text-left hover:bg-overlay`;
const hint = "type-secondary text-muted-foreground";
const versionName = (number: number) => t("Version {{number}}", { number });

function ListFooter({ list, empty, more }: { list: "workflows" | "runs"; empty: boolean; more?: ListAction }) {
  if (!more) return empty && <p className={list === "runs" ? hint : ASSISTANT_QUIET_BOX}>
    {list === "runs" ? t("No recent runs.") : t("No workflows in this workspace yet.")}
  </p>;
  if (more.kind === "loading") return <p role="status" className={hint}>{t("Loading…")}</p>;
  return <>
    {empty && more.kind === "search" && <p role="status" className={hint}>
      {list === "runs" ? t("No runs found so far. There are more pages to check.")
        : t("No workflows found so far. There are more pages to check.")}
    </p>}
    <Button variant="quiet" isLoading={more.kind === "searching"} onClick={more.load}>
      {more.kind === "load" ? t("Load more") : t("Check for more results")}
    </Button>
  </>;
}

function RecentRuns({ runs, open, state, more, from, data, catalog }: {
  data: WorkflowData; catalog: Catalog; from?: Page; runs: Recent[]; open: Open;
  state: WorkflowService["recent"]; more?: ListAction;
}) {
  const { contracts, otherContracts } = data;
  return <section className="min-w-0 space-y-3">
    <h3 className="type-assistant-row-title">{t("Recent runs")}</h3>
    <SectionState section={state} label={t("Recent runs")} />
    {!!runs.length && <div className={ASSISTANT_LIST}>
      {runs.map(r => {
        const title = contracts.find(c => c.id === r.contract_id) ?? otherContracts?.find(c => c.id === r.contract_id);
        const match = catalog.match(r.hash)?.version;
        return <button type="button" className={row} key={r.work_item_id} data-workflow-row={r.work_item_id}
          onClick={() => open({ ...from, run: r.work_item_id })}>
          <span className="min-w-0 flex-1">
            <bdi className="block type-body-strong">{r.title}</bdi>
            <span className="block type-secondary text-muted-foreground">
              {title ? <><bdi>{r.hash ? catalog.runName({ name: title.name, hash: r.hash }) : title.name}</bdi> {copyId(data, title)}</>
                : r.contract_id}
            </span>
            <span className={hint}>{versionName(r.version)}{match && <> · {match.label}</>} · {status(r.state)}</span>
          </span>
          <ChevronRight className="size-4 shrink-0 text-faint" />
        </button>;
      })}
    </div>}
    {!state && <ListFooter list="runs" empty={!runs.length} more={more} />}
  </section>;
}

function Promises({ version: v, people, template }: { version: Version; people: Candidate[]; template: boolean }) {
  const proven = hasProof(v);
  const checked = provenPromises(v);
  const count = checked.length;
  const mixed = count > 0 && count < v.promises.length;
  return <section className={panel}>
    <h3 className="flex items-center gap-2 type-assistant-row-title">
      {proven && <BadgeCheck className="size-5 text-done" />}{proven ? t("Proven") : mixed ? t("{{proven}} of {{total}} promises proven", { proven: count, total: v.promises.length }) : t("Rules not proven")}
    </h3>
    {!!v.promises.length && <>
      {!proven && !mixed && <p className={hint}>{t("Written by the author, not checked automatically.")}</p>}
      <ul className="list-disc space-y-2 pl-5">{v.promises.map(p => {
        const verified = checked.includes(p);
        const heading = verified && promiseHeading(p);
        return <li key={p.id}>
          {heading ? <>
            <h4 className="type-body-strong">{heading}</h4>
            <details className="type-secondary text-muted-foreground">
              <summary className="cursor-pointer">{t("What exactly is proven")}</summary>
              <p lang="en">{p.text}</p>
            </details>
          </> : <bdi>{verified && template ? words(p.text) : p.text}</bdi>}
          {!proven && <span className={`block type-secondary ${verified ? "text-done" : "text-muted-foreground"}`}>
            {verified ? t("Proven") : t("Not proven")}
          </span>}
        </li>;
      })}</ul>
    </>}
    <p className={hint}>{t("A proof checks that the workflow follows the step order and rules above. It cannot judge the quality of anyone's writing, source code, or review.")}</p>
    {v.build && <details className="type-secondary text-muted-foreground">
      <summary className="cursor-pointer">{t("Build details")}</summary>
      <p className="mt-2"><bdi>{nameOf(people, v.build.built_by)}</bdi> · {workspaceDate(v.build.built_at)}</p>
      <p>{t("Source hash")} <code>{v.build.source_sha256}</code></p>
      <p>{t("Program hash")} <code>{v.build.module_sha256}</code></p>
    </details>}
  </section>;
}

function Rules({ version: v, people, valid, template }: { template: boolean; version: Version; people: Candidate[]; valid?: boolean }) {
  const label = labels(template);
  const { roles, commands, limits, needs } = v.outline;
  const assigned = valid ? v.approval : undefined;
  return <section className={panel}>
    {!!needs.length && <>
      <h3 className="type-assistant-row-title">{t("Start inputs")}</h3>
      <ul className="list-disc space-y-2 pl-5">{needs.map(need => <li key={need.name}>
        <bdi>{label(need.about || need.name)}</bdi>
        {!knownInput(need.type) && <> · {other(need.type)}</>}
        {!need.required && <> · {t("Optional")}</>}
        {need.choices && <p className={hint}>{need.choices.map(c => isolate(label(c))).join(" / ")}</p>}
      </li>)}</ul>
    </>}
    <h3 className="type-assistant-row-title">{t("Roles")}</h3>
    {roles.map(role => <div key={role.name}>
      <p className="type-body-strong"><bdi>{label(role.name)}</bdi></p>
      <p>{label(role.about)}</p>
      {role.person && <p className={hint}>{t("A person must fill this role.")}</p>}
      {!!role.never?.length && <p className={hint}>{t("Cannot be the same person or agent as {{roles}}.", { roles: role.never.map(r => isolate(label(r))).join(", ") })}</p>}
      {role.apart === "owners" && !!role.never?.length && <p className={hint}>{t("Cannot belong to the same person as {{roles}}.", { roles: role.never.map(r => isolate(label(r))).join(", ") })}</p>}
      {assigned && <p className="mt-1 text-violet-deep"><bdi>{nameOf(people, assigned.roles[role.name])}</bdi></p>}
    </div>)}
    {!!commands.length && <h3 className="border-t border-line pt-3 type-assistant-row-title">{t("Automated checks")}</h3>}
    {commands.map(c => <p key={c}><code>{c}</code>{assigned && <> · <bdi>{nameOf(people, { type: "agent", id: assigned.checks[c] })}</bdi></>}</p>)}
    <h3 className="border-t border-line pt-3 type-assistant-row-title">{t("Limits")}</h3>
    <p>{t("Up to {{steps}} steps · {{at_once}} at once · {{days}} days", limits)}</p>
  </section>;
}

function Paths({ version: v, template }: { version: Version; template: boolean }) {
  const label = labels(template);
  const { states, steps } = v.outline;
  const describe = (n: number) => {
    const step = steps.find(s => s.number === n);
    if (!step) return t("Details unavailable");
    return [isolate(label(step.name)), !knownStep(step.kind) && other(step.kind), step.run, step.role && isolate(label(step.role)), step.options?.map(c => choiceLabel(c, template)).join(" / "),
      step.release && step.options?.includes(step.release) && t("Continues with {{choice}}", { choice: choiceLabel(step.release, template) }),
      step.gives?.length && t("Produces {{names}}", { names: step.gives.map(g => isolate(label(g.description || g.name))).join(" · ") })].filter(Boolean).join(" · ");
  };
  return <section className={panel}>
    <h3 className="type-assistant-row-title">{t("How steps move forward")}</h3>
    <ol className="divide-y divide-line">
      {states.map(s => <li key={s.number} className="space-y-1 py-3">
        <p className="type-body-strong"><bdi>{label(s.name)}</bdi></p>
        {s.steps.map(n => <p key={n}>{describe(n)}</p>)}
        {s.next.map((next, i) => {
          const target = states.find(state => state.number === next.to);
          return <p className={hint} key={i}>
            {next.to <= s.number && <RotateCcw className="mr-1 inline size-3" />}
            {!target ? t("Details unavailable") : next.when
              ? <><bdi>{label(next.when)}</bdi> → <bdi>{label(target.name)}</bdi></>
              : t("Next, {{state}}", { state: isolate(label(target.name)) })}
          </p>;
        })}
        {!s.next.length && <p className={hint}>{t("The workflow ends here.")}</p>}
      </li>)}
    </ol>
  </section>;
}

type Mode = WorkflowAction["kind"];
type Pending = { mode: Mode; assign?: string };
type Destination = { place: string; assign?: string; success: (kind: Mode, target?: string | number) => void; failure: (kind: Mode, e: unknown) => void };

// A live approval revision, another page or the list can replace Detail while
// its request is still in flight. `place` names the workspace, person, workflow
// and version, so each version has one lock for as long as the pages are open.
function useChanges(change: WorkflowService["change"]) {
  const destination = useRef<Destination | null>(null);
  const locks = useRef(new Map<string, Pending>());
  const [pending, show] = useState(new Map<string, Pending>());
  function listen(page: Destination) {
    destination.current = page;
    return () => { destination.current = null; };
  }
  // `sent` runs wherever the person is by then. The version is locked until it has run.
  async function send(place: string, assign: string | undefined, action: WorkflowAction, sent: () => void) {
    if (locks.current.has(place)) return;
    locks.current.set(place, { mode: action.kind, assign });
    show(new Map(locks.current));
    function current() {
      const page = destination.current;
      return page?.place === place && page.assign === assign ? page : undefined;
    }
    try {
      const target = await change(action);
      sent();
      current()?.success(action.kind, target);
    } catch (e) {
      current()?.failure(action.kind, e);
    } finally {
      locks.current.delete(place);
      show(new Map(locks.current));
    }
  }
  return { listen, pending, send, busy: (place: string) => locks.current.has(place) };
}

function Detail({ service, version: v, contract: c, access, open, page, catalog, suggested, draft, save, keepVersion, changes, place }: {
  changes: ReturnType<typeof useChanges>; place: string;
  catalog: Catalog; suggested?: Map<string, string>;
  draft?: Draft; save: (changes: Draft, submitted?: Draft) => void; keepVersion: (number: number) => void;
  service: WorkflowService; version: Version; contract?: Workflow; access: Access; open: Open; page: Page;
}) {
  const { people, versions, recent } = service.data!;
  const example = Math.max(0, v.examples.findIndex(e => e.example === page.example));
  const available = v.state === "built" && supported(v);
  const canApprove = available && access.manage && c?.state === "active";
  const prepared = canApprove ? suggested : undefined;
  const pending = changes.pending.get(place);
  const busy = !!pending;
  const [mode, edit] = useState<Mode | undefined>(pending && pending.assign === page.assign
    ? pending.mode : prepared ? "approve" : undefined);
  function begin(mode: Mode) {
    setError(undefined);
    setField(undefined);
    if (page.id && !page.version) keepVersion(v.number);
    edit(mode);
  }
  const [error, setError] = useState<string>();
  const [field, setField] = useState<{ path: string; roleConflict: boolean }>();
  const sample = v.examples[example];
  const valid = c && approved(c, v);
  const archived = c && c.state !== "active";
  // Guild omits all reviewed templates when the profile is switched off.
  const reviewedOff = v.outline.reviewed && !service.library && !service.moreTemplates && !catalog.reviewed;
  const canStart = available && access.write && valid && !reviewedOff;
  // Someone else can approve another version or archive the workflow meanwhile.
  if (!busy && ((mode === "start" && !canStart) || (mode === "approve" && !canApprove))) edit(undefined);
  const entry = catalog.match(v.hash);
  const template = !!entry;
  const name = c && c.name !== v.outline.name ? c.name : labels(template)(v.outline.name);
  const choices = versions.filter(row => row.contract_id === c?.id);
  const suffix = c && workflowSuffix(service.data!, c, valid ? v : undefined);
  const match = entry?.version;
  const upgrade = c && available && !archived && access.write && !service.moreVersions && !service.versions &&
    match?.chain.slice(match.number).reverse().find(b => b.version.state === "built" && supported(b.version) &&
      !choices.some(row => row.state === "built" && row.hash === b.version.hash));
  if (mode === "publish" && !busy && !upgrade) edit(undefined);
  const publish = upgrade && t("Add template version {{number}}", {
    number: match!.chain.indexOf(upgrade) + 1,
  });
  const button = mode === "approve" ? t("Approve version") : mode === "start" ? t("Start workflow") :
    mode === "revoke" ? t("Revoke approval") : mode === "publish" && publish ? publish : t("Add to workspace");
  function close(target?: Page) {
    edit(undefined);
    setError(undefined);
    setField(undefined);
    if (target) open(target);
    else if (page.assign) open({ ...page, assign: undefined });
  }
  function cancel() { if (!changes.busy(place)) close(); }
  async function submit(action: WorkflowAction) {
    if (!available || changes.busy(place) || (action.kind === "approve" || action.kind === "revoke" ? !access.manage : !access.write) ||
        (action.kind === "approve" && (!canApprove || service.roster)) || (action.kind === "start" && !canStart)) return;
    setError(undefined);
    setField(undefined);
    await changes.send(place, page.assign, action, () => {
      if (action.kind === "approve" && draft?.approve) save({ approve: undefined }, draft);
      if (action.kind === "start" && draft?.start) save({ start: undefined }, draft);
    });
  }
  useLayoutEffect(() => changes.listen({
    place, assign: page.assign,
    success(kind, target) {
      if (typeof target === "number") return close({ id: c!.id, version: target });
      close(!target ? undefined : kind === "start" ? { id: c!.id, run: target, version: v.number } : { id: target });
    },
    failure(kind, e) {
      if (kind !== mode) return;
      const error = e instanceof ApiError ? e : undefined;
      const problems = error && "problems" in error.errorResponse ? error.errorResponse.problems : undefined;
      if (Array.isArray(problems) && typeof problems[0]?.path === "string") {
        setField({ path: problems[0].path, roleConflict: error?.errorResponse.error === "not_independent" });
      }
      setError(error?.status === 404 ? t("Workflows are not available here.") :
        error?.errorResponse.error === "not_independent" ? t("Choose someone independent of the other role.") :
        error?.status === 403 ? t("You don’t have access to this workspace or action.") :
        t("Couldn’t save this change. Check the details and try again."));
    },
  }));
  const form = { version: v, template, submit, cancel, busy, error, field: field?.path, roleConflict: field?.roleConflict, draft,
    onEdit: (changes: Draft) => {
      save(changes);
      setField(undefined);
      setError(undefined);
    } };
  const displayVersion = versionName(c ? v.number : match?.number ?? v.number);
  return <>
    <div className="flex flex-wrap items-center gap-3">
      <div className="min-w-0 flex-1 basis-64">
        <h2 tabIndex={-1} className="type-assistant-section"><bdi>{name}</bdi></h2>
        {suffix && <p className={hint}>{suffix}</p>}
        <p className={hint}>{displayVersion} · {c && match ? match.label : c && !c.built_in ? t("Custom workflow") : t("From a template")}
          {c && <> · {archived ? status(c.state) : valid ? t("Approved") : !access.manage && v.state === "built" ? t("Waiting for an administrator to approve") : status(v.state)}</>}</p>
      </div>
      {choices.length > 1 && <NativeSelect data-workflow-version aria-label={t("Version")} value={v.number}
        onChange={e => open({ id: page.id, version: Number(e.target.value) })}>
        {choices.map(other => <option value={other.number} key={other.number}>{versionName(other.number)}</option>)}
      </NativeSelect>}
      {service.moreVersions && <Button variant="quiet" isLoading={service.moreVersions.loading}
        onClick={service.moreVersions.load}>{t("Load more versions")}</Button>}
      {upgrade && <Button variant="quiet" onClick={() => begin("publish")}>{publish}</Button>}
      {canApprove && service.roster?.error !== "denied" && <>
        {valid && <Button variant="deny" onClick={() => begin("revoke")}>{t("Revoke approval")}</Button>}
        <Button variant={valid ? "quiet" : "tint"} onClick={() => begin("approve")}>{valid ? t("Change assignments") : t("Approve")}</Button>
      </>}
      {canStart && <Button onClick={() => begin("start")}><Play />{t("Start workflow")}</Button>}
      {valid && access.write && reviewedOff && <p className={hint}>
        {t("Reviewed workflows are unavailable here. You can’t start this version.")}
      </p>}
      {available && access.write && page.builtin && <Button onClick={() => begin("add")}>{t("Add to workspace")}</Button>}
    </div>
    <SectionState section={page.builtin ? service.library : service.versions} label={t("Version")} />
    <SectionState section={service.roster} label={t("Roles")} />
    {!!v.problems?.length && <div role="alert" className={panel}>
      <h3 className="type-assistant-row-title text-stop">{t("What needs fixing")}</h3>
      {v.problems.map((p, i) => <p key={i}><code>{p.file} ({p.line}, {p.column})</code> · <bdi>{p.text}</bdi></p>)}
    </div>}
    <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <div className="min-w-0 space-y-4">
        {sample && <>
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="mr-auto type-assistant-row-title">{t("Example paths")}</h3>
            {v.examples.map((e, i) => <Button key={i} size="sm" aria-pressed={example === i}
              variant={example === i ? "tint" : "quiet"} onClick={() => open({ ...page, step: undefined,
                example: e.example === "changes_once" ? "changes_once" : "all_good" })}>
              {e.example === "all_good" ? t("All goes well") : e.example === "changes_once" ? t("One revision") : t("Example")}
            </Button>)}
          </div>
          {sample.graph.contract.hash === v.hash && sample.graph.contract.version === v.number
            ? <WorkflowGraph template={template} templateNumber={c ? undefined : match?.number} key={example}
              step={prepared ? undefined : page.step} onStep={step => open({ ...page, step })} graph={sample.graph} version={v} people={people} />
            : <p role="alert">{t("Details unavailable")}</p>}
        </>}
        <Paths version={v} template={template} />
      </div>
      <div className="min-w-0 space-y-4">
        <Promises template={template} version={v} people={people} />
        {c && <RecentRuns data={service.data!} catalog={catalog} from={{ ...page, version: v.number }} state={service.recent} more={service.recentMore} runs={recent.filter(r => r.contract_id === c.id)} open={open} />}
        <Rules template={template} version={v} people={people} valid={valid} />
      </div>
    </div>
    <Dialog open={!!mode} onOpenChange={visible => { if (!visible) cancel(); }}>
      <DialogContent className="bg-panel md:max-h-[90dvh] [overflow-wrap:anywhere]">
        <DialogHeader><DialogTitle>{button}</DialogTitle>
          <DialogDescription><bdi>{name}</bdi>{suffix && <> · {suffix}</>} · {displayVersion}
            {c && match && <> · {match.label}</>}</DialogDescription>
        </DialogHeader>
        {mode === "approve" && !valid && <p>{t("New runs will use version {{number}}. Runs already in progress keep their version.", { number: v.number })}</p>}
        {mode === "approve" && <ApproveForm {...form} people={people} roster={service.roster} prepared={prepared} />}
        {mode === "start" && <StartForm {...form} />}
        {(mode === "add" || mode === "publish" || mode === "revoke") && <>
          <p className="type-body">{mode === "publish"
            ? t("The new version will wait for approval. Current approval and runs stay in place.")
            : mode === "revoke"
            ? t("Members will no longer be able to start new runs of this version. Runs already in progress keep going.")
            : t("Add this template to the workspace so an administrator can assign roles and approve it.")}</p>
          {error && <p role="alert">{error}</p>}
          <DialogFooter className="bg-panel">
            <Button variant="quiet" disabled={busy} onClick={cancel}>{t("Back")}</Button>
            <Button variant={mode === "revoke" ? "deny" : "tint"} isLoading={busy}
              disabled={mode === "publish" && !upgrade}
              onClick={() => {
                if (mode === "add") void submit({ kind: "add", built_in: page.builtin! });
                if (mode === "revoke") void submit({ kind: "revoke", id: c!.id, number: v.number });
                if (mode === "publish" && upgrade) void submit({ kind: "publish", id: c!.id, built_in: upgrade.key });
              }}>{button}</Button>
          </DialogFooter>
        </>}
      </DialogContent>
    </Dialog>
  </>;
}

function workflowSuffix(data: WorkflowData, c: Workflow, approvedVersion?: Version) {
  const checks = approvedVersion?.approval?.checks;
  return [checks && checksBy(data.people, Object.values(checks)), copyId(data, c, !checks)].filter(Boolean).join(" · ");
}

function WorkflowRow({ workflow: c, data, catalog, open }: {
  workflow: Workflow; data: WorkflowData; catalog: Catalog; open: Open;
}) {
  const { versions, versionReads } = data;
  const number = c.approved_version ?? (c.built_in ? c.newest_version : undefined);
  const v = versions.find(v => v.contract_id === c.id && v.number === number);
  const pending = versionReads?.get(c.id);
  const { version: template, builtin } = catalog.match(v?.hash) ?? {};
  const valid = approved(c, v);
  const suffix = workflowSuffix(data, c, valid ? v : undefined);
  const newer = valid && c.newest_version > c.approved_version!;
  return <>
    <button type="button" className={row} data-workflow-row={c.id} onClick={() => open({ id: c.id, version: valid ? c.approved_version : pending ? undefined : c.newest_version })}>
    <GitBranch className="size-5 shrink-0 text-violet-deep" />
    <span className="min-w-0 flex-1 space-y-1">
      <span className="flex flex-wrap items-center gap-2 type-assistant-row-title">
        <bdi>{builtin?.name === c.name ? words(c.name) : c.name}</bdi>
        {suffix && <span className={hint}>{suffix}</span>}
        <span className={valid && !newer ? "type-secondary text-done" : hint}>
          {pending?.message ?? (c.state !== "active" ? status(c.state) : newer
            ? t("Version {{approved}} approved · Latest version {{latest}}", { approved: c.approved_version, latest: c.newest_version })
            : valid ? t("Version {{number}} approved", { number: c.approved_version }) : t("Not approved"))}
        </span>
      </span>
      <span className="block type-body text-muted-foreground">{summary(builtin?.key, v)}</span>
      <span className="block type-secondary text-faint">{template?.label ?? (c.built_in ? t("From a template") : t("Custom workflow"))} · {versionName(v?.number ?? c.newest_version)}</span>
    </span>
    <ChevronRight className="size-4 shrink-0 text-faint" />
    </button>
    {pending?.retry && <Button variant="quiet" onClick={pending.retry}>{t("Retry")}</Button>}
  </>;
}

type PageProps = {
  live: Exclude<LiveState, "refused">;
  service: WorkflowService; page: Page; open: Open; access: Access; workspace: string;
};

export function WorkflowPages(props: PageProps) {
  const { workspace, page, service, access } = props;
  const key = [workspace, service.board?.user, service.board?.revision, page.id, page.builtin, page.run, access];
  const changes = useChanges(service.change);
  const library = service.data?.library;
  const catalog = useMemo(() => templateCatalog(library ?? []), [library]);
  return <WorkflowContent key={JSON.stringify(key)} {...props} changes={changes} catalog={catalog} />;
}

function WorkflowContent({ service, page, open, access, workspace, live, changes, catalog }: PageProps & {
  changes: ReturnType<typeof useChanges>; catalog: Catalog;
}) {
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  // A direct link can omit the version. Once editing begins, a publication
  // must not redirect the form to a different version.
  const [implicitVersion, keepVersion] = useState<number>();
  const { data, error } = service;
  if (error) return <>
    {(page.id || page.run || page.builtin) && <Button variant="text" onClick={() => open({})}><ArrowLeft />{t("Workflows")}</Button>}
    <p role="alert" className={ASSISTANT_QUIET_BOX}>
      {workflowMessage(error)}{" "}
      {retryable(error) && <Button variant="quiet" onClick={service.retry}>{t("Retry")}</Button>}
    </p>
  </>;
  if (!data) return <p role="status">{t("Loading…")}</p>;
  const { contracts, versions, recent, current, library } = data;
  const selected = contracts.find(c => c.id === page.id);
  const builtin = library.find(b => b.key === page.builtin);
  const v = builtin?.version ?? versions.find(v => v.contract_id === selected?.id && v.number === (page.version ?? implicitVersion ?? selected?.approved_version ?? selected?.newest_version));
  const suggested = access.manage && v && page.version === v.number ? workflowAssignments(page.assign, v.outline) : undefined;
  const draftKey = JSON.stringify([v?.number, v?.hash, suggested ? page.assign : null]);
  const detail = !!(page.id || page.run || page.builtin);
  const fromDetail = page.run && current && current.info.contract_id === page.id;
  const unavailable = <p role="status">{t("Details unavailable")}</p>;
  return <section aria-label={t("Workflows")} className="min-w-0 space-y-5 [overflow-wrap:anywhere]">
    <div className="flex flex-wrap items-center justify-between gap-3">
      {detail ? <Button variant="text" className="-ml-2" onClick={() => open(fromDetail ? { id: page.id, version: page.version, example: page.example } : {})}>
        <ArrowLeft /><bdi>{fromDetail ? catalog.runName(current.graph.contract) : t("Workflows")}</bdi>
      </Button> : <h2 tabIndex={-1} className="type-assistant-section outline-none">{t("Workflows")}</h2>}
      <WorkspaceStreamStatus live={live} />
    </div>
    {page.run ? current && current.info.work_item_id === page.run
      ? <RunPage key={page.run} catalog={catalog} step={page.step} onStep={step => open({ ...page, step })} service={service} current={current} workspace={workspace} people={data.people} /> : unavailable
      : detail ? v && (selected || builtin) ? <Detail service={service} catalog={catalog} suggested={suggested} version={v} page={page} open={open}
        contract={selected} access={access} draft={drafts[draftKey]} keepVersion={keepVersion} changes={changes}
        place={JSON.stringify([workspace, service.board?.user, page.id, page.builtin, v.number])}
        save={(changes, submitted) => setDrafts(all => {
          const current = all[draftKey];
          if (submitted && submitted !== current) return all;
          return { ...all, [draftKey]: { ...current, ...changes } };
        })}
        key={JSON.stringify([v.number, v.hash, v.approval?.revision, selected?.state, page.assign])} /> : unavailable
      : <>
        <div className="grid min-w-0 items-start gap-6 lg:grid-cols-[minmax(0,1fr)_19rem]">
          <div className="min-w-0 space-y-4">
            <p className="type-body text-muted-foreground">{t("See how work moves from one step to the next before you start.")}</p>
            <SectionState section={service.directory} label={t("Workflows")} />
            {!!contracts.length && <div className={ASSISTANT_LIST}>
              {contracts.map(c => <WorkflowRow data={data} catalog={catalog} key={c.id} workflow={c} open={open} />)}
            </div>}
            {!service.directory && <ListFooter list="workflows" empty={!contracts.length} more={service.directoryMore} />}
            <SectionState section={service.library} label={t("Templates you can add")} />
            {!!library.length && <section className="space-y-3 pt-2">
              <h3 className="type-assistant-row-title">{t("Templates you can add")}</h3>
              <div className="grid gap-3 sm:grid-cols-2">
                {catalog.chains.map(chain => {
                  const newest = chain.at(-1)!;
                  function entry(b: typeof newest, number: number) {
                    return <button key={b.key} type="button" data-workflow-row={b.key} onClick={() => open({ builtin: b.key })}
                      className={`${panel} ${ASSISTANT_ROW_PRESS} w-full text-left hover:bg-overlay`}>
                      <span className="flex justify-between gap-2 type-assistant-row-title"><bdi>{words(b.name)}</bdi><ChevronRight className="size-4" /></span>
                      {chain.length > 1 && <span className="block type-secondary">{versionName(number)}</span>}
                      <span className="block type-secondary text-muted-foreground">{summary(b.key, b.version)}</span>
                    </button>;
                  }
                  return <div key={newest.key} className="min-w-0 space-y-2">
                    {entry(newest, chain.length)}
                    {chain.length > 1 && <details className="space-y-2">
                      <summary className="cursor-pointer type-action-link text-violet-deep">{t("Earlier versions")}</summary>
                      {chain.slice(0, -1).map((b, i) => entry(b, i + 1))}
                    </details>}
                  </div>;
                })}
              </div>
            </section>}
          </div>
          <RecentRuns data={data} catalog={catalog} state={service.recent} more={service.recentMore} runs={recent} open={open} />
        </div>
      </>}
  </section>;
}

export default function Workflows({ board, role, member, writable, work, initial, organization }: {
  board: Board; organization?: string; role?: string; member: string | null; writable: boolean;
  work: WorkspacePages & ListQuery<Item>; initial?: string | null;
}) {
  useUiTranslation();
  const { contract, builtin, version, run, step, example, assign } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const navigate = useNavigate();
  const page: Page = { id: contract, version, builtin, run, step, example, assign };
  const open = (next: Page) => {
    void navigate({ to: "/assistant/workspaces", replace: (!!step && !next.step) || (!!assign && !next.assign),
      search: { workspace: board.workspace, workflows: 1, contract: next.id, version: next.version,
        builtin: next.builtin, run: next.run, step: next.step, example: next.example, assign: next.assign } });
  };
  const top = useRef<HTMLDivElement>(null);
  const previous = useRef<Page>({});
  const live = useWorkspaceStream(board, initial);
  const runs = useWorkflowList(work, !run && !builtin, item => !!item.contract && (!contract || item.contract.contract_id === contract));
  const service = useWorkflows(board, page, work.isError && !work.isFetchNextPageError ? [] : runs.rows, organization);
  // A list can paint before its rows. Restore the specific trigger when its
  // section is ready, without taking focus again on a background refresh.
  const focused = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    const root = top.current;
    const key = JSON.stringify([contract, version, builtin, run]);
    if (!root || focused.current === key || !service.data) return;
    const prior = previous.current;
    const returning = !run && (contract ? prior.id === contract && prior.run : !builtin && (prior.id || prior.builtin || prior.run));
    if (returning && (returning === prior.run ? work.isPending :
      returning === prior.builtin ? service.library?.loading : service.directory?.loading)) return;
    const rows = root.querySelectorAll<HTMLButtonElement>("[data-workflow-row]");
    const switching = contract && contract === prior.id && !run && !prior.run && version !== prior.version;
    const target = (switching ? root.querySelector<HTMLSelectElement>("[data-workflow-version]") :
      Array.from(rows).find(b => b.dataset.workflowRow === returning)) ?? root.querySelector("h2");
    if (!target) return;
    previous.current = page;
    focused.current = key;
    if (!step) {
      const versions = target.closest("details");
      if (versions) versions.open = true;
      target.focus();
    }
  });
  if (live === "refused") return <p role="alert">{t("You don’t have access to this workspace or action.")}</p>;
  const manage = writable && (role === "owner" || role === "admin");
  const recent = work.isPending || work.isError
    ? { loading: work.isPending, error: workflowError(work.error), retry: () => retryWorkspaceRead(work) } : undefined;
  return <div ref={top}><WorkflowPages live={live} workspace={board.workspace} service={{ ...service, member, recentMore: runs.more, recent }} page={page} open={open}
    access={{ manage, write: manage || (writable && role === "member") }} /></div>;
}
