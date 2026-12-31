import { workspaceDate } from "@/lib/assistant/workspace-question";
import { useLayoutEffect, useRef, useState } from "react";
import { ArrowLeft, BadgeCheck, ChevronRight, GitBranch, Play, RotateCcw } from "lucide-react";
import { useUiTranslation, translateUi as t } from "@/i18n/use-ui-translation";
import type { Board } from "@/hooks/use-assistant-workspaces";
import { useWorkflows, type Recent, type WorkflowAction, type WorkflowService } from "@/hooks/use-workflows";
import { approved, hasProof, type Candidate, type Version, type Workflow } from "@/schemas/workspace-contracts";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { NativeSelect } from "@/components/ui/native-select";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_QUIET_BOX, ASSISTANT_ROW_PRESS } from "../ui/surfaces";
import { WorkflowGraph } from "./graph";
import { RunPage } from "./run";
import { ApproveForm, StartForm } from "./forms";
import { nameOf, status, summary, words } from "./words";

type Page = { id?: string; builtin?: string; run?: string; version?: number };
type Open = (page: Page) => void;
type Access = { write: boolean; manage: boolean };
const panel = `${ASSISTANT_BOX} min-w-0 space-y-3 p-4 type-body`;
const row = `${ASSISTANT_ROW_PRESS} flex w-full items-center gap-3 p-4 text-left hover:bg-overlay`;
const hint = "type-secondary text-muted-foreground";
const versionName = (number: number) => t("Version {{number}}", { number });

function RecentRuns({ runs, open }: { runs: Recent[]; open: Open }) {
  return <section className="min-w-0 space-y-3">
    <h3 className="type-assistant-row-title">{t("Recent runs")}</h3>
    {runs.length ? <div className={ASSISTANT_LIST}>
      {runs.map(r => <button type="button" className={row} key={r.work_item_id}
        onClick={() => open({ run: r.work_item_id, id: r.contract_id, version: r.version })}>
        <span className="min-w-0 flex-1">
          <bdi className="block type-body-strong">{r.title}</bdi>
          <span className={hint}>{versionName(r.version)} · {status(r.state)}</span>
        </span>
        <ChevronRight className="size-4 shrink-0 text-faint" />
      </button>)}
    </div> : <p className={hint}>{t("No recent runs.")}</p>}
  </section>;
}

function Promises({ version: v, people }: { version: Version; people: Candidate[] }) {
  const proven = hasProof(v);
  return <section className={panel}>
    <h3 className="flex items-center gap-2 type-assistant-row-title">
      {proven && <BadgeCheck className="size-5 text-done" />}{proven ? t("Proven") : t("No promises proven")}
    </h3>
    {!!v.promises.length && <>
      {!proven && <p className={hint}>{t("Stated by the author")}</p>}
      <ul className="list-disc space-y-2 pl-5">{v.promises.map(p => <li key={p.id}>{words(p.text)}</li>)}</ul>
    </>}
    <p className={hint}>{t("A proof covers how the program works. It cannot tell you how good a review was.")}</p>
    {v.build && <details className="type-secondary text-muted-foreground">
      <summary className="cursor-pointer">{t("Build details")}</summary>
      <p className="mt-2">{nameOf(people, v.build.built_by)} · {workspaceDate(v.build.built_at)}</p>
      <p>{t("Source hash")} <code>{v.build.source_sha256}</code></p>
      <p>{t("Program hash")} <code>{v.build.module_sha256}</code></p>
    </details>}
  </section>;
}

