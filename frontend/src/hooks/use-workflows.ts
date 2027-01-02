import { useQueries, useQueryClient } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { z } from "zod";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { ApiError } from "@/lib/api-error";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { departmentTree } from "@/lib/assistant/department-tree";
import { candidateName, workspaceLabels } from "@/lib/assistant/workspace-labels";
import { workItem, agent, member, department, itemId, type Item } from "@/schemas/assistant_workspaces";
import type { Wait } from "@/schemas/workspace-map";
import { planReturn, releaseFor, builtIn, canHaveQuestion, contract, contractId, entry, graph, run, verification, version,
  type Binding, type Inputs, type Run, type Graph, type Version, type Workflow, type Candidate,
  type Entry, type Verification } from "@/schemas/workspace-contracts";
import { accountKey, guard, workspaceReadOptions, useWorkspaceKey, useWorkspaceRead, useWorkspacePages, useWorkspaceWaits,
  retryWorkspaceRead, type Board } from "./use-assistant-workspaces";

export type Recent = Pick<Run, "work_item_id" | "contract_id" | "version" | "state"> & { title: string; hash?: string };
export type WorkflowData = {
  contracts: Workflow[];
  otherContracts?: Workflow[];
  directoryIncomplete?: boolean;
  versions: Version[];
  library: z.infer<typeof builtIn>[];
  versionReads?: Map<string, { message: string; retry?: () => void }>;
  people: Candidate[];
  recent: Recent[];
  current?: { info: Run; graph: Graph; history: Entry[]; title: string; result?: Item["result"]; version?: Version; waits?: Wait[] };
};
export type WorkflowAction =
  | { kind: "approve"; id: string; number: number; binding: Binding }
  | { kind: "revoke"; id: string; number: number }
  | { kind: "add"; built_in: string }
  | { kind: "publish"; id: string; built_in: string }
  | { kind: "start"; id: string; number: number; needs: Inputs; title?: string };

type Result = { isEnabled: boolean; isSuccess: boolean; isError: boolean; error: unknown;
  interrupted?: boolean; isFetchNextPageError?: boolean; data?: unknown; refetch: () => Promise<unknown> };

type Missing = "workflow" | "version" | "run" | "unavailable";
export type WorkflowError = Missing | "denied" | "incomplete" | "error";

export function workflowError(error: unknown, missing: Missing = "unavailable"): WorkflowError {
  if (error instanceof ApiError) {
    if (error.status === 403) return "denied";
    if (error.status === 404) return missing;
  }
  return "error";
}

export function workflowMessage(error: WorkflowError) {
  switch (error) {
    case "denied": return t("You don’t have access to this workspace or action.");
    case "workflow": return t("Workflow not found.");
    case "version": return t("Version not found.");
    case "run": return t("Run not found.");
    case "unavailable": return t("Workflows are not available here.");
    case "incomplete": return t("The list of choices is incomplete.");
    case "error": return t("Couldn’t load workflows.");
  }
}

export function retryable(error: WorkflowError) {
  return error === "error" || error === "unavailable" || error === "incomplete";
}

// Only a failed cursor can leave earlier pages visible. A refusal or a
// failed refresh of the data itself must still hide cached rows.
function retained(query: Result) {
  const error = query.error;
  return !!query.isFetchNextPageError && !!query.data &&
    (!(error instanceof ApiError) || error.status === 0 || error.status === 429 || error.status >= 500);
}

function loaded<T>(query: Result & { rows: T[] }) {
  return query.isEnabled && (query.isSuccess || retained(query)) ? query.rows : [];
}

function primaryError(issues: WorkflowError[]): WorkflowError {
  return issues.includes("denied") ? "denied" : issues.find(e => e !== "error") ?? "error";
}

function section(missing: Missing, ...queries: Result[]) {
  const active = queries.filter(q => q.isEnabled);
  const errors = active.filter(q => q.isError || q.interrupted);
  if (!errors.length && active.every(q => q.isSuccess)) return;
  const issues = errors.map(q => workflowError(q.error, missing));
  return { loading: !errors.length, error: primaryError(issues), retry: () => errors.forEach(retryWorkspaceRead) };
}
export type Section = ReturnType<typeof section>;

