import { z } from "zod";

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
