import { z } from "zod";
import { assignment, tools } from "./workspace-setup";
import { nyxAgentAccessModeSchema } from "./assistant-nyxagent";

const runtime = z.discriminatedUnion("source", [
  z.strictObject({ source: z.literal("new"), name: z.string() }),
  z.strictObject({ source: z.literal("owned"), id: z.string(), name: z.string() }),
  z.strictObject({ source: z.literal("missing") }),
]);

const entry = z.strictObject({
  operation: z.enum(["createRuntime", "rotateRuntimeSecret", "putConnection", "createDepartment", "updateDepartment",
    "updateWorkspace", "createTrigger", "updateTrigger", "createAgent"]),
  workspace_id: z.string().optional(),
  workspace_name: z.string().optional(),
  runtime_id: z.union([z.string(), z.strictObject({ external_id: z.string() })]).optional(),
  runtime_name: z.string().optional(),
  runtime: runtime.optional(),
  department_id: z.string().optional(),
  department_name: z.string().optional(),
  revision: z.number().int().positive().optional(),
  current_revision: z.number().int().positive().optional(),
  coordinator_name: z.string().optional(),
  current_coordinator: z.string().optional(),
  current_coordinator_name: z.string().optional(),
  current_limits: z.record(z.string(), z.number().int()).optional(),
  default_limits: z.array(z.string()).optional(),
  trigger_id: z.string().optional(),
  trigger_name: z.string().optional(),
  assignee_name: z.string().optional(),
  next_start: z.iso.datetime().optional(),
  has_coordinator: z.boolean().optional(),
  delivered_enabled: z.boolean().optional(),
  reviewer_name: z.string().optional(),
  inactive: z.array(z.strictObject({
    name: z.string(), reason: z.enum(["archived", "left", "paused", "takes_no_work", "will_archive", "workspace_archived"]),
  })).optional(),
  missing_template_fields: z.array(z.union([z.literal("review"), z.string().startsWith("limits.")])).min(1).optional(),
  raised_template_limits: z.array(z.strictObject({
    key: z.string().min(1), before: z.number().int().nonnegative(), after: z.number().int().nonnegative(),
  })).min(1).optional(),
  template_review_changed: z.literal(true).optional(),
  limit_refused: z.literal(true).optional(),
  schedule_refused: z.literal(true).optional(),
  current: z.strictObject({
    enabled: z.boolean(),
    originator: z.string().optional(),
    originator_name: z.string().optional(),
    switched_off: z.string().optional(),
    has_coordinator: z.boolean().optional(),
    reviewer_name: z.string().optional(),
    source: z.record(z.string(), z.unknown()),
    template: z.record(z.string(), z.unknown()),
    assignee_name: z.string().optional(),
    department_name: z.string().optional(),
  }).optional(),
  key_name: z.string().optional(),
  unreadable: z.array(z.enum(["workspace", "runtime", "department", "agent", "trigger", "key", "member"])).max(7).optional(),
  body: z.record(z.string(), z.unknown()),
  status: z.enum(["not_sent", "in_progress", "sent", "refused", "outcome_unknown"]),
});

const grant = z.strictObject({ tools, access: assignment });
const specialist = z.strictObject({
  workspace_id: z.string().min(1),
  workspace_name: z.string().min(1),
  agent_id: z.string().min(1).optional(),
  agent_name: z.string().min(1).optional(),
  model: z.string().min(1).optional(),
  mode: nyxAgentAccessModeSchema.optional(),
  current: grant.nullable().optional(),
  retained: grant.optional(),
  unavailable: z.literal(true).optional(),
  changed: z.boolean().optional(),
});
const sharing = z.discriminatedUnion("operation", [
  specialist.extend({
    operation: z.literal("shareSpecialist"),
    body: grant,
    choices: z.array(z.strictObject({
      id: z.string().min(1), name: z.string().min(1), unavailable: z.literal(true).optional(),
      reason_code: z.literal("model_unavailable").optional(),
    }).refine(choice => !choice.reason_code || choice.unavailable)).optional(),
  }),
  specialist.extend({
    operation: z.literal("changeSpecialistTools"),
    body: z.strictObject({ tools }),
    agent_id: z.string().min(1),
    current: grant,
  }),
]);
export type SpecialistRequest = z.infer<typeof sharing>;
export type SetupEntry = z.infer<typeof entry>;

export function hasTemplateProblem(entry: SetupEntry) {
  return !!(entry.missing_template_fields || entry.raised_template_limits || entry.template_review_changed);
}

export function isSpecialistRequest(item: SpecialistRequest | SetupEntry): item is SpecialistRequest {
  return item.operation === "shareSpecialist" || item.operation === "changeSpecialistTools";
}

export const workspaceRequest = z.strictObject({
  id: z.string(),
  status: z.enum(["waiting", "sending", "sent", "declined", "expired", "failed", "saved", "active"]),
  reason_code: z.enum(["revision_changed", "request_refused", "outcome_unknown", "approval_expired",
    "selection_unavailable", "superseded", "registration_refused", "decision_declined", "review_expired"]).optional(),
  expires_at: z.string(),
  requester: z.strictObject({
    kind: z.enum(["app", "nyxid", "agent_key"]),
    id: z.string(),
    name: z.string(),
  }),
  requests: z.array(z.union([entry, sharing])).min(1).max(10),
  digest: z.string().min(1).optional(),
  approved_digest: z.string().min(1).optional(),
  return_to: z.string().optional(),
}).refine(review => {
  const item = review.requests.find(isSpecialistRequest);
  if (!item) return !review.approved_digest && review.status !== "active" && review.status !== "saved";
  if (review.requests.length !== 1 || review.requester.kind !== "app"
    || review.status === "sending" || review.status === "sent") return false;
  if (review.digest && review.status !== "waiting") return false;
  if (review.approved_digest && review.status !== "saved") return false;
  if (item.unavailable && (review.digest || review.status !== "waiting")) return false;
  if (item.retained && (review.status !== "failed" || review.reason_code !== "registration_refused" || !item.current)) return false;
  if (item.operation === "shareSpecialist" && item.choices) {
    if (review.status !== "waiting") return false;
    if (review.digest && !item.choices.some(choice => !choice.unavailable && choice.id === item.agent_id && choice.name === item.agent_name)) return false;
  }
  if (!review.digest && review.status !== "saved" && review.status !== "active") return true;
  return !!item.agent_id && !!item.agent_name && !!item.model && !!item.mode && item.current !== undefined;
});

export type WorkspaceRequest = z.infer<typeof workspaceRequest>;
export type WorkspaceDecision = { decision: "approve"; digest: string } | { decision: "decline" }
  | { decision: "preview"; agent_id: string };