export type ListAction =
  | { kind: "load" | "search"; load: () => void }
  | { kind: "loading" | "searching"; load?: never };

function nextPage(query: ListQuery<unknown> & { isEnabled: boolean; isFetchingNextPage: boolean }) {
  if (!query.isEnabled || !query.hasNextPage || query.isError) return;
  return { load: () => void query.fetchNextPage(), loading: query.isFetchingNextPage };
}

export type WorkflowService = {
  board?: Board;
  member?: string | null;
  questions?: Section;
  roster?: Section;
  history?: Section;
  recent?: Section;
  runVersion?: Section;
  title?: Section;
  directory?: Section;
  versions?: Section;
  moreVersions?: ReturnType<typeof nextPage>;
  moreHistory?: ReturnType<typeof nextPage>;
  moreQuestions?: ReturnType<typeof nextPage>;
  library?: Section;
  moreTemplates?: boolean;
  directoryMore?: ListAction;
  recentMore?: ListAction;
  data?: WorkflowData;
  error?: WorkflowError;
  retry: () => void;
  change: (action: WorkflowAction) => Promise<string | number | undefined>;
  verify: (id: string) => Promise<Verification>;
};

export type Page = { id?: string; builtin?: string; run?: string; version?: number; assign?: string;
  step?: string; example?: "all_good" | "changes_once" };

export type ListQuery<T> = Pick<ReturnType<typeof useWorkspacePages<T>>,
  "data" | "isFetching" | "hasNextPage" | "fetchNextPage" | "isError">;

// A cursor can lead to an empty page or a page of ordinary tasks. Look ahead
// for a matching row, but never scan a whole workspace in the background.
export function useWorkflowList<T>(query: ListQuery<T>, enabled: boolean, matches?: (row: T) => boolean) {
  const [searchFrom, setSearchFrom] = useState(0);
  const pages = (query.data?.pages ?? []).map(p => matches ? p.items.filter(matches) : p.items);
  const match = pages.findIndex((rows, index) => index >= searchFrom && rows.length > 0);
  const visible = Math.max(1, searchFrom, match + 1);
  const next = pages.findIndex((rows, index) => index >= visible && rows.length > 0);
  const { fetchNextPage, isFetching } = query;
  const active = enabled && !query.isError;
  const lookAhead = active && next < 0 && query.hasNextPage;
  const paused = lookAhead && pages.length >= visible + 5;
  useEffect(() => {
    if (lookAhead && !paused && !isFetching) void fetchNextPage({ cancelRefetch: false });
  }, [lookAhead, paused, isFetching, pages.length, fetchNextPage]);
  let more: ListAction | undefined;
  if (active && next >= 0) more = { kind: "load", load: () => setSearchFrom(next) };
  else if (paused) more = { kind: "search", load: () => setSearchFrom(pages.length) };
  else if (lookAhead && match < 0) more = { kind: searchFrom ? "searching" : "loading" };
  return { rows: pages.slice(0, visible).flat(), more, lookingAhead: lookAhead && !paused };
}

function useRoster(...lists: (ListQuery<unknown> & Result)[]): Section {
  const active = lists.filter(q => q.isEnabled);
  const failed = active.filter(q => q.isError || q.interrupted || (q.hasNextPage && (q.data?.pages.length ?? 0) >= 10));
  const denied = failed.some(q => workflowError(q.error) === "denied");
  const fetching = active.some(q => q.isFetching);
  const next = denied || fetching ? undefined : active.find(q => q.hasNextPage && !failed.includes(q));
  const fetchNextPage = next?.fetchNextPage;
  useEffect(() => {
    if (fetchNextPage) void fetchNextPage({ cancelRefetch: false });
  }, [fetchNextPage, next?.data?.pages.length]);
  if (denied) return section("unavailable", ...active);
  if (!failed.length && !fetching && !next && active.every(q => q.isSuccess)) return;
  return { loading: !failed.length || fetching, error: "incomplete", retry: () => failed.forEach(retryWorkspaceRead) };
}

