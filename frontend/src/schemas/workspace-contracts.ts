import { z } from "zod";
import { actor, id, itemId, memberId, workspaceId } from "./assistant_workspaces";

export const contractId = id("ctr");
const number = z.int().positive();
const count = z.int().nonnegative();
const hash = z.string().regex(/^[a-f0-9]{64}$/);
const at = z.iso.datetime({ offset: true });
const text = z.string();
const name = text.regex(/^[A-Za-z0-9_.-]{1,64}$/);
const command = text.regex(/^[A-Za-z0-9_.-]{1,56}$/);
const role = text.regex(/^[a-z0-9_]{1,64}$/);
const party = z.discriminatedUnion("type", [
  z.object({ type: z.literal("member"), id: memberId }),
  z.object({ type: z.literal("agent"), id: id("agt") }),
  z.object({ type: z.literal("department"), id: id("dep") }),
]);
const strings = text.array().optional();
const values = z.record(text, z.unknown());
const report = { run_id: id("run").optional(), by: actor.optional() };
const evidence = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("work"), values, ...report }),
  z.object({ kind: z.literal("check"), command, exit_code: count, duration_ms: count,
    output_sha256: hash, commit: text.optional(), passed: z.boolean(), ...report }),
  z.object({ kind: z.literal("review"), approved: z.boolean(), findings: text, cut: z.boolean(), ...report }),
  z.object({ kind: z.literal("decide"), choice: text, by: actor.optional(), at }),
]);
const node = z.object({
  id: text.min(1), number: count, kind: text, name: text, wave: count, ordered_in: number.optional(),
  state: text, outcome: text.optional(), role: role.optional(), who: actor.optional(), waits_for: text.optional(),
  work_item_id: itemId.optional(), key: text.optional(), ask_id: id("ask").optional(), options: strings,
  subject: z.object({ of: text, digest: text.optional(), commit: text.optional() }).optional(),
  evidence: evidence.optional(), replaced_by: text.optional(), started_at: at.optional(), ended_at: at.optional(),
});
export const graph = z.object({
  contract: z.object({ id: contractId.optional(), version: number, hash, name: text }),
  run: z.object({ work_item_id: itemId, state: text, head: count }).optional(),
  example: text.optional(), partial: z.boolean(), nodes: node.array(),
  edges: z.object({ from: text, to: text, kind: text }).array(),
}).refine(g => new Set(g.nodes.map(n => n.id)).size === g.nodes.length);

export const binding = z.object({ hash, roles: z.record(role, party), checks: z.record(command, id("agt")) });
const outline = z.object({
  name: text, needs: z.object({ name, type: text, required: z.boolean(), about: text.optional(), choices: strings }).array(),
  roles: z.object({ name: role, about: text, never: strings, apart: text.optional(), person: z.boolean().optional() }).array(),
  limits: z.object({ steps: number.max(200), at_once: number.max(20), days: number.max(30) }),
  steps: z.object({ number, name: text, kind: text, role: role.optional(), run: command.optional(), options: strings,
    gives: z.object({ name, type: text, required: z.boolean(), description: text.optional(), choices: strings }).array().optional(),
  }).array(),
  states: z.object({ number, name: text, steps: number.array(), next: z.object({ to: number, when: text.optional() }).array() }).array(),
  commands: command.array(),
});
export const version = z.object({
  contract_id: contractId.optional(), number, hash, state: text, outline,
  promises: z.object({ id: role, text, proven: z.boolean() }).array(), proven: z.boolean(),
  build: z.object({ source_sha256: hash, module_sha256: hash, compiler: text, verus: text, library: text,
    built_by: actor, built_at: at }).optional(),
  problems: z.object({ file: text, line: count, column: count, text }).array().optional(),
  examples: z.object({ example: text, needs: values, graph }).array().max(2),
  published_by: actor, published_at: at,
  approval: binding.extend({ approved_by: memberId, approved_at: at, revision: number }).optional(),
});
export const builtIn = z.object({ key: text, name: text, version });
export const contract = z.object({
  id: contractId, workspace_id: workspaceId, revision: number, name: text, state: text, built_in: text.optional(),
  newest_version: number, approved_version: number.optional(), created_by: actor, created_at: at, updated_at: at,
});
const head = z.object({ number: count, hash });
export const run = z.object({
  work_item_id: itemId, contract_id: contractId, version: number, hash, state: text, head,
  steps: z.object({ ordered: count, open: count, limit: number }), ordered_in: number.optional(),
  started_by: actor, started_at: at, ended_at: at.optional(),
});
export const entry = z.object({ number: count, prev: hash, contract: hash, kind: text, at,
  body_sha256: hash, hash, body: z.unknown().optional() });
export const verification = z.object({ ok: z.boolean(), head,
  entries: z.object({ number: count, result: text, problem: text.optional() }).array() });

export type Workflow = z.infer<typeof contract>;
export type Version = z.infer<typeof version>;
export type Outline = Version["outline"];
export type Need = Outline["needs"][number];
export type Binding = z.infer<typeof binding>;
export type Graph = z.infer<typeof graph>;
export type Step = Graph["nodes"][number];
export type Run = z.infer<typeof run>;
export type Verification = z.infer<typeof verification>;
export type Entry = z.infer<typeof entry>;
export type Inputs = Record<string, string | number | boolean>;
export type Candidate = {
  id: string; type: "agent" | "member" | "department"; name: string; owner?: string; ownerId?: string;
  eligible: boolean; supports?: string[]; capabilities?: string[];
};

export function hasProof(v: Version) {
  return v.state === "built" && v.proven && v.build?.source_sha256 === v.hash &&
    !!v.promises.length && v.promises.every(p => p.proven);
}

export function approved(c: Workflow, v: Version) {
  return c.state === "active" && v.contract_id === c.id && v.number === c.approved_version &&
    v.state === "built" && v.approval?.hash === v.hash;
}
