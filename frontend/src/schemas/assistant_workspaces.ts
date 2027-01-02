import { z } from "zod";
import { isNyxAgentConversationId } from "@/lib/assistant/conversation-ids";

export const id = (prefix: string) => z.string().regex(new RegExp(`^${prefix}_[0-7][0-9a-hjkmnp-tv-z]{25}$`));
export const workspaceId = id("wsp");
export const itemId = id("wrk");
export const actor = z.object({ type: z.string(), id: z.string().optional() });
const access = z.enum(["invite_only","members"]);
export type Access = z.infer<typeof access>;
export const memberId = id("mem");
export const membership = z.object({
  id: workspaceId, name: z.string(), role: z.string(), owner: actor, state: z.string(), entered: z.boolean(), needs_you: z.number().int().nonnegative().optional(),
});
export const directory = z.object({
  needs_partial: z.boolean().optional(),
  partial: z.boolean().optional(),
  // Workspace IDs are time-ordered ULIDs. Entry is a flag, not a timestamp.
  workspaces: membership.array().transform((rows) => rows.sort((a, b) =>
    Number(b.state === "active") - Number(a.state === "active") ||
    Number(b.entered) - Number(a.entered) ||
    (a.id < b.id ? 1 : a.id > b.id ? -1 : 0))),
  can_create_for: z.array(z.object({ id: z.string(), name: z.string() })),
  organizations: z.record(z.string(), z.string()),
});
export const counter = z.string().regex(/^(0|[1-9]\d{0,19})$/);
const limits = z.object({
  period_seconds: z.number().int().positive().nullish(), max_runs_per_period: z.number().int().nonnegative().nullish(),
  max_depth: z.number().int().nonnegative().nullish(), max_children: z.number().int().nonnegative().nullish(),
  period: counter.nullish(), goal: counter.nullish(),
}).optional();
export const sharingIssue = z.object({
  organization_id: z.string().optional(), belongs_to: z.string().nullish(),
  agent_id: z.string(), name: z.string(), reason: z.string(), generation: z.number().int().positive(),
});
export type SharingIssue = z.infer<typeof sharingIssue>;
export const workspace = z.object({
  agent_changes: z.boolean().optional(),
  coordinator: id("agt").nullish(), escalation_contact: memberId.optional(),
  sharing_issues: sharingIssue.array().optional(),
  stopped: z.object({ at: z.string(), reason: z.string() }).nullish(),
  limits,
  agent_limits: z.object({ max_depth: z.number().int().positive(), max_children: z.number().int().positive() }).optional(),
  computer_runtimes: id("rtm").array().optional(),
  key_runtimes: id("rtm").array().optional(),
  nyxid_runtime: id("rtm").nullish(), spend_unit: z.string().nullish(),
  id: workspaceId, name: z.string(), owner: actor, state: z.string(), revision: z.number().int().positive(), organization_access: access.or(z.literal("unknown")).nullish(),
  created_at: z.iso.datetime({ offset: true }).nullish(),
});
export const localWait = z.object({
  work: z.enum(["start", "question"]), organization: z.string().nullish(),
  funding: z.enum(["add_credits", "wallet_suspended", "payment_review", "billing_setup"]).optional(),
  reason: z.enum(["busy", "owner_limit", "hour", "day", "root", "organization_credit", "needs_confirmation", "organization_wait", "provider_retry", "approval", "review"]),
  resumes_at: z.iso.datetime({ offset: true }).optional(),
  limit: z.number().int().positive().optional(),
}).optional();
export type LocalWait = NonNullable<z.infer<typeof localWait>>;
const setupText = z.string().trim().min(1).optional().catch(undefined);
const runsWith = z.object({
  model: setupText,
  default_model: z.literal(true).optional().catch(undefined),
  effort: setupText,
  permission: z.enum(["ask", "auto", "full_access", "read_only"]).optional().catch(undefined),
}).refine(row => !!(row.model || row.default_model || row.effort || row.permission)).optional().catch(undefined);
export const agent = z.object({
  runs_with: runsWith,
  computer: z.string().optional(), cma: z.boolean().optional(),
  supports: z.array(z.string()).optional(), capabilities: z.array(z.string()).optional(),
  supports_expected_values: z.boolean().optional(),
  leadership: z.union([
    z.object({ status: z.enum(["ready", "owner", "administrator", "unavailable", "saving"]) }),
    z.object({ status: z.literal("grant"), review: z.string().min(1), restricted_chat: z.boolean().optional() }),
  ]).optional(),
  revision: z.number().int().positive().optional(),
  removed: z.object({ at: z.string(), by: memberId.nullish(), on_restore: z.string() }).nullish(),
  switched_off: z.object({ reason: z.string() }).nullish(),
  local_wait: localWait,
  last_seen_at: z.string().nullish(),
  may_start: z.object({ allowed: z.boolean(), obstacles: z.array(z.string()) }).optional(),
  id: id("agt"), name: z.string(), description: z.string().optional(), runtime_id: id("rtm"), owner: actor,
  model: z.string().optional(), skills: z.array(z.object({ name: z.string() })).optional(),
  state: z.string(), enabled: z.boolean(), access: z.string().optional(),
});
export const member = z.object({
  effective_role: z.string().optional(), id: memberId, display_name: z.string(), active: z.boolean().optional(),
});
const party = z.discriminatedUnion("type", [
  z.object({ type: z.literal("member"), id: memberId }),
  z.object({ type: z.literal("agent"), id: id("agt") }),
]);
export const department = z.object({
  limits, instructions: z.string().optional(),
  id: id("dep"), name: z.string(), description: z.string(), revision: z.number().int().positive(),
  leader: party.or(z.object({ type: z.literal("unknown") })).nullish(), members: z.array(party), routing: z.enum(["leader", "open", "unknown"]),
  state: z.string(),
});
export type Department = z.infer<typeof department>;
type DepartmentFields = {
  name: string;
  description: string;
  instructions?: string;
  leader: string;
  members: string[];
  routing: "leader" | "open";
};
export const connection = z.object({ computer: z.boolean().optional(), runtime_id: id("rtm"), delivery_state: z.string(), scopes: z.array(z.string()).default([]) });
const pointText = z.string().optional().catch(undefined);
const point = z.object({
  step: pointText, order: z.int().nonnegative().optional().catch(undefined),
  key: pointText, work_item_id: itemId.optional().catch(undefined), reason: pointText,
  findings: pointText, cut: z.boolean().optional().catch(undefined), report: pointText, commit: pointText,
}).catch({});
const result = z.object({
  summary: z.string(), values: z.record(z.string(), z.unknown()).optional(),
  open_points: point.array().optional().catch(undefined), merges: point.array().optional().catch(undefined),
  partial: z.boolean().optional().catch(undefined), omitted: z.int().nonnegative().optional().catch(undefined),
}).nullish();
export const approvalFields = {
  approval_owner: z.string().optional(),
  approval_review: z.union([
    z.object({ conversation: z.string().refine(isNyxAgentConversationId), card: z.uuid() }),
    z.object({ card: z.uuid(), organization_id: z.string().min(1), agent_id: z.string().min(1) }),
  ]).optional(),
};
const expectedValue = z.object({
  name: z.string(), type: z.string(), required: z.boolean().optional(),
  choices: z.array(z.string()).optional(), description: z.string().optional(),
});
const failure = z.object({ code: z.string().optional(), message: z.string() }).nullish();
const cost = z.object({
  runs_of_unknown_cost: counter.optional(),
  status: z.enum(["hidden", "unknown", "reported", "incomplete"]),
  spend_micros: counter.nullish(),
});
export const serviceWork = {
  local_working: z.boolean().optional(),
  waits_for_parts: z.boolean().optional(),
  service_wait: z.object({
    item: itemId, agent: id("agt"), service: z.string(), since: z.iso.datetime({ offset: true }),
  }).optional(),
};
export const heldLimit = z.object({
  reason: z.string(), limit: counter, used: counter.nullish(), resets_at: z.string().nullish(),
  department_id: id("dep").nullish(), work_item_id: itemId.nullish(), agent_id: id("agt").nullish(),
});
export const workItem = z.object({
  ...serviceWork,
  contract: z.object({
    contract_id: id("ctr"), version: z.int().positive(), state: z.string(), head: z.int().nonnegative(),
    hash: z.string().regex(/^[a-f0-9]{64}$/),
  }).optional(),
  step: z.object({ run_item_id: itemId, number: z.int().nonnegative(),
    step: z.int().positive().optional(), version: z.int().positive().optional(), kind: z.string(), name: z.string(),
    role: z.string().optional() }).optional(),
  unclaimed_until: z.string().nullish(),
  comment_count: z.number().int().nonnegative().nullish(),
  used_up_limit: heldLimit.nullish(), can_mention_agents: z.boolean().optional(),
  revision: z.number().int().positive().optional(),
  due_at: z.string().nullish(),
  not_before: z.string().nullish(),
  can_continue_now: z.boolean().optional(),
  priority: z.string().optional(),
  created_at: z.string().nullish(),
  updated_at: z.string().nullish(),
  first_agent_started_at: z.string().nullish(),
  closed_at: z.string().nullish(),
  started_from: z.object({ id: itemId, key: z.string() }).optional(),
  cost: z.object({ item: cost, parts: cost.nullish() }).optional(),
  ...approvalFields, local_wait: localWait, approval_agent: id("agt").optional(),
  limits,
  id: itemId, key: z.string(), title: z.string(), goal: z.string(), status: z.string(),
  assignee: actor.extend({ role: z.string().optional() }).nullish(), result, failure,
  expected_values: z.array(expectedValue).optional(),
  unknown_review: z.boolean().optional(),
  reviewer: actor.optional(), leader_review: z.boolean().optional(), revisions_requested: z.number().int().nonnegative().optional(),
  originator: memberId.optional(), leader: actor.nullish(),
  root_id: itemId.nullish(), department_id: id("dep").nullish(), parent_id: itemId.nullish(), parent_open: z.boolean().nullish(),
  acceptance_criteria: z.array(z.string()), blocked_by: z.array(itemId),
  holds: z.array(z.string()), resume_run: id("run").nullish(),
  edit_work: z.enum(["active", "paused", "idle"]).optional(),
  accepts_guidance: z.boolean().optional(),
  guidance: z.object({ run: id("run"), agent: id("agt") }).optional(),
  waiting_for: z.object({ type: z.string(), reason: z.string().nullish(), until: z.string().nullish() }).nullish(),
});
export const run = z.object({
  id: id("run"), state: z.string(), holder: actor, model: z.string().optional(),
  started_at: z.string().nullish(), ended_at: z.string().nullish(),
  progress: z.object({ message: z.string(), percent: z.number().nullish() }).nullish(),
  note: z.string().nullish(), result, failure,
});
export const message = z.object({
  id: id("gdn"), from: actor, recipient: party.nullish(), to: id("agt").nullish(),
  text: z.string(), created_at: z.string(), state: z.string().optional(), taken_by: id("run").nullish(),
});
export type WorkspaceMessage = z.infer<typeof message>;
export const comment = z.object({ mentioned_agents: z.array(id("agt")).optional(), id: id("cmt"), author: actor, text: z.string(), created_at: z.string() });
export const askTimes = {
  created_at: z.iso.datetime({ offset: true }).optional(),
  escalates_at: z.iso.datetime({ offset: true }).optional(),
};
export const question = z.object({
  ...askTimes,
  local_wait: localWait,
  id: id("ask"), from: actor, to: actor, state: z.string(), pass_reason: z.string().nullish(), pass_note: z.string().nullish(), escalated_from: actor.nullish(),
  body: z.object({
    closed: z.boolean().optional(), kind: z.string(), round: z.number().int().positive().optional(), text: z.string().optional(), choices: z.array(z.string()).optional(),
    options: z.array(z.string()).optional(), unclaimed: z.boolean().optional(),
    detail: z.string().nullish(), reason: z.string().optional(), declined_reason: z.string().nullish(),
  }),
  answer: z.object({
    text: z.string().optional(), verdict: z.string().optional(), feedback: z.string().optional(),
    assignee: actor.nullish(), choice: z.string().optional(), note: z.string().optional(),
  }).nullish(),
});
export const invitationRole = z.enum(["viewer", "member", "admin"]);
export const invitation = z.object({ id: id("inv"), role: invitationRole, expires_at: z.string() });
export const invitationPreview = z.object({
  workspace_name: z.string(), role: invitationRole, expires_at: z.string(), current_role: z.string().nullish(),
});
export const createdInvitation = z.object({ invitation, token: z.string().regex(/^[a-zA-Z0-9_-]{43}$/) });
export type InviteRole = z.infer<typeof invitationRole>;
export type Decision = "accept" | "cancel" | "continue" | "reassign";
export const position = z.string().regex(/^\d{19}$/);
export function page<T>(row: z.ZodType<T>) {
  return z.object({
    items: z.array(row).max(30), next_cursor: z.string().max(512).nullish(), as_of: position.nullish(),
  });
}