function Rules({ version: v, people, valid }: { version: Version; people: Candidate[]; valid?: boolean }) {
  const { roles, commands, limits } = v.outline;
  const assigned = valid ? v.approval : undefined;
  return <section className={panel}>
    <h3 className="type-assistant-row-title">{t("Roles")}</h3>
    {roles.map(role => <div key={role.name}>
      <p className="type-body-strong">{words(role.name)}</p>
      <p>{words(role.about)}</p>
      {role.person && <p className={hint}>{t("A person must fill this role.")}</p>}
      {!!role.never?.length && <p className={hint}>{t("Separate from {{roles}}", { roles: role.never.map(words).join(", ") })}</p>}
      {role.apart === "owners" && <p className={hint}>{t("Agents must have different owners.")}</p>}
      {assigned && <p className="mt-1 text-violet-deep">{nameOf(people, assigned.roles[role.name])}</p>}
    </div>)}
    {!!commands.length && <h3 className="border-t border-line pt-3 type-assistant-row-title">{t("Check commands")}</h3>}
    {commands.map(c => <p key={c}><code>{c}</code>{assigned && <> · {nameOf(people, { type: "agent", id: assigned.checks[c] })}</>}</p>)}
    <h3 className="border-t border-line pt-3 type-assistant-row-title">{t("Limits")}</h3>
    <p>{t("Up to {{steps}} steps · {{at_once}} at once · {{days}} days", limits)}</p>
  </section>;
}

function Paths({ version: v }: { version: Version }) {
  const { states, steps } = v.outline;
  const describe = (n: number) => {
    const step = steps.find(s => s.number === n);
    if (!step) return t("Details unavailable");
    return [words(step.name), step.run, step.role && words(step.role), step.options?.map(words).join(" / "),
      step.gives?.map(g => g.description || g.name).join(", ")].filter(Boolean).join(" · ");
  };
  return <section className={panel}>
    <h3 className="type-assistant-row-title">{t("What can follow")}</h3>
    <ol className="divide-y divide-line">
      {states.map(s => <li key={s.number} className="space-y-1 py-3">
        <p className="type-body-strong">{words(s.name)}</p>
        {s.steps.map(n => <p key={n}>{describe(n)}</p>)}
        {s.next.map((next, i) => {
          const target = states.find(state => state.number === next.to);
          return <p className={hint} key={i}>
            {next.to <= s.number && <RotateCcw className="mr-1 inline size-3" />}
            {next.when && words(next.when)} → {target ? words(target.name) : t("Details unavailable")}
          </p>;
        })}
        {!s.next.length && <p className={hint}>{t("The workflow ends here.")}</p>}
      </li>)}
    </ol>
  </section>;
}