function duplicates(values: string[]) {
  const seen = new Set<string>();
  const repeated = new Set<string>();
  for (const value of values) {
    if (seen.has(value)) repeated.add(value);
    seen.add(value);
  }
  return repeated;
}

function latestRows<T extends { id: string; revision?: number }>(rows: T[]) {
  const latest = new Map<string, T>();
  for (const row of rows) {
    const previous = latest.get(row.id);
    if (!previous || (row.revision ?? 0) >= (previous.revision ?? 0)) latest.set(row.id, row);
  }
  return [...latest.values()];
}

function distinguish(choices: Candidate[]) {
  const names = choices.map(p => p.name);
  const limit = Math.max(...choices.map(p => p.id.length));
  for (let length = 4; length <= limit; length++) {
    const visible = choices.map(p => candidateName(p).replace(/\p{Bidi_Control}/gu, "").replace(/\s+/g, " ").trim());
    const alike = duplicates(visible);
    if (!alike.size) break;
    choices.forEach((p, i) => {
      if (alike.has(visible[i]!)) p.name = names[i] + " · " + p.id.slice(-length);
    });
  }
}

function candidates(members: z.infer<typeof member>[], agents: z.infer<typeof agent>[],
  departments: z.infer<typeof department>[], workspace: string, organization?: string): Candidate[] {
  const labels = workspaceLabels(agents, members, undefined, organization);
  const { roots, memberships } = departmentTree(departments.filter(d => d.state === "active").map(d => ({
    id: d.id, name: d.name, lead: d.leader?.type === "agent" ? d.leader.id : undefined,
    agents: d.members.filter(p => p.type === "agent").map(p => p.id),
  })), new Set(agents.map(a => a.id)));
  const depth = new Map<string, number>();
  let distance = 0;
  for (let level = roots; level.length; level = level.flatMap(b => b.children)) {
    for (const branch of level) depth.set(branch.department.id, distance);
    distance++;
  }
  const names = duplicates([...labels.people.values()]);
  const people = members.map(m => ({
    type: "member" as const, id: m.id, name: labels.people.get(m.id) || t("Name unavailable"),
    role: m.effective_role === "owner" ? t("Owner") : m.effective_role === "admin" ? t("Administrator")
      : m.effective_role === "member" ? t("Member") : undefined,
    eligible: !!m.active && ["member", "admin", "owner"].includes(m.effective_role ?? ""),
  }));
  for (const p of people) {
    if (p.role && names.has(p.name)) p.name += " · " + p.role;
  }
  const eligibleMembers = new Set(people.filter(p => p.eligible).map(p => p.id));
  const workers = agents.map(a => {
    const shared = a.owner.type === "workspace";
    const owner = shared ? labels.lines.get(a.id) : labels.people.get(a.owner.id ?? "");
    const groups = memberships.get(a.id) ?? [];
    return { type: "agent" as const, id: a.id, name: a.name, owner: owner || t("Name unavailable"),
      ownerId: shared ? workspace : a.owner.id,
      eligible: !!owner && (shared || eligibleMembers.has(a.owner.id ?? "")) &&
        !a.removed && !a.switched_off && a.enabled && a.state === "active" &&
        (!a.may_start || (a.may_start.allowed && !a.may_start.obstacles.includes("disconnected"))),
      description: a.description, departments: groups.sort((a, b) => depth.get(b.id)! - depth.get(a.id)!),
      supports: a.supports_expected_values && !a.supports?.includes("expected_values") ? [...a.supports ?? [], "expected_values"] : a.supports, capabilities: a.capabilities };
  });
  const choices = [
    ...people, ...workers,
    ...departments.map(d => ({ type: "department" as const, id: d.id, name: d.name,
      leader: d.leader, members: d.members,
      eligible: d.state === "active" && d.routing !== "unknown" })),
  ];
  distinguish(choices);
  const shown = new Map(choices.map(p => [p.id, p.name]));
  for (const p of workers) p.departments = p.departments.map(d => ({ ...d, name: shown.get(d.id) ?? d.name }));
  return choices;
}