export type Actor = z.infer<typeof actor>;
export type Membership = z.infer<typeof membership>;
export type Agent = z.infer<typeof agent>;
export function mayReceiveWork(a: Agent) {
  return !a.supports?.includes("commands") && !a.removed && (a.state === "active" || a.state === "paused") && a.may_start?.allowed === true;
}
export type Item = z.infer<typeof workItem>;
export type Run = z.infer<typeof run>;
export type Question = z.infer<typeof question>;
const scheduleFields = {
  name: z.string(), title: z.string(), goal: z.string(), cron: z.string(), time_zone: z.string(),
  assignee: actor.nullish(), department_id: id("dep").nullish(), missed: z.string(), overlap: z.string(),
};
export const recurring = z.object({
  ...scheduleFields, id: id("trg"), revision: z.number().int().positive(), enabled: z.boolean(), originator: memberId,
  switched_off: z.object({ reason: z.string(), by: actor.nullish(), at: z.string() }).nullish(),
  last_fired_at: z.string().nullish(), next_fire_at: z.string().nullish(),
  last: z.object({ id: itemId, key: z.string(), status: z.string(), summary: z.string().nullish() }).optional(),
});
export type Recurring = z.infer<typeof recurring>;
const recurringOp = z.enum(["create", "edit", "pause", "resume", "delete"]);
export type RecurringOp = z.infer<typeof recurringOp>;
const github = z.object({
  repository: z.string().regex(/^[A-Za-z0-9_-]{1,39}\/[A-Za-z0-9._-]{1,100}$/), label: z.string().optional(),
  authors: z.enum(["owner", "member", "collaborator"]).array(), others: z.enum(["list", "ignore"]),
  events: z.string().array(),
});
const issueFields = z.object({
  github, name: z.string(), title: z.string(), goal: z.string(), assignee: actor.nullish(), department_id: id("dep").nullish(),
});
export const githubWork = issueFields.extend({
  id: id("trg"), revision: z.number().int().positive(), enabled: z.boolean(), originator: memberId,
  switched_off: recurring.shape.switched_off, last_fired_at: z.string().nullish(),
  last: z.object({ id: itemId, key: z.string(), status: z.string(), issue: z.number().int().positive(),
    outcome: z.enum(["waiting", "created"]) }).optional(),
});
export type GithubWork = z.infer<typeof githubWork>;
export const githubConnections = z.object({ items: z.object({ name: z.string(), connection: z.string().min(1) }).array() });
export const githubReview = issueFields.extend({
  workspace: workspaceId, workspace_name: z.string(), member: memberId, action: recurringOp,
  id: id("trg").optional(), revision: z.number().optional(), enabled: z.boolean().optional(),
  target_name: z.string().optional(), department_name: z.string().optional(), agent_owner: actor.optional(),
});
export type GithubReview = z.infer<typeof githubReview>;
export const recurringReview = z.union([z.object({ confirmed_at: z.string() }), z.object({
  review: z.string().min(1), expires_at: z.string(), change: githubReview,
}), z.object({
  review: z.string().min(1), expires_at: z.string(),
  change: z.object({
    ...scheduleFields, workspace: workspaceId, workspace_name: z.string(), member: memberId,
    action: recurringOp, target_name: z.string().optional(), department_name: z.string().optional(),
    agent_owner: actor.optional(), owner_type: z.string(),
  }),
})]);
type RecurringCommand = {
  action: RecurringOp; id?: string; revision?: number; title?: string; name?: string; goal?: string;
  assignee?: string; expected_lead?: string; cron?: string; time_zone?: string; missed?: string; overlap?: string;
};
export type Action =
  | { kind: "copy"; item: string; revision: number; assignee: string; due_at?: string; goal?: string }
  | { kind: "archive" | "restore"; revision: number }
  | { kind: "workspace_action"; proposal: string; expected: "archive" | "restore" | "edit_work" | "restart" | "copy" | "remove_agent" | "restore_agent"; assignee?: string; due_at?: string }
  | { kind: "remove_agent" | "restore_agent"; agent: string; revision: number }
  | { kind: "recurring"; command: RecurringCommand }
  | { kind: "recurring"; proposal: string; review: string }
  | { kind: "switch_agent"; agent: string; revision: number; enabled: boolean }
  | { kind: "link_agent_key" | "remove_agent_key"; agent: string; key_id: string }
  | { kind: "add_computer"; name: string }
  | { kind: "add_computer"; proposal: string }
  | { kind: "add_computer"; heca_key: string; proposal?: string }
  | { kind: "confirm_answer"; conversation: string; code: string }
  | { kind: "change_role"; proposal?: string; member: string; role: "owner" | "admin" | "member" | "viewer"; review: string; new_owner?: string }
  | { kind: "start_limit"; proposal: string }
  | { kind: "leave"; proposal?: string; archive?: boolean; review: string; new_owner?: string }
  | { kind: "new_workspace"; starts?: number; name: string; key_prefix: string; organization?: string; access?: Access }
  | { kind: "grant_creation"; agent: string; grant: string; department?: string }
  | { kind: "create_department"; grant?: string; fields: DepartmentFields }
  | { kind: "edit_department"; grant?: string; department: string; revision: number; fields: Partial<DepartmentFields> }
  | { kind: "archive_department"; department: string; revision: number }
  | { kind: "settings"; starts?: number; goal_credits?: string; period_credits?: string; name: string; revision: number; access?: Access;
      max_depth?: number; max_children?: number;
      coordinator?: { action: "remove" } | { action: "appoint"; agent: string; reads_all: true; grant?: string } }
  | { kind: "create"; title: string; goal: string; assignee?: string }
  | { kind: "comment"; item: string; text: string; mentioned_agents?: string[] }
  | { kind: "guidance"; item: string; run: string; text: string }
  | { kind: "connect_nyxid" }
  | { kind: "start"; item: string; revision?: number }
  | { kind: "assign"; item: string; assignee: string; revision?: number }
  | { kind: "route"; ask: string; assignee: string }
  | { kind: "decide"; ask: string; choice: Decision; assignee?: string }
  | { kind: "continue_now"; item: string; revision: number }
  | { kind: "resume"; item: string; run: string; revision?: number }
  | { kind: "cancel"; item: string; reason: string; revision?: number }
  | { kind: "answer"; ask: string; text: string; note?: string }
  | { kind: "edit_work"; item: string; revision: number; title?: string; goal?: string; acceptance_criteria?: string[]; restart?: boolean }
  | { kind: "set_review"; item: string; revision: number; reviewer: { type: "agent"; id: string } | { type: "me" } | { type: "none" } }
  | { kind: "review"; ask: string; approve: boolean; feedback: string };