type Mode = "approve" | "start" | "revoke" | "add";
function Detail({ service, version: v, contract: c, access, open, page }: {
  service: WorkflowService; version: Version; contract?: Workflow; access: Access; open: Open; page: Page;
}) {
  const { people, versions, recent } = service.data!;
  const [example, choose] = useState(0);
  const [mode, edit] = useState<Mode>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const sample = v.examples[example];
  const valid = c && approved(c, v);
  const name = words(c?.name ?? v.outline.name);
  const choices = versions.filter(row => row.contract_id === c?.id);
  const button = mode === "approve" ? t("Approve version") : mode === "start" ? t("Start workflow") :
    mode === "revoke" ? t("Revoke approval") : t("Add to workspace");
  function cancel() { if (!busy) { edit(undefined); setError(undefined); } }
  async function submit(action: WorkflowAction) {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    try {
      const target = await service.change(action);
      edit(undefined);
      if (target) open(action.kind === "start" ? { id: c!.id, run: target, version: v.number } : { id: target });
    } catch {
      setError(t("Couldn’t save this change. Check the details and try again."));
    } finally { setBusy(false); }
  }
  const form = { version: v, submit, cancel, error };
  return <>
    <div className="flex flex-wrap items-center gap-3">
      <div className="min-w-0 flex-1 basis-64">
        <h2 className="type-assistant-section">{name}</h2>
        <p className={hint}>{versionName(v.number)} · {c && !c.built_in ? t("Workspace workflow") : t("Built in")}
          {c && <> · {valid ? t("Approved") : status(v.state)}</>}</p>
      </div>
      {choices.length > 1 && <NativeSelect aria-label={t("Version")} value={v.number}
        onChange={e => open({ ...page, version: Number(e.target.value) })}>
        {choices.map(other => <option value={other.number} key={other.number}>{versionName(other.number)}</option>)}
      </NativeSelect>}
      {access.manage && c?.state === "active" && v.state === "built" && <>
        {valid && <Button variant="deny" onClick={() => edit("revoke")}>{t("Revoke approval")}</Button>}
        <Button variant={valid ? "quiet" : "tint"} onClick={() => edit("approve")}>{valid ? t("Change assignments") : t("Approve")}</Button>
      </>}
      {access.write && valid && <Button onClick={() => edit("start")}><Play />{t("Start workflow")}</Button>}
      {access.write && page.builtin && <Button onClick={() => edit("add")}>{t("Add to workspace")}</Button>}
    </div>
    {!!v.problems?.length && <div role="alert" className={panel}>
      <h3 className="type-assistant-row-title text-stop">{t("What needs fixing")}</h3>
      {v.problems.map((p, i) => <p key={i}><code>{p.file} ({p.line}, {p.column})</code> · {words(p.text)}</p>)}
    </div>}
    <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <div className="min-w-0 space-y-4">
        {sample && <>
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="mr-auto type-assistant-row-title">{t("Example paths")}</h3>
            {v.examples.map((e, i) => <Button key={i} size="sm" aria-pressed={example === i}
              variant={example === i ? "tint" : "quiet"} onClick={() => choose(i)}>
              {e.example === "all_good" ? t("All goes well") : e.example === "changes_once" ? t("One revision") : t("Example")}
            </Button>)}
          </div>
          {sample.graph.contract.hash === v.hash && sample.graph.contract.version === v.number
            ? <WorkflowGraph key={example} graph={sample.graph} people={people} />
            : <p role="alert">{t("Details unavailable")}</p>}
        </>}
        <Paths version={v} />
      </div>
      <div className="min-w-0 space-y-4">
        <Promises version={v} people={people} />
        {c && <RecentRuns runs={recent.filter(r => r.contract_id === c.id)} open={open} />}
        <Rules version={v} people={people} valid={valid} />
      </div>
    </div>
    <Dialog open={!!mode} onOpenChange={visible => { if (!visible) cancel(); }}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto [overflow-wrap:anywhere]">
        <DialogHeader><DialogTitle>{button}</DialogTitle>
          <DialogDescription>{name} · {versionName(v.number)}{service.example && <> · {t("Example only")}</>}</DialogDescription>
        </DialogHeader>
        {mode === "approve" && <ApproveForm {...form} people={people} />}
        {mode === "start" && <StartForm {...form} />}
        {(mode === "add" || mode === "revoke") && <>
          {error && <p role="alert">{error}</p>}
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="quiet" disabled={busy} onClick={cancel}>{t("Back")}</Button>
            <Button variant={mode === "revoke" ? "deny" : "tint"} isLoading={busy}
              onClick={() => void submit(mode === "add" ? { kind: "add", built_in: page.builtin! } :
                { kind: "revoke", id: c!.id, number: v.number })}>{button}</Button>
          </div>
        </>}
      </DialogContent>
    </Dialog>
  </>;
}