function useGraphVersion(board: Board, g?: Graph) {
  const { id, version: number } = g?.contract ?? {};
  const query = useWorkspaceRead({ ...board, view: "contract_version",
    filters: { contract: id, number: number?.toString() } }, version, { enabled: !!id && !!number && !!g?.nodes.some(node => node.kind === "decide" || node.kind === "work") });
  const v = query.isSuccess ? query.data : undefined;
  const matches = v && v.contract_id === id && v.number === number && v.hash === g?.contract.hash;
  return { version: matches ? v : undefined, state: v && !matches
    ? { loading: false, error: "error" as const, retry: () => void query.refetch() } : section("version", query) };
}

// A contract retains its original built_in key even after a custom
// version is published. Match the version itself before translating choices.
export function fromLibrary(library: WorkflowData["library"], hash: string) {
  return library.some(b => b.version.hash === hash);
}

export function useDecisionRelease(board: Board, item: Item | undefined, enabled: boolean) {
  const runId = enabled && item?.step?.kind === "decide" ? item.step.run_item_id : undefined;
  const map = useWorkspaceRead({ ...board, view: "contract_graph", item: runId }, graph, { enabled: !!runId });
  const g = runId && map.isSuccess && map.data.run?.work_item_id === runId ? map.data : undefined;
  const { version: v } = useGraphVersion(board, g);
  const library = useWorkspacePages({ ...board, view: "built_in_contracts" }, builtIn, { enabled: !!runId });
  return (ask: string, choices?: string[]) => {
    if (!item || !g || !choices) return;
    const number = g.contract.version;
    const nodes = g.nodes.filter(n => n.ask_id === ask && n.work_item_id === item.id && n.state === "waiting");
    const node = nodes.length === 1 ? nodes[0] : undefined;
    if (!node || node.kind !== "decide" || !item.step || item.step.number !== node.number ||
        (item.step.version ?? number) !== number || (node.version ?? number) !== number ||
        (item.step.step != null && node.step != null && item.step.step !== node.step) ||
        ((item.step.step == null || node.step == null) && item.step.name !== node.name) ||
        (item.step.role && node.role !== item.step.role) || choices.length !== node.options?.length ||
        choices.some((choice, i) => choice !== node.options?.[i])) return;
    const step = { ...node, step: node.step ?? item.step.step };
    const replan = v && planReturn(v.outline, step);
    const release = releaseFor(g, step, v);
    const plan = release && replan && choices.includes(replan);
    const failed = node.subject?.of ? g.nodes.filter(check => check.kind === "check" && check.outcome === "failed" &&
      check.subject?.of === node.subject?.of).map(check => check.name) : [];
    return { release, template: fromLibrary(loaded(library), g.contract.hash), replan: plan ? replan : undefined, failed };
  };
}

