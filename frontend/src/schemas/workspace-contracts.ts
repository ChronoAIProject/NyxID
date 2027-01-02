import { z } from "zod";
import { actor, id, itemId, memberId, workspaceId, type Department } from "./assistant_workspaces";

export const contractId = id("ctr");
const number = z.int().positive();
const count = z.int().nonnegative();
const hash = z.string().regex(/^[a-f0-9]{64}$/);
const at = z.iso.datetime({ offset: true });
const text = z.string();
const name = text.regex(/^[A-Za-z0-9_.-]{1,64}$/);
const builtInKey = text.regex(/^[a-z0-9_-]{1,64}$/);
const commit = text.regex(/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/);
const options = text.min(1).max(200).array().max(10).optional();
const command = text.regex(/^[A-Za-z0-9_.-]{1,56}$/);
const role = text.regex(/^[a-z0-9_]{1,64}$/);
const party = z.discriminatedUnion("type", [
  z.object({ type: z.literal("member"), id: memberId }),
  z.object({ type: z.literal("agent"), id: id("agt") }),
  z.object({ type: z.literal("department"), id: id("dep"), role: text.optional() }),
]);
const strings = text.array().optional();
const values = z.record(text, z.unknown());
const report = { run_id: id("run").optional(), by: actor.optional() };
const knownEvidence = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("work"), values, ...report }),
  z.object({ kind: z.literal("check"), command, exit_code: z.int(), duration_ms: count,
    timed_out: z.boolean().optional(), argv_sha256: hash.optional(), output_bytes: count.optional(),
    report: text.optional(), reason: text.optional(), output_sha256: hash, commit: commit.optional(), passed: z.boolean(), ...report }),
  z.object({ kind: z.literal("review"), approved: z.boolean(), findings: text, cut: z.boolean(), ...report }),
  z.object({ kind: z.literal("decide"), choice: text, by: actor.optional(), at }),
]);
const evidence = z.union([knownEvidence, z.object({ kind: text })
  .refine(e => !["work", "check", "review", "decide"].includes(e.kind))
  .transform(e => ({ kind: "unknown" as const, name: e.kind }))]);
const node = z.object({
  id: text.min(1), number: count, step: number.optional(), version: number.optional(), kind: text, name: text, wave: count, ordered_in: number.optional(),
  state: text, outcome: text.optional(), role: role.optional(), who: actor.optional(), waits_for: text.optional(),
  work_item_id: itemId.optional(), key: text.optional(), ask_id: id("ask").optional(), options,
  subject: z.object({ of: text, digest: hash.optional(), commit: text.optional() }).optional(),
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
  reviewed: z.object({
    replans: count.optional(), repairs: count.optional(), vote_input: name.optional(),
    plan_input: name.optional(), delegate_input: name.optional(), replan_choice: text.optional(),
  }).optional(),
  name: text, needs: z.object({ name, type: text, required: z.boolean(), about: text.optional(), choices: text.min(1).max(200).array().max(50).optional() }).array(),
  roles: z.object({ name: role, about: text, never: strings, apart: text.optional(), person: z.boolean().optional() }).array(),
  limits: z.object({ steps: number.max(200), at_once: number.max(20), days: number.max(30) }),
  steps: z.object({ number, name: text, kind: text, report: z.boolean().optional(), role: role.optional(), run: command.optional(), options, release: text.min(1).max(200).optional(),
    gives: z.object({ name, type: text, required: z.boolean().default(false), description: text.optional(), choices: strings }).array().max(30).optional(),
  }).array(),
  states: z.object({ number, name: text, phase: text.optional(), steps: number.array(), next: z.object({ to: number, when: text.optional() }).array() }).array(),
  commands: command.array(),
});
export const version = z.object({
  contract_id: contractId.optional(), number, hash, state: text, outline,
  promises: z.object({ id: role, text, proven: z.boolean() }).array(), proven: z.boolean(),
  build: z.object({ source_sha256: hash, logic_sha256: hash.optional(), module_sha256: hash, compiler: text, verus: text, library: text,
    built_by: actor, built_at: at }).optional(),
  problems: z.object({ file: text, line: count, column: count, text }).array().optional(),
  examples: z.object({ example: text, needs: values, graph }).array().max(2),
  published_by: actor, published_at: at,
  approval: binding.extend({ approved_by: memberId, approved_at: at, revision: number }).optional(),
});
export const builtIn = z.object({ key: builtInKey, replaces: builtInKey.optional(), name: text, version });
export const contract = z.object({
  id: contractId, workspace_id: workspaceId, revision: number, name: text, state: text, built_in: builtInKey.optional(),
  newest_version: number, approved_version: number.optional(), created_by: actor, created_at: at, updated_at: at,
});
const head = z.object({ number: count, hash });
export const run = z.object({
  work_item_id: itemId, contract_id: contractId, version: number, hash, state: text, head,
  steps: z.object({ ordered: count, open: count, limit: number }), ordered_in: number.optional(),
  started_by: actor, started_at: at, ended_at: at.optional(),
  ended: z.object({ reason: text, detail: text.optional(), limit: text.optional() }).optional(),
});
export const entry = z.object({ number, prev: hash, contract: hash, kind: text, at,
  body_sha256: hash, hash, body: values.optional(), erased: z.boolean().optional() })
  .refine(row => row.erased ? row.body === undefined : row.body !== undefined);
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
  role?: string; description?: string; departments?: Pick<Department, "id" | "name">[];
  leader?: Department["leader"]; members?: Department["members"];
};

