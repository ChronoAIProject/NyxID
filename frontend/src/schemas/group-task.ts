import { z } from "zod";

export const groupTaskProposalSchema = z.object({
  can_approve: z.boolean(),
  unavailable_reason: z.enum(["deadline_passed"]).nullable(),
  id: z.string(),
  intent_digest: z.string(),
  assignees: z.array(z.object({ id: z.string(), name: z.string() })).min(1),
  reviewer: z.object({ id: z.string(), name: z.string() }),
  deliverables: z.array(z.string()).min(1),
  completion_criteria: z.string(),
  due_at: z.string().datetime({ offset: true }),
  timezone: z.string(),
  status: z.enum(["pending", "approved", "dismissed"]),
  task_id: z.string().nullable(),
  created_at: z.string(),
  decided_at: z.string().nullable(),
});
export type GroupTaskProposal = z.infer<typeof groupTaskProposalSchema>;
export interface DecideGroupTaskProposal {
  proposal_id: string;
  intent_digest: string;
  action: "approve" | "dismiss";
}

export const groupTaskSchema = z.object({
  id: z.string(),
  group_id: z.string(),
  assignees: z.array(z.object({
    agent_id: z.string(),
    delivery_message_id: z.string().nullable(),
  })),
  coordinator_agent_id: z.string(),
  reviewer_agent_id: z.string(),
  deliverables: z.array(z.string()),
  completion_criteria: z.string(),
  due_at: z.string(),
  timezone: z.string(),
  status: z.enum(["assigned", "awaiting_review", "changes_requested", "completed", "cancelled", "stalled"]),
  source_message_id: z.string(),
  review_message_id: z.string().nullable(),
  deadline_checked_at: z.string().nullable(),
  updated_at: z.string(),
  deadline_disposition: z.enum(["coordinator_admitted", "budget_exhausted", "unavailable"]).nullable(),
  terminal_actor: z.enum(["owner", "reviewer"]).nullable(),
  terminal_message_id: z.string().nullable(),
});
export type GroupTask = z.infer<typeof groupTaskSchema>;
export const groupTaskListSchema = z.object({ tasks: z.array(groupTaskSchema) });

export interface CreateGroupTask {
  request_id: string;
  assignee_agent_ids: string[];
  reviewer_agent_id: string;
  deliverables: string[];
  completion_criteria: string;
  due_at: string;
  timezone: string;
}

export type UpdateGroupTask =
  | { due_at: string; timezone: string }
  | { action: "cancel" | "complete" };
