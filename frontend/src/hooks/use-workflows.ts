import { useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { ApiError } from "@/lib/api-error";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { workspaceLabels } from "@/lib/assistant/workspace-labels";
import { workItem, agent, member, department, itemId, type Item } from "@/schemas/assistant_workspaces";
import { releaseFor, builtIn, contract, contractId, entry, graph, run, verification, version,
  type Binding, type Inputs, type Run, type Graph, type Version, type Workflow, type Candidate,
  type Entry, type Verification } from "@/schemas/workspace-contracts";
import { accountKey, guard, useWorkspaceKey, useWorkspaceRead, useWorkspacePages, retryWorkspaceRead,
  type Board, type WorkspacePages } from "./use-assistant-workspaces";

export type Recent = Pick<Run, "work_item_id" | "contract_id" | "version" | "state"> & { title: string };
export type WorkflowData = {
  contracts: Workflow[];
  versions: Version[];
  library: { key: string; name: string; version: Version }[];
  people: Candidate[];
  recent: Recent[];
  current?: { info: Run; graph: Graph; history: Entry[]; title: string; version?: Version };
};
export type WorkflowAction =
  | { kind: "approve"; id: string; number: number; binding: Binding }
  | { kind: "revoke"; id: string; number: number }
  | { kind: "add"; built_in: string }
  | { kind: "start"; id: string; number: number; needs: Inputs; title?: string };

type Result = { isEnabled: boolean; isSuccess: boolean; isError: boolean; error: unknown;
  interrupted?: boolean; refetch: () => Promise<unknown> };

function section(...queries: Result[]) {
  const active = queries.filter(q => q.isEnabled);
  const errors = active.filter(q => q.isError || q.interrupted);
  if (!errors.length && active.every(q => q.isSuccess)) return;
  const unavailable = errors.some(q => q.error instanceof ApiError && q.error.status === 404);
  return { loading: !errors.length, unavailable, retry: () => errors.forEach(retryWorkspaceRead) };
}
export type Section = ReturnType<typeof section>;

export type WorkflowService = {
  board?: Board;
  roster?: Section;
  history?: Section;
  recent?: Section;
  runVersion?: Section;
  title?: Section;
  directory?: Section;
  library?: Section;
  pages?: WorkspacePages[];
  data?: WorkflowData;
  error?: "unavailable" | "error";
  retry: () => void;
  change: (action: WorkflowAction) => Promise<string | undefined>;
  verify: (id: string) => Promise<Verification>;
};

export type Page = { id?: string; builtin?: string; run?: string; version?: number;
  step?: string; example?: "all_good" | "changes_once" };

function candidates(members: z.infer<typeof member>[], agents: z.infer<typeof agent>[],
  departments: z.infer<typeof department>[], workspace: string, organization?: string): Candidate[] {
  const labels = workspaceLabels(agents, members, undefined, organization);
  return [
    ...members.map(m => ({ type: "member" as const, id: m.id, name: labels.people.get(m.id) || t("Name unavailable"),
      eligible: !!m.active && ["member", "admin", "owner"].includes(m.effective_role ?? "") })),
    ...agents.map(a => {
      const shared = a.owner.type === "workspace";
      const owner = shared ? labels.lines.get(a.id) : labels.people.get(a.owner.id ?? "");
      return { type: "agent" as const, id: a.id, name: a.name, owner: owner || t("Name unavailable"),
        ownerId: shared ? workspace : a.owner.id, eligible: !!owner && !a.removed && a.enabled && a.state === "active",
        supports: a.supports, capabilities: a.capabilities };
    }),
    ...departments.map(d => ({ type: "department" as const, id: d.id, name: d.name, eligible: d.state === "active" })),
  ];
}

function useGraphVersion(board: Board, g?: Graph) {
  const { id, version: number } = g?.contract ?? {};
  const query = useWorkspaceRead({ ...board, view: "contract_version",
    filters: { contract: id, number: number?.toString() } }, version, { enabled: !!id && !!number && !!g?.nodes.some(node => node.kind === "decide") });
  const v = query.isSuccess ? query.data : undefined;
  const matches = v && v.contract_id === id && v.number === number && v.hash === g?.contract.hash;
  return { version: matches ? v : undefined, state: v && !matches
    ? { loading: false, unavailable: false, retry: () => void query.refetch() } : section(query) };
}

export function useDecisionRelease(board: Board, item: Item | undefined, enabled: boolean) {
  const runId = enabled && item?.step?.kind === "decide" ? item.step.run_item_id : undefined;
  const map = useWorkspaceRead({ ...board, view: "contract_graph", item: runId }, graph, { enabled: !!runId });
  const g = runId && map.isSuccess && map.data.run?.work_item_id === runId ? map.data : undefined;
  const { version: v } = useGraphVersion(board, g);
  return (ask: string, choices?: string[]) => {
    if (!item || !g || !v || !choices) return;
    const nodes = g.nodes.filter(n => n.ask_id === ask && n.work_item_id === item.id && n.state === "waiting");
    const node = nodes.length === 1 ? nodes[0] : undefined;
    if (!node || !item.step || item.step.number !== node.number || item.step.name !== node.name ||
        (item.step.role && node.role !== item.step.role) || choices.length !== node.options?.length ||
        choices.some((choice, i) => choice !== node.options?.[i])) return;
    return releaseFor(g, node, v);
  };
}

export function useWorkflows(board: Board, page: Page, work: Item[], organization?: string): WorkflowService {
  const client = useQueryClient();
  const withKey = useWorkspaceKey();
  const { id, run: runId } = page;
  const detail = !!id && !runId;
  const list = !id && !runId && !page.builtin;
  const contracts = useWorkspacePages({ ...board, view: "contracts" }, contract, { enabled: list });
  const library = useWorkspacePages({ ...board, view: "built_in_contracts" }, builtIn, { enabled: list || !!page.builtin });
  const selected = useWorkspaceRead({ ...board, view: "contract", filters: { contract: id } }, contract, { enabled: detail });
  const versions = useWorkspacePages({ ...board, view: "contract_versions", filters: { contract: id } }, version, { enabled: detail });
  const number = page.version ?? selected.data?.approved_version ?? selected.data?.newest_version;
  const missing = detail && !!number && !!versions.data && !versions.rows.some(v => v.number === number);
  const older = useWorkspaceRead({ ...board, view: "contract_version", filters: { contract: id, number: number?.toString() } },
    version, { enabled: missing });
  const members = useWorkspacePages({ ...board, view: "members" }, member, { enabled: !!id || !!runId });
  const agents = useWorkspacePages({ ...board, view: "agents" }, agent, { enabled: !!id || !!runId });
  const departments = useWorkspacePages({ ...board, view: "departments" }, department, { enabled: !!id || !!runId });
  const title = useWorkspaceRead({ ...board, view: "item", item: runId }, workItem, { enabled: !!runId });
  const info = useWorkspaceRead({ ...board, view: "contract_run", item: runId }, run, { enabled: !!runId });
  const map = useWorkspaceRead({ ...board, view: "contract_graph", item: runId }, graph, { enabled: !!runId });
  const runVersion = useGraphVersion(board, runId && map.isSuccess ? map.data : undefined);
  // Verification is explicit. It still uses the ordinary scoped, cancellable read.
  const check = useWorkspaceRead({ ...board, view: "contract_verification", item: runId }, verification, { enabled: false });
  const history = useWorkspacePages({ ...board, view: "contract_history", item: runId }, entry, { enabled: !!runId });

  const queries = [selected, versions, older, info, map, ...(page.builtin ? [library] : [])]
    .filter(q => q.isEnabled);
  const pages = [contracts, library, versions, members, agents, departments, history]
    .filter(q => q.isEnabled && q.hasNextPage);
  const failures = queries.filter(q => q.isError);
  const interrupted = queries.some(q => "interrupted" in q && q.interrupted);
  const unavailable = failures.some(q => q.error instanceof ApiError && q.error.status === 404);
  const recent = work.flatMap(item => item.contract ? [{ ...item.contract, work_item_id: item.id, title: item.title }] : []);
  const contractRows = detail && selected.data ? [selected.data] : list && contracts.isSuccess ? contracts.rows : [];
  const rows = !detail ? [] : missing && older.data ? [older.data, ...versions.rows] : versions.rows;
  const mismatch = contractRows.some(c => c.workspace_id !== board.workspace || (detail && c.id !== id)) ||
    rows.some(v => v.contract_id !== id) || (missing && older.data && older.data.number !== number) ||
    (runId && info.data && info.data.work_item_id !== runId) ||
    (runId && title.isSuccess && title.data.id !== runId);
  const authorityGuard = guard(board, true);
  return {
    pages, board,
    directory: section(contracts), library: section(library), roster: section(agents, members, departments),
    history: section(history), title: section(title), runVersion: runVersion.state,
    retry: () => { for (const q of failures.length ? failures : queries) retryWorkspaceRead(q); },
    error: unavailable ? "unavailable" : failures.length || mismatch || interrupted ? "error" : undefined,
    data: queries.some(q => !q.isSuccess) ? undefined : {
      contracts: contractRows, versions: rows, library: library.isEnabled && library.isSuccess ? library.rows : [], recent,
      people: candidates(members.isSuccess ? members.rows : [], agents.isSuccess ? agents.rows : [],
        departments.isSuccess ? departments.rows : [], board.workspace, organization),
      current: info.data && map.data && {
        info: info.data, graph: map.data, history: history.isSuccess ? history.rows : [], version: runVersion.version,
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
        if (command.kind === "add") return z.object({ id: contractId }).parse(raw).id;
        if (command.kind === "start") return z.object({ id: itemId }).parse(raw).id;
        z.object({ ok: z.literal(true) }).parse(raw);
      }, command.kind === "add" || command.kind === "start" ? digest : undefined);
      await client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace] });
      authorityGuard();
      return result;
    },
  };
}