export function knownInput(value: string) {
  return ["text", "number", "choice", "yes_no", "commit", "url"].includes(value);
}

export function knownStep(value: string) {
  return ["work", "check", "review", "decide"].includes(value);
}

export function knownNode(step: Step) {
  return (knownStep(step.kind) || step.kind === "start" || step.kind === "end") &&
    ["planned", "pending", "queued", "working", "waiting", "in_review", "done", "failed", "canceled", "stale"].includes(step.state) &&
    (!step.waits_for || ["blocked", "capacity", "limit", "unrouted", "not_before", "stopped", "person", "decision", "place"].includes(step.waits_for)) &&
    step.evidence?.kind !== "unknown";
}

export function canHaveQuestion(step: Step): step is Step & { work_item_id: string } {
  if (!step.work_item_id || !knownNode(step) || !["waiting", "pending", "queued", "working", "in_review"].includes(step.state)) return false;
  return step.waits_for ? ["person", "decision", "unrouted"].includes(step.waits_for)
    : step.state === "waiting" || step.state === "in_review" || !!step.ask_id;
}

export function supported(v: Version) {
  return v.outline.steps.every(s => knownStep(s.kind)) &&
    v.examples.every(e => e.graph.nodes.every(knownNode));
}

export function provenPromises(v: Version) {
  if (v.state !== "built" || v.build?.source_sha256 !== v.hash) return [];
  const proven = v.promises.filter(p => p.proven);
  return !v.proven && proven.length === v.promises.length ? [] : proven;
}

export function hasProof(v: Version) {
  return v.proven && !!v.promises.length && provenPromises(v).length === v.promises.length;
}

export function approved(c: Workflow, v?: Version) {
  return !!v && c.state === "active" && v.contract_id === c.id && v.number === c.approved_version &&
    v.state === "built" && v.approval?.hash === v.hash;
}

export function planReturn(outline: Outline, step: Step) {
  const states = outline.states.filter(s => step.ordered_in != null ? s.number === step.ordered_in :
    step.step != null && s.steps.includes(step.step));
  const state = states.length === 1 ? states[0] : undefined;
  return (state?.phase ?? state?.name) === "PlanDecision" ? outline.reviewed?.replan_choice : undefined;
}

// Order numbers count executions. Only older replies need the unique-name fallback.
export function releaseFor(g: Graph, step: Step, v?: Version) {
  if (!v || !knownNode(step) || step.kind !== "decide" || v.hash !== g.contract.hash || v.number !== g.contract.version ||
      (step.version ?? g.contract.version) !== v.number || (g.contract.id && g.contract.id !== v.contract_id)) return;
  const state = v.outline.states.find(s => s.number === step.ordered_in);
  // At the plan limit Guild removes just the return choice from the numbered decision.
  const replan = step.step != null && planReturn(v.outline, step);
  function choicesMatch(options?: string[]) {
    if (!step.options?.length) return true;
    const offered = replan && !step.options.includes(replan) ? options?.filter(c => c !== replan) : options;
    return offered?.length === step.options.length && step.options.every((choice, i) => choice === offered[i]);
  }
  const matches = v.outline.steps.filter(s => s.kind === "decide" &&
    (step.step == null ? s.name === step.name : s.number === step.step) &&
    (!step.role || s.role === step.role) && (step.ordered_in == null || state?.steps.includes(s.number)) &&
    choicesMatch(s.options));
  const only = matches.length === 1 ? matches[0] : undefined;
  return only?.release && only.options?.includes(only.release) &&
    (!step.options?.length || step.options.includes(only.release)) ? only.release : undefined;
}

export function safeWorkflowUrl(value: string) {
  return /^https:\/\/[^/\s\\?#]+/i.test(value) && value.length <= 2048 && !/[\s\\\p{Cc}]/u.test(value) &&
    !value.split(/[/?#]/)[2]?.includes("@") && URL.canParse(value);
}
