import { z } from "zod";

const runtime = z.discriminatedUnion("source", [
  z.strictObject({ source: z.literal("new"), name: z.string() }),
  z.strictObject({ source: z.literal("owned"), id: z.string(), name: z.string() }),
  z.strictObject({ source: z.literal("missing") }),
]);

const entry = z.strictObject({
  operation: z.enum(["createRuntime", "rotateRuntimeSecret", "putConnection", "createDepartment", "updateDepartment"]),
  workspace_id: z.string().optional(),
  workspace_name: z.string().optional(),
  runtime_id: z.union([z.string(), z.strictObject({ external_id: z.string() })]).optional(),
  runtime_name: z.string().optional(),
  runtime: runtime.optional(),
  department_id: z.string().optional(),
  department_name: z.string().optional(),
  revision: z.number().int().positive().optional(),
  current_revision: z.number().int().positive().optional(),
  unreadable: z.array(z.enum(["workspace", "runtime", "department"])).max(3).optional(),
  body: z.record(z.string(), z.unknown()),
  status: z.enum(["not_sent", "in_progress", "sent", "refused", "outcome_unknown"]),
});

export const workspaceRequest = z.strictObject({
  id: z.string(),
  status: z.enum(["waiting", "sending", "sent", "declined", "expired", "failed"]),
  reason_code: z.enum(["revision_changed", "request_refused", "outcome_unknown", "approval_expired"]).optional(),
  expires_at: z.string(),
  requester: z.strictObject({
    kind: z.enum(["app", "nyxid", "agent_key"]),
    id: z.string(),
    name: z.string(),
  }),
  requests: z.array(entry).min(1).max(10),
  digest: z.string().min(1).optional(),
  return_to: z.string().optional(),
});

export type WorkspaceRequest = z.infer<typeof workspaceRequest>;
export type WorkspaceDecision = { decision: "approve"; digest: string } | { decision: "decline" };