export function useWorkflows(board: Board, page: Page, work: Item[], organization?: string): WorkflowService {
  const client = useQueryClient();
  const withKey = useWorkspaceKey();
  const { id, run: runId } = page;
  const detail = !!id && !runId;
  const list = !id && !runId && !page.builtin;
  // Details share the directory snapshot for copy names. Only the list looks ahead.
  const contracts = useWorkspacePages({ ...board, view: "contracts" }, contract, { enabled: list || detail || !!runId });
  const directory = useWorkflowList(contracts, list);
  const library = useWorkspacePages({ ...board, view: "built_in_contracts" }, builtIn);
  const templates = useMemo(() => library.isSuccess ? library.data.pages.flatMap(p => p.items) : [],
    [library.data, library.isSuccess]);
  const info = useWorkspaceRead({ ...board, view: "contract_run", item: runId }, run, { enabled: !!runId });
  const selected = useWorkspaceRead({ ...board, view: "contract", filters: { contract: id } }, contract, { enabled: detail });
  const contractRows = list ? loaded({ ...contracts, rows: directory.rows }) :
    detail && selected.isSuccess ? [selected.data] : [];
  const versions = useWorkspacePages({ ...board, view: "contract_versions", filters: { contract: id } }, version, { enabled: detail });
  const number = page.version ?? selected.data?.approved_version ?? selected.data?.newest_version;
  const missing = detail && !!number && !!versions.data && !versions.rows.some(v => v.number === number);
  const older = useWorkspaceRead({ ...board, view: "contract_version", filters: { contract: id, number: number?.toString() } },
    version, { enabled: missing });
  const loadedContracts = loaded(contracts).filter(c => c.workspace_id === board.workspace);
  const known = new Set(loadedContracts.map(c => c.id));
  const recentIds = list && contracts.isSuccess ? [...new Set(work.flatMap(item => item.contract?.contract_id ?? []))] : [];
  const outside = recentIds.flatMap(id => {
    if (known.has(id)) return [];
    const options = workspaceReadOptions({ ...board, view: "contract", filters: { contract: id } }, contract);
    // These reads expire on unmount. Only defer new ones during lookahead.
    return directory.lookingAhead && !client.getQueryState(options.queryKey) ? [] : [{ id, options }];
  });
  const extra = useQueries({ queries: outside.map(row => row.options) });
  const otherContracts = list ? [...loadedContracts.slice(contractRows.length), ...extra.flatMap((q, i) =>
    q.isSuccess && q.data.id === outside[i]?.id && q.data.workspace_id === board.workspace ? [q.data] : [])]
    : loadedContracts.filter(c => !detail || c.id !== id);
  const summaries = list ? contractRows.flatMap(c => {
    const summary = c.approved_version ?? (c.built_in ? c.newest_version : undefined);
    return c.state === "active" && summary
      ? [{ contract: c.id, number: String(summary) }] : [];
  }) : [];
  const reads = useQueries({ queries: summaries.map(filters =>
    workspaceReadOptions({ ...board, view: "contract_version", filters }, version)) });
  const versionReads: NonNullable<WorkflowData["versionReads"]> = new Map();
  const summariesLoaded = reads.flatMap((query, i) => {
    const filters = summaries[i]!;
    if (query.isSuccess && query.data.contract_id === filters.contract && query.data.number === Number(filters.number)) return [query.data];
    const error = workflowError(query.error, "version");
    versionReads.set(filters.contract, {
      message: query.isPending ? t("Loading…") : workflowMessage(error),
      retry: !query.isPending && retryable(error) ? () => void query.refetch() : undefined,
    });
    return [];
  });
  const members = useWorkspacePages({ ...board, view: "members" }, member, { enabled: !!id || !!runId });
  // Only this form of the list says who is connected and may start work for this person.
  const agents = useWorkspacePages({ ...board, view: "agents", filters: id ? { may_start_for: "new" } : undefined }, agent,
    { enabled: !!id || !!runId || contractRows.some(c => !!c.approved_version), ...(id && { staleTime: 0 }) });
  const departments = useWorkspacePages({ ...board, view: "departments" }, department, { enabled: !!id || !!runId });
  const roster = useRoster(agents, members, departments);
  const title = useWorkspaceRead({ ...board, view: "item", item: runId }, workItem, { enabled: !!runId });
  const map = useWorkspaceRead({ ...board, view: "contract_graph", item: runId }, graph, { enabled: !!runId });
  const waits = useWorkspaceWaits(board, !!runId && info.data?.state === "running" && !!map.data?.nodes.some(canHaveQuestion));
  const runVersion = useGraphVersion(board, runId && map.isSuccess ? map.data : undefined);
  // Verification is explicit. It still uses the ordinary scoped, cancellable read.
  const check = useWorkspaceRead({ ...board, view: "contract_verification", item: runId }, verification, { enabled: false });
  const history = useWorkspacePages({ ...board, view: "contract_history", item: runId }, entry, { enabled: !!runId });

  const queries = [selected, versions, older, info, map, ...(page.builtin ? [library] : [])]
    .filter(q => q.isEnabled);
  const failures = queries.filter(q => q.isError && !retained(q));
  const interrupted = queries.some(q => "interrupted" in q && q.interrupted);
  const issues = failures.map(q => workflowError(q.error, q === older ? "version" :
    q === selected || q === versions ? "workflow" : q === library ? "unavailable" : "run"));
  const recent = work.flatMap(item => item.contract ? [{ ...item.contract, work_item_id: item.id, title: item.title }] : []);
  const rows = !detail ? [] : missing && older.data ? [older.data, ...versions.rows] : versions.rows;
  const mismatch = contractRows.some(c => c.workspace_id !== board.workspace || (detail && c.id !== id)) ||
    rows.some(v => v.contract_id !== id) || (missing && older.data && older.data.number !== number) ||
    (runId && info.data && info.data.work_item_id !== runId) ||
    (runId && title.isSuccess && title.data.id !== runId);
  const authorityGuard = guard(board, true);
  return {
    directoryMore: directory.more, board, questions: section("unavailable", waits),
    directory: section("unavailable", contracts), library: section("unavailable", library),
    moreTemplates: library.hasNextPage, moreHistory: nextPage(history), moreQuestions: nextPage(waits),
    versions: section("workflow", versions), moreVersions: nextPage(versions), roster,
    history: section("run", history), title: section("run", title), runVersion: runVersion.state,
    retry: () => { for (const q of failures.length ? failures : queries) retryWorkspaceRead(q); },
    error: issues.length || mismatch || interrupted ? primaryError(issues) : undefined,
    data: queries.some(q => !q.isSuccess && !retained(q)) ? undefined : {
      contracts: contractRows, otherContracts, versionReads, library: templates, recent,
      directoryIncomplete: !contracts.isSuccess || contracts.hasNextPage || contracts.interrupted ||
        (!list && !known.has((runId ? info.data?.contract_id : id) ?? "")),
      versions: list ? summariesLoaded : rows,
      people: candidates(latestRows(loaded(members)), latestRows(loaded(agents)), latestRows(loaded(departments)), board.workspace, organization),
      current: info.data && map.data && {
        info: info.data, graph: map.data, history: loaded(history), version: runVersion.version,
        waits: loaded(waits),
        result: title.isSuccess && info.data.state === "stopped" && title.data.contract?.hash === info.data.hash &&
          title.data.contract.contract_id === info.data.contract_id && title.data.contract.state === "stopped"
          ? title.data.result : undefined,
        title: title.isSuccess && title.data.title.trim() ? title.data.title : t("Run details"),
      },
    },
    async verify(item) {
      authorityGuard();
      if (item !== runId || !itemId.safeParse(item).success) throw new Error();
      const [latest, layout] = await Promise.all([info.refetch({ throwOnError: true }), map.refetch({ throwOnError: true })]);
      if (!latest.data || latest.data.work_item_id !== item || layout.data?.run?.work_item_id !== item ||
          latest.data.head.number !== layout.data.run.head || latest.data.hash !== layout.data.contract.hash) throw new Error();
      authorityGuard();
      const result = await check.refetch({ throwOnError: true });
      authorityGuard();
      if (!result.data) throw new Error();
      return result.data;
    },
    async change(command) {
      authorityGuard();
      const digest = bytesToHex(sha256(new TextEncoder().encode(JSON.stringify([board.user, board.workspace, command]))));
      const result = await withKey(digest, async key => {
        const raw = await assistantJson("/assistant/nyxagent/workspaces", {
          method: "POST", body: { workspace: board.workspace, key, action: { kind: "workflow", command } },
          authorityGuard, reportErrors: false,
        });
        authorityGuard();
        if (command.kind === "publish") return z.object({ number: z.int().positive() }).parse(raw).number;
        if (command.kind === "add") return z.object({ id: contractId }).parse(raw).id;
        if (command.kind === "start") return z.object({ id: itemId }).parse(raw).id;
        z.object({ ok: z.literal(true) }).parse(raw);
      }, command.kind === "add" || command.kind === "publish" || command.kind === "start" ? digest : undefined);
      await client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace] });
      authorityGuard();
      return result;
    },
  };
}
