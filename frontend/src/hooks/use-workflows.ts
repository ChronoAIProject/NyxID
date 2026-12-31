import { useQuery, useQueryClient } from "@tanstack/react-query";
import { workflowExamples } from "@/components/assistant/workspace-workflows/examples";
import { approved, type Binding, type Inputs, type Run, type Graph, type Version, type Workflow, type Candidate,
  type Entry, type Verification } from "@/schemas/workspace-contracts";
import { accountKey, type Board } from "./use-assistant-workspaces";

export type Recent = Pick<Run, "work_item_id" | "contract_id" | "version" | "state"> & { title: string };
export type WorkflowData = {
  contracts: Workflow[];
  versions: Version[];
  library: { key: string; name: string; version: Version }[];
  people: Candidate[];
  recent: Recent[];
  current?: { info: Run; graph: Graph; history: Entry[]; title: string };
};
export type WorkflowAction =
  | { kind: "approve"; id: string; number: number; binding: Binding }
  | { kind: "revoke"; id: string; number: number }
  | { kind: "add"; built_in: string }
  | { kind: "start"; id: string; number: number; needs: Inputs; title?: string };

export type WorkflowService = {
  example: boolean;
  data?: WorkflowData;
  error?: "unavailable" | "error";
  retry: () => void;
  change: (action: WorkflowAction) => Promise<string | undefined>;
  verify: (id: string) => Promise<Verification>;
};

// The preview lives only for the open workspace. It never grants authority.
export function useWorkflows(board: Board, runId?: string): WorkflowService {
  const client = useQueryClient();
  const queryKey = [...accountKey(board), board.workspace, "workflows"];
  const query = useQuery({ queryKey, gcTime: 0, staleTime: "static", retry: false,
    queryFn: () => workflowExamples(board.workspace) });
  const rows = query.data;
  const current = rows?.runs.find(r => r.info.work_item_id === runId);
  return {
    example: true, retry: () => void query.refetch(), error: query.isError ? "error" : undefined,
    data: rows && { ...rows, current, recent: rows.runs.map(r => ({ ...r.info, title: r.title })) },
    async verify(id) {
      if (!current || id !== current.info.work_item_id) throw new Error();
      return current.verification;
    },
    async change(action) {
      if (!rows) throw new Error();
      const copy = structuredClone(rows);
      const now = new Date().toISOString();
      const member = { type: "member", id: rows.people[0]!.id };
      const newId = (prefix: string) => prefix + "_" + String(Date.now()).padStart(26, "0");
      let target: string | undefined;
      if (action.kind === "add") {
        const b = rows.library.find(v => v.key === action.built_in);
        if (!b) throw new Error();
        target = newId("ctr");
        copy.contracts.unshift({ id: target, workspace_id: board.workspace, revision: 1, name: b.name, state: "active",
          built_in: b.key, newest_version: 1, created_by: member, created_at: now, updated_at: now });
        copy.versions.unshift({ ...b.version, contract_id: target, number: 1 });
      } else {
        const c = copy.contracts.find(c => c.id === action.id);
        const v = copy.versions.find(v => v.contract_id === action.id && v.number === action.number);
        if (!c || !v || v.state !== "built") throw new Error();
        if (action.kind === "start") {
          if (!approved(c, v)) throw new Error();
          const plan = v.examples[0]!.graph;
          target = newId("wrk");
          const head = { number: 1, hash: v.hash };
          const first = plan.nodes[0]!;
          const who = v.approval?.roles[first.role ?? ""];
          const info = { work_item_id: target, contract_id: c.id, version: v.number, hash: v.hash, state: "running",
            started_by: member, started_at: now, steps: { ordered: 1, open: 1, limit: v.outline.limits.steps }, head };
          copy.runs.unshift({ info, title: action.title || c.name, graph: { contract: { ...plan.contract, id: c.id },
            run: { work_item_id: target, head: 1, state: "running" }, partial: false, edges: plan.edges,
            nodes: [{ ...first, state: "queued", who }, ...plan.nodes.slice(1)] },
            history: [{ number: 1, kind: "started", contract: v.hash, at: now, prev: "0".repeat(64), hash: v.hash,
              body_sha256: v.hash, body: { action: "start" } }],
            verification: { ok: true, head, entries: [{ number: 1, result: "follows" }] } });
        } else {
          c.approved_version = action.kind === "approve" ? v.number : undefined;
          v.approval = action.kind === "approve" ? { ...action.binding, approved_by: member.id, approved_at: now, revision: ++c.revision } : undefined;
        }
      }
      client.setQueryData(queryKey, copy);
      return target;
    },
  };
}
