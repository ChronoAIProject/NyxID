import { z } from "zod";
import { cmaSandboxSchema } from "./assistant-cma-sandbox";

export const cmaOperationSchema = z.object({
  id: z.string(),
  turn_id: z.string(),
  service_id: z.string().optional(),
  kind: z.string(),
  operation_id: z.string().nullable(),
  agent_id: z.string().nullable(),
  idempotency_key: z.string().nullable(),
  status: z.string().nullable(),
  phase: z.string().nullable(),
  state: z.string(),
  reason: z.string().nullable(),
  monitor_name: z.string(),
  created_at: z.string(),
  checked_at: z.string().nullable(),
  first_task: z.enum([
    "pending", "completed", "failed", "needs_attention", "waiting_approval", "cancelled",
  ]).optional().catch(undefined),
  setup_progress: z.enum(["pending", "created"]).optional().catch(undefined),
  setup_requirement: cmaSandboxSchema.shape.setup_requirement,
  cma_url: z.string().nullish(),
  agent_ref_id: z.string().uuid().nullish(),
  response_id: z.string().max(256).nullish(),
});

export type CmaOperation = z.infer<typeof cmaOperationSchema>;

export function isCmaOperationPending(operation: CmaOperation): boolean {
  return ["submitting", "waiting", "cancelling"].includes(operation.state) || (
    operation.kind === "cma_provisioning" &&
    operation.reason === "timeout" &&
    operation.status === "waiting_for_connection" &&
    (Boolean(operation.setup_requirement) || operation.setup_progress === "pending")
  );
}