export function WorkflowPages({ service, page, open, access, workspace }: {
  service: WorkflowService; page: Page; open: Open; access: Access; workspace: string;
}) {
  const { data, error } = service;
  if (error) return <p role="alert" className={ASSISTANT_QUIET_BOX}>
    {error === "unavailable" ? t("Workflows are not available here.") : t("Couldn’t load workflows.")}{" "}
    <Button variant="quiet" onClick={service.retry}>{t("Retry")}</Button>
  </p>;
  if (!data) return <p role="status">{t("Loading…")}</p>;
  const { contracts, versions, recent, current, library } = data;
  const selected = contracts.find(c => c.id === page.id);
  const builtin = library.find(b => b.key === page.builtin);
  const v = builtin?.version ?? versions.find(v => v.contract_id === selected?.id && v.number === (page.version ?? selected?.newest_version));
  const detail = !!(page.id || page.run || page.builtin);
  const unavailable = <p role="status">{t("Details unavailable")}</p>;
  return <section aria-label={t("Workflows")} className="min-w-0 space-y-5 [overflow-wrap:anywhere]">
    <div className="flex flex-wrap items-center gap-2">
      {detail ? <Button variant="text" className="-ml-2" onClick={() => open(page.run && selected ? { id: selected.id, version: page.version } : {})}>
        <ArrowLeft />{page.run && selected ? words(selected.name) : t("Workflows")}
      </Button> : <h2 className="type-assistant-section">{t("Workflows")}</h2>}
      {service.example && <p className="ml-auto type-secondary text-ask">{t("Example data. Changes stay on this page.")}</p>}
    </div>
    {page.run ? current && current.info.work_item_id === page.run
      ? <RunPage key={page.run} service={service} current={current} workspace={workspace} people={data.people} /> : unavailable
      : detail ? v && (selected || builtin) ? <Detail service={service} version={v} page={page} open={open}
        contract={selected} access={access} key={JSON.stringify([page.id, page.builtin, v.number, v.hash])} /> : unavailable
      : <>
        <div className="grid min-w-0 items-start gap-6 lg:grid-cols-[minmax(0,1fr)_19rem]">
          <div className="min-w-0 space-y-4">
            <p className="type-body text-muted-foreground">{t("See how work moves from one step to the next before you start.")}</p>
            {!contracts.length && <p className={ASSISTANT_QUIET_BOX}>{t("No workflows in this workspace yet.")}</p>}
            {!!contracts.length && <div className={ASSISTANT_LIST}>
              {contracts.map(c => {
                const version = versions.find(v => v.contract_id === c.id && v.number === c.newest_version);
                return <button type="button" key={c.id} className={row} onClick={() => open({ id: c.id })}>
                  <GitBranch className="size-5 shrink-0 text-violet-deep" />
                  <span className="min-w-0 flex-1 space-y-1">
                    <span className="flex flex-wrap items-center gap-2 type-assistant-row-title">
                      <bdi>{words(c.name)}</bdi>
                      <span className={c.approved_version ? "type-secondary text-done" : hint}>
                        {c.approved_version ? t("Version {{number}} approved", { number: c.approved_version }) : t("Not approved")}
                      </span>
                    </span>
                    <span className="block type-body text-muted-foreground">{summary(c, version)}</span>
                    <span className="block type-secondary text-faint">{c.built_in ? t("Built in") : t("Workspace workflow")} · {versionName(c.newest_version)}</span>
                  </span>
                  <ChevronRight className="size-4 shrink-0 text-faint" />
                </button>;
              })}
            </div>}
            {!!library.length && <section className="space-y-3 pt-2">
              <h3 className="type-assistant-row-title">{t("Built-in workflows")}</h3>
              <div className="grid gap-3 sm:grid-cols-2">
                {library.map(b => <button key={b.key} type="button" onClick={() => open({ builtin: b.key })}
                  className={`${panel} ${ASSISTANT_ROW_PRESS} text-left hover:bg-overlay`}>
                  <span className="flex justify-between gap-2 type-assistant-row-title">{words(b.name)}<ChevronRight className="size-4" /></span>
                  <span className="block type-secondary text-muted-foreground">{summary({ built_in: b.key }, b.version)}</span>
                </button>)}
              </div>
            </section>}
          </div>
          <RecentRuns runs={recent} open={open} />
        </div>
      </>}
  </section>;
}

export default function Workflows({ board, role, writable }: { board: Board; role?: string; writable: boolean }) {
  useUiTranslation();
  const [page, open] = useState<Page>({});
  const top = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (top.current && top.current.getBoundingClientRect().top < 0) top.current.scrollIntoView();
  }, [page]);
  const service = useWorkflows(board, page.run);
  const manage = writable && (role === "owner" || role === "admin");
  return <div ref={top}><WorkflowPages workspace={board.workspace} service={service} page={page} open={open}
    access={{ manage, write: manage || (writable && role === "member") }} /></div>;
}
