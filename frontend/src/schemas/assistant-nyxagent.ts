import { skillUpdateSchema } from "./agent-skills";
import { historyEnum, isolateHistoryItems } from "./assistant-history-compat";
import { groupTaskProposalSchema } from "./group-task";
import { discordIntakeSchema } from "./channel-bot-health";
import { executionProposalSchema } from "./execution-proposal";
import { collaborationGroupSchema, collaborationDecisionSchema } from "./collaboration-group";
import { platformThreadSchema, platformTurnOriginSchema } from "./platform-personal";
import { agentAvatarFieldSchema } from "./agent-avatar";
import type { AvatarConfig } from "@/lib/assistant/agent-avatar-model";
import { DEFAULT_SCHEDULE_MINIMUM_MINUTES } from "@/lib/automation-limits";
import { z } from "zod";
import { machineReceiptSchema } from "./machine-activity";
import { cmaOperationSchema } from "./cma-operation";
import { notificationSettingsSchema } from "./assistant-notifications";
import { ROSTER_ACTIVITY_STATES } from "../../../shared/agent-avatars/activity";

const conversationId = z.string().regex(/^nyxa-[a-f0-9]{32}$/);

export const nyxAgentTitleSchema = z.object({ title: z.string().trim().min(1).max(200) });

export const serviceToolOutcomeStageSchema = historyEnum([
  "downstream",
  "response_body",
  "policy_refusal",
  "invalid_request",
  "connection_unavailable",
  "transport_unreachable",
  "transport_unknown",
  "turn_stopped",
]);

export const serviceToolOutcomeSchema = z.object({
  stage: serviceToolOutcomeStageSchema,
  downstream_status: z.number().int().min(100).max(599).nullish().transform((value) => value ?? undefined).optional(),
  error_code: z.string().max(64).nullish().transform((value) => value ?? undefined).optional(),
  operation: z.string().max(120).nullish().transform((value) => value ?? undefined).optional(),
  connection_id: z.string().max(64).nullish().transform((value) => value ?? undefined).optional(),
}).nullish().transform((value) => value ?? undefined).catch(undefined).optional();
export type ServiceToolOutcome = NonNullable<z.infer<typeof serviceToolOutcomeSchema>>;

/// A tool call the assistant made during a turn: identifier and status only.
export const nyxAgentTurnActivitySchema = z.object({
  decision: z.object({ kind: z.string(), id: z.string(), state: z.string() }).nullish(),
  machine: machineReceiptSchema.nullable().optional(),
  id: z.string(),
  label: z.string(),
  status: historyEnum(["running", "completed", "error"]),
  started_at: z.string(),
  ended_at: z.string().nullable().default(null),
  failure: z.object({
    kind: z.string(),
    reason: z.string().max(64).nullish().transform((value) => value ?? undefined).optional(),
    status: z.number().int().nullish().transform((value) => value ?? undefined).optional(),
    provider_detail: z.string().max(160).optional().catch(undefined),
  }).nullish(),
  memory_recovery: z.object({
    failed_activity_id: z.uuid(),
    part: z.number().int().min(1).max(10),
    total: z.number().int().min(1).max(10),
    committed: z.boolean().default(false),
  }).refine(({ part, total }) => part <= total).nullish().catch(undefined),
  service_outcome: serviceToolOutcomeSchema,
});
export type NyxAgentTurnActivity = z.infer<typeof nyxAgentTurnActivitySchema>;

/// Attachment readers accept future types; upload policy remains server-owned.
export const nyxAgentAttachmentSchema = z.object({
  filename: z.string().nullable().optional(),
  source: z.string().nullable().optional(),
  result_version: z.string().nullable().optional(),
  preview_kind: z.string().nullable().optional(),
  expires_at: z.string().nullable().optional(),
  id: z.string(),
  content_type: z.string(),
  origin: z.string().optional(),
  pages: z.number().int().nonnegative().nullable().optional(),
  expired: z.boolean().optional(),
  pdf: z.object({
    classification: z.enum(["no_text", "mixed", "text", "unknown"]),
    text_pages: z.array(z.number().int().positive()).max(200),
    image_pages: z.array(z.number().int().positive()).max(200),
    unread_pages: z.array(z.number().int().positive()).max(200),
    reason: z.string().max(64).nullish(),
  }).nullish().catch(undefined),
  image_input: historyEnum(["sent", "unavailable"]).nullable().optional(),
  image_input_reason: z.enum(["agent_unsupported", "model_text_only", "image_input_unsupported", "guest_media_unavailable"]).nullish().catch(undefined),
  size: z.number().int().nonnegative(),
  label: z.string(),
});
export type NyxAgentAttachment = z.infer<typeof nyxAgentAttachmentSchema>;

/// Every thread belongs to an agent: the owner's NyxBot or a specialist.
export const assistantAgentKindSchema = z.enum(["nyxbot", "specialist"]);
export type AssistantAgentKind = z.infer<typeof assistantAgentKindSchema>;
export const assistantAgentStatusSchema = z.enum(["running", "idle", "destroyed"]);

/**
 * What guests (members of the agent's chats other than you) may do with one
 * of a specialist's services: look things up only, use it (look up, create and
 * act, but never change or delete what exists; the default), or everything the
 * specialist may.
 */
export const assistantGuestAccessSchema = z.enum(["read", "use", "all"]);
export type AssistantGuestAccess = z.infer<typeof assistantGuestAccessSchema>;
export type AssistantAgentStatus = z.infer<typeof assistantAgentStatusSchema>;

/// The agent a thread belongs to, as carried on each conversation.
export const nyxAgentConversationAgentSchema = z.object({
  id: z.string(),
  kind: historyEnum(["nyxbot", "specialist"]),
  name: z.string(),
  display_name: z.string().nullable().optional(),
  avatar: agentAvatarFieldSchema,
  /** A destroyed agent's threads are read-only. */
  destroyed: z.boolean().default(false),
});
export type NyxAgentConversationAgent = z.infer<typeof nyxAgentConversationAgentSchema>;

// `access_mode` is still returned (always "full") for older clients; every
// chat runs with Full access, so it is deliberately not parsed.
/** The channel bot and chat a thread answers. */
export const nyxAgentChannelOriginSchema = z.object({
  parent_chat_id: z.string().nullable().optional(), thread_id: z.string().nullable().optional(), parent_title: z.string().nullable().optional(),
  platform: z.string(),
  /** The channel bot connection; groups the bot's chats in the sidebar. */
  channel_agent_id: z.string().nullable().default(null),
  bot_label: z.string().nullable().default(null),
  chat_id: z.string().nullable().default(null),
  /** `private`, `group` or `channel`; null for chats not seen since 0.35. */
  chat_kind: z.string().nullable().default(null),
  chat_title: z.string().nullable().default(null),
});
export type NyxAgentChannelOrigin = z.infer<typeof nyxAgentChannelOriginSchema>;
export const nyxAgentConversationSchema = z.object({
  /** Server-authored privacy boundary for the specialist handoff UI. */
  handoff_eligible: z.boolean().optional(),
  workspace_review: z.boolean().optional(),
  id: conversationId,
  title: z.string(),
  platform_thread: platformThreadSchema.nullish(),
  title_source: historyEnum(["provisional", "generated", "user"]).optional(),
  model: z.string(),
  reasoning_effort: z.string().nullish(),
  model_unavailable: z.boolean().optional(),
  created_at: z.string(),
  last_message_at: z.string(),
  message_count: z.number().int().nonnegative(),
  pending_acknowledgements: z.number().int().nonnegative().default(0),
  active_turn: z
    .object({
      platform_origin: platformTurnOriginSchema.nullish(),
      turn_id: z.string(),
      reply: z.object({
        message_id: z.string(),
        block_id: z.string(),
        cursor: z.number().int().nonnegative(),
        text: z.string(),
      }).nullish(),
      response_id: z.string().nullish(),
      queued: z.boolean().optional(),
      waiting_for_capacity: z.boolean().optional(),
      capacity_wait_note_origin: z.string().nullish(),
      engine_request_started_at: z.string().nullish(),
      capacity_wait_started_at: z.string().nullish(),
      capacity_wait_deadline: z.string().nullish(),
      steering_allowed: z.boolean().optional(),
      stop_requested: z.boolean().optional(),
      continuations: z.number().int().nonnegative().optional(),
      activity_total: z.number().int().nonnegative().nullish().transform((value) => value ?? undefined).optional(),
      continued_after_restart: z.boolean().optional(),
      started_at: z.string(),
      activities: z.array(nyxAgentTurnActivitySchema).default([]),
      attachments: z.array(nyxAgentAttachmentSchema).default([]),
    })
    .nullable(),
  context_reset_at: z.string().nullable(),
  policy_notice_at: z.string().nullish(),
  context_reset_reason: z.string().nullable().optional(),
  /** `orchestrator` on NyxBot's threads, `subagent` on a specialist's. */
  role: historyEnum(["orchestrator", "subagent"]).default("orchestrator"),
  /** The owning agent; null only when the server could not resolve it. */
  agent: nyxAgentConversationAgentSchema.nullable().default(null),
  /** Wake-up events queued for this thread's next turn. */
  pending_events: z.number().int().nonnegative().default(0),
  gallery_skill: z.object({
    slug: z.string(),
    state: z.enum(["queued", "admitted", "cancelled", "unavailable"]),
  }).optional(),
  gallery_skillset: z.object({
    slug: z.string(),
    state: z.enum(["queued", "admitted", "cancelled", "unavailable"]),
  }).nullish(),
  /** Set on threads that answer one of the user's channel bots. */
  channel: nyxAgentChannelOriginSchema.nullable().default(null),
});
/**
 * `orchestrator` is an instruction NyxBot sent to a specialist; `event` is a
 * server-authored NyxID notice that woke the agent.
 */
export const nyxAgentMessageRoleSchema = historyEnum(["user", "assistant", "orchestrator", "event"]);
export type NyxAgentMessageRole = z.infer<typeof nyxAgentMessageRoleSchema>;
export const nyxAgentSteeringSchema = z.object({
  client_request_id: z.string(),
  outcome: z.enum(["applied", "may_not_have_applied", "refused"]),
  code: z.string().nullable(),
});
export type NyxAgentSteering = z.infer<typeof nyxAgentSteeringSchema>;
export const nyxAgentCapabilitiesSchema = z.object({
  steer: z.object({ max_chars: z.number().int().positive(), max_per_turn: z.number().int().positive() }).nullable(),
});
export const nyxAgentRecoverySchema = z.object({
  status: historyEnum(["available", "review"]),
  reason: z.string(),
  text: z.string().nullable(),
  attachments: z.array(z.string()),
});
export type NyxAgentRecovery = z.infer<typeof nyxAgentRecoverySchema>;
const nyxAgentFailureReasonSchema = z.object({
  model_route: z.object({ reason: z.string(), unknown_fields: z.array(z.string()) }).nullish(),
  source: z.string(),
  stage: z.string(),
  code: z.string(),
  http_status: z.number().int().nullish(),
  nyxid_error_code: z.number().int().nullish(),
});
export type NyxAgentFailureReason = z.infer<typeof nyxAgentFailureReasonSchema>;
const channelBotNoticeSchema = z.object({
  kind: z.string(),
  platform: z.string(),
  bot_label: z.string().nullish(),
  bot_username: z.string().nullish(),
  agent: z.string().nullish(),
});
export type ChannelBotNotice = z.infer<typeof channelBotNoticeSchema>;

const hostedConnectSchema = z.object({
  id: z.string().uuid(),
  service_slug: z.string(),
  service_name: z.string(),
});
export type HostedConnect = z.infer<typeof hostedConnectSchema>;

const turnMetadataSchema = z.object({
  workspace_ask: z.object({
    workspace: z.string().regex(/^wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$/),
    item: z.string().regex(/^wrk_[0-7][0-9a-hjkmnp-tv-z]{25}$/).nullish(),
    ask: z.string().regex(/^ask_[0-7][0-9a-hjkmnp-tv-z]{25}$/),
    count: z.number().int().positive(), kind: z.string(), shortened: z.boolean(),
    sender: z.string(), title: z.string(), question: z.string(),
    sender_fallback: z.boolean().optional(), title_fallback: z.boolean().optional(),
  }).optional().catch(undefined),
  connect_links: z.array(hostedConnectSchema).optional(),
  machine_handoff: z.object({ machine: z.string(), requested: z.boolean() }).nullish().catch(null),
  model_policy_notice: z.string().optional(),
  channel_bot_notices: z.array(channelBotNoticeSchema.nullable().catch(null)).optional(),
  attempts: z.number().int().nonnegative().nullish(),
  capacity_wait_ms: z.number().nonnegative().nullish(),
  failure_reason: nyxAgentFailureReasonSchema.nullish(),
  channel_delivery: z.object({status:z.string(),heard_prefix_chars:z.number().int().nonnegative().nullish(),heard_prefix_matches_sent:z.boolean()}).nullish(),
});
export type WorkspaceAskNotice = z.infer<typeof turnMetadataSchema>["workspace_ask"];
export const nyxAgentActionOutcomeSchema = z.object({
  summary: z.string(),
  complete: z.boolean(),
  actions: z.array(z.object({
    activity_id: z.string(), label: z.string(), status: z.string(), summary: z.string(),
  })),
  retry_warning: z.string().nullish(),
});
export const nyxAgentMessageSchema = z.object({
  voice: z.object({
    session_id: z.string(),
    segment_id: z.string(),
    sealed: z.boolean(),
    complete: z.boolean(),
    interrupted: z.boolean().optional(),
  }).nullish(),
  artifact_delivery: z.object({state: z.string(),count: z.number().int().nonnegative(),recovery_available: z.boolean(),rejected: z.array(z.object({index: z.number().int().nonnegative(), filename: z.string(), reason: z.string()})).default([])}).nullable().optional(),
  action_outcome: nyxAgentActionOutcomeSchema.nullish(),
  platform_origin: platformTurnOriginSchema.nullish(),
  recovery: nyxAgentRecoverySchema.nullable().optional(),
  feedback: z.object({ vote: historyEnum(["up", "down"]), comment: z.string().nullish(), updated_at: z.string().optional() }).nullish(),
  steering: nyxAgentSteeringSchema.extend({ outcome: historyEnum(["applied", "may_not_have_applied", "refused"]) }).nullish(),
  continuation_of: z.string().nullish(),
  id: z.string(),
  seq: z.number().int().positive(),
  turn_id: z.string(),
  role: nyxAgentMessageRoleSchema,
  text: z.string(),
  status: historyEnum(["completed", "failed"]),
  error_code: z.string().nullable(),
  upstream_error_code: z.string().nullable().optional(),
  turn_metadata: turnMetadataSchema.nullish(),
  error_detail: z.object({
    attempts: z.number().int().nonnegative().nullish(),
    capacity_wait_ms: z.number().nonnegative().nullish(),
    stage: z.string(),
    http_status: z.number().int().nullable(),
    upstream_request_id: z.string().nullable(),
    response_id: z.string().nullable(),
    continuations: z.number().int().nonnegative(),
    turn_id: z.string(),
    occurred_at: z.string(),
  }).nullable().optional(),
  created_at: z.string(),
  activities: z.array(nyxAgentTurnActivitySchema).default([]),
  attachments: z.array(nyxAgentAttachmentSchema).default([]),
  activity_total: z.number().int().nonnegative().nullish().transform((value) => value ?? undefined).optional(),
  continued_after_restart: z.boolean().optional(),
  /** A user message written in a chat app: its platform. */
  via: z.string().nullish(),
  execution_pending: z.boolean().optional(),
  /** Who started the turn this message opens; absent on older rows. */
  origin: z.string().nullish(),
  /** The automation an automation-started message came from, while its run is retained. */
  automation: z.object({ trigger_id: z.string(), run_id: z.string(), label: z.string() }).nullish(),
});
/** How NyxBot asks before acting: never, for sensitive/destructive actions, or for every change. */
export const nyxAgentAccessModeSchema = z.enum(["autopilot", "nyxmode", "ask_every_time"]);
export type NyxAgentAccessMode = z.infer<typeof nyxAgentAccessModeSchema>;

export const keyServiceReviewSchema = z.object({
  name: z.string(),
  slug: z.string().min(1),
  all_operations: z.boolean(),
  read_only: z.boolean(),
  operations: z.array(z.string().min(1)).max(256),
  has_known_operations: z.boolean(),
});
export type KeyServiceReview = z.infer<typeof keyServiceReviewSchema>;

/** Why an action card was raised: its risk, the access mode that asked, and which policy. */
export const cardLinesSchema = z.array(z.object({ template: z.string(), name: z.string(), detail: z.string() }));
export type CardLines = z.infer<typeof cardLinesSchema>;
export const nyxAgentActionConfirmationSchema = z.object({
  presentation: z.object({ lines: cardLinesSchema, identifiers: z.array(z.string()) }).nullish(),
  mandatory: z.enum(["zoho_lark_archive", "cma_creation"]).nullish().catch(undefined),
  key_request: z.object({
    name: z.string().min(1),
    services: z.array(keyServiceReviewSchema).max(8),
  }).nullish(),
  workspace_message: z.object({ text: z.string().min(1) }).nullish(),
  workspace_request: z.object({
    title: z.string().min(1).nullish(),
    text: z.string().min(1),
    criteria: z.array(z.string()).optional(),
  }).nullish(),
  image_publication: z.object({
    draft_id: z.string().uuid(), company: z.string(), company_url: z.string().url().nullish(), caption: z.string(),
    attachment_id: z.string().uuid(), conversation_id: z.string(),
    content_type: z.enum(["image/png", "image/jpeg"]), label: z.string(),
  }).nullish(),
  risk: z.enum(["read", "change", "sensitive", "destructive"]),
  access_mode: nyxAgentAccessModeSchema.nullish(),
  reason: z.enum(["access_mode", "webhook", "policy", "approval", "org_connection", "delegation"]).catch("access_mode"),
});
export type NyxAgentActionConfirmation = z.infer<typeof nyxAgentActionConfirmationSchema>;

/** One NyxAgent model offered for selection. */
export const nyxAgentModelSchema = z.object({
  default_reasoning_effort: z.string().nullish().catch(undefined),
  supported_reasoning_efforts: z.array(z.string()).nullish().catch(undefined),
  policy_order: z.number().int().nonnegative().optional(),
  id: z.string(),
  label: z.string(),
  available: z.boolean(),
  description: z.string().nullish(),
  input_modalities: z.array(z.string()).nullish().catch(undefined),
});
export type NyxAgentModel = z.infer<typeof nyxAgentModelSchema>;

const automationReviewScheduleSchema = z.object({
  kind: z.string(),
  description: z.string(),
  expression: z.string().nullish(),
  timezone: z.string().nullish(),
  amount: z.number().int().positive().nullish(),
  unit: z.enum(["minutes", "hours", "days"]).nullish(),
  anchor: z.string().nullish(),
  at: z.string().nullish(),
  start: z.string().nullish(),
  end: z.string().nullish(),
  max_runs: z.number().int().positive().nullish(),
  grace_seconds: z.number().int().positive().nullish(),
});
export type AutomationReviewSchedule = z.infer<typeof automationReviewScheduleSchema>;

const automationReviewDeliverToSchema = z.discriminatedUnion("type", [
  z.object({ type: z.literal("thread") }),
  z.object({ type: z.literal("notification") }),
  z.object({
    type: z.literal("chat"),
    chat_id: z.string(),
    label: z.string().nullish(),
    platform: z.string().nullish(),
  }),
]);
export type AutomationReviewDeliverTo = z.infer<typeof automationReviewDeliverToSchema>;

const automationReviewStateSchema = z.object({
  label: z.string(),
  status: z.enum(["active", "disabled"]),
  schedule: automationReviewScheduleSchema.nullish(),
  overlap: z.enum(["skip", "queue"]),
  agent_id: z.string().nullish(),
  agent_name: z.string().nullish(),
  thread_policy: z.enum(["home", "dedicated", "new"]).nullish(),
  instruction: z.string().nullish(),
  deliver_to: automationReviewDeliverToSchema.nullish(),
  confirmation_policy: z.enum(["changes", "destructive"]).nullish(),
});
export type AutomationReviewState = z.infer<typeof automationReviewStateSchema>;

export const nyxAgentAutomationUpdateReviewSchema = z.object({
  trigger_id: z.string(),
  source: z.enum(["schedule", "webhook"]),
  changed_fields: z.array(z.string()),
  unchanged_fields: z.array(z.string()),
  current: automationReviewStateSchema,
  proposed: automationReviewStateSchema,
  stale: z.boolean().default(false),
});
export type NyxAgentAutomationUpdateReview = z.infer<typeof nyxAgentAutomationUpdateReviewSchema>;

export const nyxAgentAcknowledgementSchema = skillUpdateSchema.extend({
  review_path: z.string().optional(),
  connect_own: z.object({
    supported: z.boolean(), catalog_service_id: z.string().optional(), service_slug: z.string().optional(),
    reason: z.string().optional(), instructions: z.string().optional(),
  }).nullish(),
  workspace_arguments: z.string().nullish(),
  review_ids: z.array(z.string()).optional(),
  creation_turn_id: z.string().nullish(),
  /** The tool call (turn activity) this card or receipt belongs to. */
  activity_id: z.string().nullish(),
  authored_skill: z.object({ agent_id: z.string(), proposal_id: z.string(), revision: z.number(), skills_revision: z.number() }).nullish(),
  automation_update: nyxAgentAutomationUpdateReviewSchema.nullish(),
  machine_context: z.object({
    agent_id: z.string(),
    node_id: z.string(),
    mode: z.string().nullish(),
    expected_revision: z.number().int(),
  }).nullish(),
  continuation_owner: z.literal("server").nullish(),
  continuation_receipt_id: z.string().uuid().nullish(),
  trigger_run_id: z.string().nullable().optional(),
  id: z.string().uuid(),
  kind: z.enum(["service", "account", "action", "operations", "skills", "machine", "saved_login"]),
  status: z.enum(["pending", "allowed", "denied", "expired", "used"]),
  summary: z.string(),
  link: z.string().nullish(),
  /** `orchestrator`: a specialist's request that NyxBot decides (the user may too). */
  decider: z.enum(["user", "orchestrator"]).default("user"),
  decided_by: z.string().nullable().default(null),
  reason: z.string().nullable().default(null),
  confirmation: nyxAgentActionConfirmationSchema.nullish(),
  service_slug: z.string().nullable(),
  service_name: z.string().nullable(),
  tool_name: z.string().nullable(),
  created_at: z.string(),
  decided_at: z.string().nullable(),
  expires_at: z.string(),
});
export type NyxAgentAcknowledgement = z.infer<typeof nyxAgentAcknowledgementSchema>;

export const approvalPresentationSchema = z.object({
  operation: z.string(),
  target: z.string().nullish(),
  raw_request: z.string().nullish(),
  agent_note: z.string().nullish(),
});
export type ApprovalPresentationSchema = z.infer<typeof approvalPresentationSchema>;

/// A proxy approval raised by the chat's key. A decision destination can bind
/// it to the original owner chat instead of the ordinary approvals API.
export const nyxAgentApprovalSchema = z.object({
  decision_destination: z.literal("originating_owner_chat").nullish(),
  execution_proposal: executionProposalSchema.nullish(),
  status: z.enum(["pending", "approved", "rejected", "expired", "cancelled"]).optional(),
  review_path: z.string().optional(),
  id: z.string(),
  service_slug: z.string(),
  service_name: z.string(),
  summary: z.string(),
  presentation: approvalPresentationSchema.nullish(),
  approval_mode: z.enum(["per_request", "grant"]),
  agent_key_prefix: z.string().default(""),
  created_at: z.string(),
  expires_at: z.string(),
});
export type NyxAgentApproval = z.infer<typeof nyxAgentApprovalSchema>;

/// Something outside the chat the thread is waiting for (a bot being
/// created, a service being connected, the owner verifying a chat app).
/// NyxID resumes the thread by itself when it happens.
export const nyxAgentWaitingSchema = z.object({
  kind: z.string(),
  title: z.string(),
  /** What NyxID has seen so far, when that explains a long wait. */
  detail: z.string().nullable().default(null),
  since: z.string(),
  expires_at: z.string().nullable().default(null),
});
export type NyxAgentWaiting = z.infer<typeof nyxAgentWaitingSchema>;

const historyBodySchema = z.object({
  workspace_cards: z.boolean().optional(),
  unsupported_history_items: z.number().int().positive().optional(),
  cma_operations: z.array(cmaOperationSchema).default([]),
  conversation: nyxAgentConversationSchema,
  messages: z.array(nyxAgentMessageSchema),
  acknowledgements: z.array(nyxAgentAcknowledgementSchema).default([]),
  approvals: z.array(nyxAgentApprovalSchema).default([]),
  approval_history: z.array(nyxAgentApprovalSchema).optional(),
  waiting: z.array(nyxAgentWaitingSchema).default([]),
  before_seq: z.number().int().positive().nullable(),
});
export const nyxAgentHistorySchema = z.preprocess(
  (value) => isolateHistoryItems(value, {
    acknowledgements: nyxAgentAcknowledgementSchema,
    approvals: nyxAgentApprovalSchema,
    approval_history: nyxAgentApprovalSchema,
  }),
  historyBodySchema,
);
export const nyxAgentIndexSchema = z.object({
  conversations: z.array(nyxAgentConversationSchema),
  next_cursor: z.string().nullable(),
});
const block = z.object({ type: z.literal("text"), block_id: z.string(), text: z.string() });
const base = z.object({ cursor: z.number().int().positive() });
export const nyxAgentEventSchema = z.discriminatedUnion("event", [
  base.extend({
    event: z.literal("turn.status"),
    conversation_id: conversationId,
    turn_id: z.string(),
    started_at: z.string().optional(),
    status: z.enum(["running", "waiting"]),
    queued: z.boolean().optional(),
    waiting_for_capacity: z.boolean().optional(),
    engine_accepted: z.boolean().optional(),
    capacity_wait_note_origin: z.string().nullish(),
    engine_request_started_at: z.string().nullish(),
    capacity_wait_started_at: z.string().nullish(),
    capacity_wait_deadline: z.string().nullish(),
  }),
  base.extend({ event: z.literal("turn.continuing"), turn_id: z.string(), continuation: z.number().int().positive() }),
  base.extend({
    event: z.literal("turn.notice"),
    code: z.enum(["context_reset", "image_input_unavailable", "retrying"]),
    message: z.string(),
  }),
  base.extend({
    event: z.literal("message.started"),
    message_id: z.string(),
    role: z.literal("assistant"),
  }),
  base.extend({
    event: z.literal("block.started"),
    message_id: z.string(),
    block_id: z.string(),
    index: z.number().int().nonnegative(),
    block,
  }),
  base.extend({ event: z.literal("block.delta"), block_id: z.string(), text: z.string() }),
  base.extend({ event: z.literal("block.completed"), block_id: z.string(), block }),
  base.extend({ event: z.literal("message.completed"), message_id: z.string() }),
  base.extend({
    event: z.literal("turn.completed"),
    turn_id: z.string(),
    status: z.enum(["completed", "failed", "cancelled"]),
    turn_metadata: turnMetadataSchema.nullish(),
    error: z.object({
      attempts: z.number().int().nonnegative().nullish(), capacity_wait_ms: z.number().nonnegative().nullish(),
      code: z.string(), message: z.string(), upstream_error_code: z.string().nullish(),
      stage: z.string().optional(), http_status: z.number().nullish(),
      upstream_request_id: z.string().nullish(), response_id: z.string().nullish(),
    }).nullable(),
  }),
]);
export type NyxAgentConversation = z.infer<typeof nyxAgentConversationSchema>;
export type NyxAgentHistory = z.infer<typeof nyxAgentHistorySchema>;

export const voicePreferencesSchema = z.object({
  service_id: z.string().uuid(),
  connection_id: z.string().uuid().nullable(),
  key_source: z.enum(["platform", "own"]),
  model: z.string().min(1).max(128).regex(/^[A-Za-z0-9_.-]+$/),
  voice: z.string().max(128).nullable(),
  input_mode: z.enum(["push_to_talk", "automatic"]),
  language: z.string().max(35).nullable(),
  notify_on_completion: z.boolean(),
});
export const nyxAgentSettingsSchema = z.object({
  access_mode: nyxAgentAccessModeSchema.default("nyxmode"),
  voice: voicePreferencesSchema.nullish(),
  timezone: z.string().nullable().optional(),
  schedule_minimum_minutes: z
    .number()
    .int()
    .min(DEFAULT_SCHEDULE_MINIMUM_MINUTES)
    .optional(),
  trigger_runs_per_hour: z.number().int().positive().optional(),
  trigger_runs_per_day: z.number().int().positive().optional(),
  max_auto_continuations: z.number().int().min(0).max(32).optional(),
  max_auto_continuations_limit: z.number().int().positive().optional(),
  skip_destructive_confirmation: z.boolean(),
  max_live_subagents: z.number().int().nonnegative(),
  max_concurrent_subagent_turns: z.number().int().nonnegative(),
  max_live_subagents_limit: z.number().int().nonnegative(),
  max_concurrent_subagent_turns_limit: z.number().int().positive(),
  /** Agent-to-agent hand-offs in a group per message you send (0 turns them off). */
  max_group_handoffs: z.number().int().nonnegative().default(6),
  /** Hand-offs per hour across all your groups. */
  max_group_handoffs_per_hour: z.number().int().nonnegative().default(60),
  max_group_handoffs_limit: z.number().int().nonnegative().default(24),
  max_group_handoffs_per_hour_limit: z
    .number()
    .int()
    .nonnegative()
    .default(600),
  specialist_access_requests: z.enum(["denied", "routed_to_nyxbot"]).default("denied"),
  /** Additive: per-kind push switches for the Notifications feed; absent on older servers. */
  notifications: notificationSettingsSchema.optional(),
  workspace_ask_chat: z.boolean().optional(),
  system_skills_for_specialists: z.enum(["default", "override"]).optional(),
});
export type NyxAgentSettings = z.infer<typeof nyxAgentSettingsSchema>;
export type NyxAgentSettingsUpdate = Partial<
  Pick<
    NyxAgentSettings,
    | "voice"
    | "timezone"
    | "schedule_minimum_minutes"
    | "trigger_runs_per_hour"
    | "trigger_runs_per_day"
    | "skip_destructive_confirmation"
    | "access_mode"
    | "max_auto_continuations"
    | "max_live_subagents"
    | "max_concurrent_subagent_turns"
    | "max_group_handoffs"
    | "max_group_handoffs_per_hour"
    | "specialist_access_requests"
    | "notifications"
    | "workspace_ask_chat"
    | "system_skills_for_specialists"
  >
>;

/** The settings form. The access mode replaces the legacy destructive-action switch. */
export function nyxAgentSettingsFormSchema(limits: {
  readonly max_live_subagents_limit: number;
  readonly max_concurrent_subagent_turns_limit: number;
  readonly max_group_handoffs_limit: number;
  readonly max_group_handoffs_per_hour_limit: number;
}) {
  const whole = (min: number, max: number) =>
    z
      .number({ error: "Enter a whole number" })
      .int("Enter a whole number")
      .min(min, `Must be at least ${String(min)}`)
      .max(max, `Must be at most ${String(max)}`);
  return z.object({
    access_mode: nyxAgentAccessModeSchema,
    max_auto_continuations: whole(0, 32),
    max_live_subagents: whole(0, limits.max_live_subagents_limit),
    max_concurrent_subagent_turns: whole(1, limits.max_concurrent_subagent_turns_limit),
    max_group_handoffs: whole(0, limits.max_group_handoffs_limit),
    max_group_handoffs_per_hour: whole(0, limits.max_group_handoffs_per_hour_limit),
    specialist_access_requests: z.enum(["denied", "routed_to_nyxbot"]),
    system_skills_for_specialists: z.enum(["default", "override"]),
  });
}
export type NyxAgentSettingsForm = z.infer<ReturnType<typeof nyxAgentSettingsFormSchema>>;

/** A specialist's permission request awaiting NyxBot (or the user). */
export const assistantAgentRequestSchema = z.object({
  status: z.string().optional(),
  code: z.string().optional(),
  review_path: z.string().optional(),
  request_id: z.string(),
  /** The requesting agent's name. */
  agent: z.string(),
  agent_id: z.string().nullable().default(null),
  /** The thread holding the request card. */
  conversation_id: conversationId,
  kind: z.string(),
  service_slug: z.string().nullable().default(null),
  summary: z.string(),
  requested_by: z.string().nullable().default(null),
  expires_at: z.string(),
});
export type AssistantAgentRequest = z.infer<typeof assistantAgentRequestSchema>;

export const ASSISTANT_AGENT_DISPLAY_NAME_MAX = 40;
export const ASSISTANT_AGENT_PERSONA_MAX = 2000;
export const ASSISTANT_AGENT_VOICE_INSTRUCTIONS_MAX = 2000;

export const guestReadinessSchema = z.object({
  status: z.enum(["ready", "pending", "setting_up", "not_ready"]),
  reason: z.string().nullish(),
  fix: z.string().nullish(),
});
export type GuestReadiness = z.infer<typeof guestReadinessSchema>;
export function isGuestSetupPending(readiness: { status: string; reason?: string | null }) {
  return readiness.status === "pending" ||
    (readiness.status === "not_ready" && readiness.reason === "profile_unknown");
}
export const agentConfigurationSchema = z.object({
  instructions_present: z.boolean(),
  persona_present: z.boolean(),
  memory_notes: z.number().int().nonnegative(),
  skills: z.number().int().nonnegative(),
  service_grants: z.number().int().nonnegative(),
  account_read: z.boolean(),
});
export type AgentConfiguration = z.infer<typeof agentConfigurationSchema>;
export const guestReadinessSettingsSchema = guestReadinessSchema.extend({
  configuration: agentConfigurationSchema.nullish(),
  conversation_overrides: z.array(z.string()).default([]),
  conversation_overrides_truncated: z.boolean().default(false),
});


const agentThreadActivitySchema = z.object({
  conversation_id: z.string(),
  state: z.enum(ROSTER_ACTIVITY_STATES),
});

const agentThreadActivitiesSchema = z.array(z.unknown()).transform((items) =>
  items.flatMap((item) => {
    const result = agentThreadActivitySchema.safeParse(item);
    return result.success ? [result.data] : [];
  }),
);

export const assistantAgentActivitySchema = z.object({
  agents: z.array(z.object({
    agent_id: z.string(),
    threads: agentThreadActivitiesSchema,
  })),
});

export const assistantAgentSchema = z.object({
  guest_readiness: guestReadinessSchema.nullish(),
  share_role: z.enum(["manager", "user"]).nullable().optional(),
  owner_id: z.string().optional(),
  owner_name: z.string().nullable().optional(),
  owner_kind: z.enum(["person", "org"]).optional(),
  org_role: z.enum(["admin", "member", "viewer"]).nullable().optional(),
  can_maintain: z.boolean().optional(),
  can_use: z.boolean().optional(),
  can_govern: z.boolean().optional(),
  id: z.string(),
  kind: assistantAgentKindSchema,
  /** The @handle (fixed "NyxBot" for NyxBot). */
  name: z.string(),
  /** A friendly name the user chose ("Luna"); shown instead of the handle. */
  display_name: z.string().nullable().default(null),
  /** The chosen avatar; absent derives the default from the agent id. */
  avatar: agentAvatarFieldSchema,
  /** Personality and tone the user asked for; style only, never authority. */
  persona: z.string().nullable().default(null),
  voice_instructions: z.string().nullable().optional(),
  description: z.string().default(""),
  model: z.string().optional(),
  reasoning_effort: z.string().nullish(),
  model_unavailable: z.boolean().optional(),
  access_mode_override: nyxAgentAccessModeSchema.nullable().optional(),
  channel_checking_notice: z.boolean().optional(),
  specialty: z.string().nullable().default(null),
  created_by: z.enum(["user", "nyxbot"]).catch("user"),
  status: assistantAgentStatusSchema,
  activity: agentThreadActivitiesSchema.optional().catch(undefined),
  /** Granted service slugs (specialists). */
  services: z.array(z.string()).default([]),
  machines: z.array(z.string()).optional(),
  logins: z.array(z.string()).optional(),
  account_read: z.boolean().default(false),
  guest_approval_refusals: z.array(z.object({
    service_id: z.string(),
    service_name: z.string(),
    method: z.string(),
    path_template: z.string().nullable(),
    reason: z.string(),
    last_refused_at: z.string(),
  })).optional(),
  /** What guests (other members of the agent's chats) may do with each service. */
  guest_access: z.record(z.string(), assistantGuestAccessSchema.catch("use")).default({}),
  pending_requests: z.array(assistantAgentRequestSchema).default([]),
  last_reply: z
    .object({
      seq: z.number().int(),
      status: z.string(),
      text: z.string(),
      created_at: z.string(),
    })
    .nullable()
    .default(null),
  home_conversation_id: conversationId.nullable().default(null),
  memory_count: z.number().int().nonnegative().default(0),
  created_at: z.string(),
  last_active_at: z.string(),
  destroyed_at: z.string().nullable().default(null),
  pending_acknowledgements: z.number().int().nonnegative().default(0),
  /** Channel bots that reach this agent. */
  channels: z
    .array(
      z.object({
        id: z.string(),
        platform: z.string(),
        bot_label: z.string(),
        status: z.string(),
      }),
    )
    .default([]),
});
export type AssistantAgent = z.infer<typeof assistantAgentSchema>;

export const assistantAgentListSchema = z.object({
  agents: z.array(assistantAgentSchema),
  destroyed_truncated: z.boolean().optional(),
  limits: nyxAgentSettingsSchema,
});
export type AssistantAgentList = z.infer<typeof assistantAgentListSchema>;

export const assistantAgentMemoryNoteSchema = z.object({
  id: z.string(),
  text: z.string(),
  created_at: z.string(),
  updated_at: z.string(),
});
export type AssistantAgentMemoryNote = z.infer<typeof assistantAgentMemoryNoteSchema>;

export const assistantAgentDetailSchema = z.object({
  agent: assistantAgentSchema,
  memory: z.array(assistantAgentMemoryNoteSchema).default([]),
  threads: z
    .array(
      z.object({
        id: conversationId,
        title: z.string(),
        last_message_at: z.string(),
        channel: z.object({ platform: z.string() }).nullable().default(null),
        running: z.boolean().default(false),
      }),
    )
    .default([]),
});
export type AssistantAgentDetail = z.infer<typeof assistantAgentDetailSchema>;

export const assistantAgentCreatedSchema = z.object({
  id: z.string(),
  name: z.string(),
  home_conversation_id: conversationId,
});

export const ASSISTANT_AGENT_NAME = /^[a-z0-9][a-z0-9-]{0,31}$/;
export const ASSISTANT_AGENT_RESERVED_NAMES: ReadonlySet<string> = new Set([
  "user",
  "nyxbot",
  "nyxid",
  "owner",
  "system",
]);
const agentName = z
  .string()
  .trim()
  .regex(
    ASSISTANT_AGENT_NAME,
    "Use 1 to 32 lowercase letters, digits or hyphens, starting with a letter or digit. Use Display name for other characters or spaces.",
  )
  .refine(
    (value) => !ASSISTANT_AGENT_RESERVED_NAMES.has(value),
    "That @handle is reserved. Choose another name.",
  );
const agentDescription = z
  .string()
  .trim()
  .min(1, "Describe what this agent does")
  .max(2048, "Keep the description under 2048 characters");
/** Empty clears it. */
const agentDisplayName = z
  .string()
  .trim()
  .max(
    ASSISTANT_AGENT_DISPLAY_NAME_MAX,
    `Keep the display name under ${String(ASSISTANT_AGENT_DISPLAY_NAME_MAX)} characters`,
  );
/** Empty clears it. */
const agentPersona = z
  .string()
  .trim()
  .max(
    ASSISTANT_AGENT_PERSONA_MAX,
    `Keep the persona under ${String(ASSISTANT_AGENT_PERSONA_MAX)} characters`,
  );
const agentVoiceInstructions = z.string().trim().max(
  ASSISTANT_AGENT_VOICE_INSTRUCTIONS_MAX,
  `Keep voice instructions under ${String(ASSISTANT_AGENT_VOICE_INSTRUCTIONS_MAX)} characters`,
);

/** "New agent": a specialist with its role, optional style and starting grants. */
export const assistantAgentCreateSchema = z.object({
  org: z.string().optional(),
  name: agentName,
  display_name: agentDisplayName.optional(),
  description: agentDescription,
  persona: agentPersona.optional(),
  voice_instructions: agentVoiceInstructions.optional(),
  machines: z.array(z.string()).max(64).optional(),
  logins: z.array(z.string()).max(64).optional(),
  services: z.array(z.string()),
  account_read: z.boolean(),
});
export type AssistantAgentCreate = z.infer<typeof assistantAgentCreateSchema>;

/** Editing an agent: NyxBot keeps its name and its description is optional. */
export function assistantAgentProfileSchema(kind: AssistantAgentKind) {
  return kind === "nyxbot"
    ? z.object({
        name: z.string(),
        display_name: agentDisplayName,
        description: z.string().trim().max(2048, "Keep the notes under 2048 characters"),
        persona: agentPersona,
        voice_instructions: agentVoiceInstructions.optional(),
        model: z.string().optional(),
        reasoning_effort: z.string().nullish(),
        access_mode_override: nyxAgentAccessModeSchema.nullable().optional(),
        channel_checking_notice: z.boolean().optional(),
      })
    : z.object({
        name: agentName,
        display_name: agentDisplayName,
        description: agentDescription,
        persona: agentPersona,
        voice_instructions: agentVoiceInstructions.optional(),
        model: z.string().optional(),
        reasoning_effort: z.string().nullish(),
        access_mode_override: nyxAgentAccessModeSchema.nullable().optional(),
        channel_checking_notice: z.boolean().optional(),
      });
}
/** A PATCH to an agent: only the fields that changed. `null` clears the override. */
export type AssistantAgentUpdate = {
  name?: string;
  description?: string;
  display_name?: string;
  persona?: string;
  voice_instructions?: string;
  model?: string;
  reasoning_effort?: string | null;
  access_mode_override?: NyxAgentAccessMode | null;
  channel_checking_notice?: boolean;
  /** An object sets the avatar; null clears it back to the derived default. */
  avatar?: AvatarConfig | null;
};
export type AssistantAgentProfile = {
  name: string;
  display_name: string;
  description: string;
  persona: string;
  voice_instructions?: string;
  model?: string;
  reasoning_effort?: string | null;
  access_mode_override?: "autopilot" | "nyxmode" | "ask_every_time" | null;
  channel_checking_notice?: boolean;
};

export const assistantAgentGrantsSchema = z.object({
  machines: z.array(z.string()).optional(),
  logins: z.array(z.string()).optional(),
  services: z.array(z.string()),
  account_read: z.boolean(),
  /** Guest access by service slug; services left out keep their level. */
  guest_access: z.record(z.string(), assistantGuestAccessSchema),
});
/** What the grants endpoint takes: levels only for services whose level changed. */
export const assistantAgentGrantsRequestSchema = z.object({
  machines: z.array(z.string()).optional(),
  logins: z.array(z.string()).optional(),
  services: z.array(z.string()),
  account_read: z.boolean(),
  guest_access: z.record(z.string(), assistantGuestAccessSchema).optional(),
});
export type AssistantAgentGrants = z.infer<typeof assistantAgentGrantsSchema>;
export type AssistantAgentGrantsRequest = z.infer<typeof assistantAgentGrantsRequestSchema>;

export const assistantAgentDestroyedSchema = z.object({ id: z.string(), destroyed_at: z.string() });

/** A channel bot that reaches one of the owner's agents. */
export const nyxAgentChannelAgentSchema = z.object({
  can_manage: z.boolean().optional(),
  guest_access_description: z.string().optional(),
  org_specialist: z
    .object({
      org_id: z.string(),
      guest_enabled: z.boolean(),
      delegated_service_ids: z.array(z.string()),
      daily_credits: z.string().nullish(),
      guest_revision: z.string().optional(),
      default_daily_credits: z.string().optional(),
    })
    .optional(),
  guest_readiness: guestReadinessSchema.nullish(),
  follow_readiness: z
    .enum(["ready", "unavailable"])
    .catch("unavailable")
    .optional(),
  id: z.string(),
  channel_bot_id: z.string(),
  platform: z.string(),
  bot_label: z.string(),
  bot_username: z.string().nullable().default(null),
  transport: z.string(),
  gateway_source: z.object({ type: z.string() }).optional(),
  gateway_native_phase: z.string().optional(),
  gateway_native_activation: z.string().optional(),
  gateway_native_activation_detail: z.string().optional(),
  gateway_fallback_reason: z.string().optional(),
  gateway_native_delivery: z.string().optional(),
  discord_intake: discordIntakeSchema.optional(),
  gateway_next_retry_at: z.string().optional(),
  gateway_retry_available_at: z.string().optional(),
  /** `pending`, `active` or `failed`. */
  status: z.string(),
  last_error: z.string().nullable().default(null),
  owner_linked: z.boolean().optional(),
  /** The agent this bot reaches; null means the owner's NyxBot. */
  agent_id: z.string().nullable().default(null),
  /** The organization that owns the bot; null for the user's own bot. */
  org_id: z.string().nullable().default(null),
  /** Who may talk to the agent in private chats with the bot. */
  private_chats: z.enum(["owner", "everyone"]).catch("owner"),
  private_chat_posts: z.boolean().default(false),
  listen_only: z.boolean().optional(),
  /** `ok`, `failing`, `interrupted`, or `media_failed`; null before a message is judged. */
  delivery_status: z.string().nullable().default(null),
  delivery_error: z.string().nullable().default(null),
  /** Plain words for `delivery_error`. */
  delivery_reason: z.string().nullable().default(null),
  delivery_failed_at: z.string().nullable().default(null),
  /** While the owner has not verified: what NyxID saw from the bot. */
  inbound_hint: z.string().nullable().default(null),
  created_at: z.string(),
});
export type NyxAgentChannelAgent = z.infer<typeof nyxAgentChannelAgentSchema>;
export const nyxAgentChannelListSchema = z.object({
  channel_agents: z.array(nyxAgentChannelAgentSchema),
});
/** The one-time owner link. Only an https URL is ever opened. */
export const nyxAgentChannelLinkSchema = z.object({
  code: z.string(),
  url: z
    .string()
    .nullable()
    .default(null)
    .transform((value) => (value && /^https:\/\/[^\s]+$/.test(value) ? value : null)),
  expires_at: z.string(),
  instructions: z.string(),
});
export type NyxAgentChannelLink = z.infer<typeof nyxAgentChannelLinkSchema>;
export const nyxAgentChannelConnectSchema = z.object({
  channel_agent: nyxAgentChannelAgentSchema,
  link: nyxAgentChannelLinkSchema,
});
export type NyxAgentChannelConnect = z.infer<typeof nyxAgentChannelConnectSchema>;
/** A chat a channel bot is in: a private chat, group, channel or topic. */
export const nyxAgentChannelChatSchema = z.object({
  guest_conversation_id: z.string().optional(),
  can_manage: z.boolean().optional(),
  guest_readiness: guestReadinessSchema.nullish(),
  parent_chat_id: z.string().nullable().optional(),
  has_thread_history: z.boolean().optional(),
  threads: z.enum(["follow", "off"]).catch("off").optional(),
  threads_setting: z.enum(["follow", "off"]).nullable().catch(null).optional(),
  thread_capabilities: z.object({ thread_reply: z.boolean(), thread_follow: z.boolean(), thread_history: z.boolean() }).optional(),
  followed_thread_count: z.number().int().nonnegative().optional(),
  follow_readiness: z.string().optional(),
  follow_guidance: z.string().nullable().optional(),
  id: z.string(),
  channel_agent_id: z.string(),
  platform: z.string(),
  bot_label: z.string(),
  /** `private`, `group` or `channel`; null until the chat speaks again. */
  kind: z.string().nullable().default(null),
  title: z.string().nullable().default(null),
  /** The agent this chat reaches instead of the bot's; null: the bot's. */
  agent_id: z.string().nullable().default(null),
  /** `all` answers every message; `mention` only mentions and replies. */
  reply_mode: z.enum(["mention", "all"]).catch("mention"),
  listen_only: z.boolean().nullish(),
  /**
   * Who may talk to the agent: members too, or only the user (private
   * chats: the bot's setting). Groups open once the user has talked there.
   */
  members: z.enum(["everyone", "owner"]).catch("owner"),
  /** The user's explicit choice; null follows the default. */
  members_setting: z.enum(["everyone", "owner"]).nullable().catch(null).default(null),
  owner_seen: z.boolean().default(false),
  /** Private chats: the user's own chat with the bot. */
  owner: z.boolean().default(false),
  allow_posts: z.boolean().default(false),
  conversation_id: z.string().nullable().default(null),
  last_message_at: z.string().nullable().default(null),
});
export type NyxAgentChannelChat = z.infer<typeof nyxAgentChannelChatSchema>;
export const nyxAgentChannelChatListSchema = z.object({
  chats: z.array(nyxAgentChannelChatSchema),
});
export const nyxAgentChannelChatUpdatedSchema = z.object({
  chat: nyxAgentChannelChatSchema,
  warning: z.string().optional(),
  note: z.string().optional(),
});
export type NyxAgentChannelChatUpdated = z.infer<typeof nyxAgentChannelChatUpdatedSchema>;
export type NyxAgentChannelChatSettings = Partial<{
  listen_only: boolean | null;
  threads: "follow" | "off";
  reply_mode: "mention" | "all";
  /** `default` lets members talk once the user has talked there. */
  members: "everyone" | "owner" | "default";
  allow_posts: boolean;
  /** An agent ID, or `default` for the bot's agent. */
  agent_id: string;
}>;

export const nyxAgentChannelLinkedSchema = z.object({
  channel_agent_id: z.string(),
  /** The linked agent's name. */
  agent: z.string(),
  changed: z.boolean(),
});

/// Group chats: the owner plus 1..8 of their agents.
export const ASSISTANT_GROUP_MAX_MEMBERS = 8;
export const ASSISTANT_GROUP_NAME_MAX = 60;

export const assistantGroupMemberSchema = z.object({
  id: z.string(),
  mention_handle: z.string().optional(),
  name: z.string(),
  display_name: z.string().nullable().optional(),
  avatar: agentAvatarFieldSchema,
  kind: assistantAgentKindSchema,
  destroyed: z.boolean().default(false),
  unavailable: z.boolean().optional(),
  unavailable_reason: z.string().nullable().optional(),
  shared: z.boolean().optional(),
  owner_name: z.string().nullable().optional(),
  conversation_id: z.string().nullable().optional(),
  working: z.boolean().default(false),
});
export type AssistantGroupMember = z.infer<typeof assistantGroupMemberSchema>;

export const groupPersonSchema = z.object({ id: z.string(), display_name: z.string(), handle: z.string().optional() });

export const assistantGroupSchema = z.object({
  collaboration: collaborationGroupSchema.optional(),
  owner: z.object({ type: z.enum(["personal", "org"]), id: z.string(), name: z.string() }).optional(),
  participants: z.array(groupPersonSchema).optional(),
  your_role: z.enum(["creator", "admin", "participant"]).optional(),
  id: z.string(),
  name: z.string(),
  members: z.array(assistantGroupMemberSchema),
  /** Answers user messages that mention no one: NyxBot when it is a member. */
  lead_agent_id: z.string(),
  default_recipient_ids: z.array(z.string()).optional(),
  working_agent_ids: z.array(z.string()).default([]),
  message_count: z.number().int().nonnegative().default(0),
  last_message_at: z.string().nullable().default(null),
  created_at: z.string(),
});
export type AssistantGroup = z.infer<typeof assistantGroupSchema>;

export const assistantGroupListSchema = z.object({ groups: z.array(assistantGroupSchema) });

export const assistantGroupMessageSchema = z.object({
  task_proposal: groupTaskProposalSchema.optional().catch(undefined),
  requester_user_id: z.string().optional(),
  execution_mode: z.enum(["owner", "org_member", "shared", "guest"]).optional(),
  feedback: z.object({ vote: z.enum(["up", "down"]), comment: z.string().nullable().optional(), updated_at: z.string().optional() }).nullable().optional(),
  activities: z.array(nyxAgentTurnActivitySchema).optional(),
  author: groupPersonSchema.optional(),
  attachments: z.array(nyxAgentAttachmentSchema).optional(),
  id: z.string(),
  seq: z.number().int().positive(),
  /** `notice` is a NyxID-authored system line (members joined, renamed, ...). */
  role: z.enum(["user", "agent", "notice"]),
  /** The speaking agent, set on `agent` messages. */
  agent: z
    .object({ id: z.string(), name: z.string(), display_name: z.string().nullable().optional(), avatar: agentAvatarFieldSchema, kind: assistantAgentKindSchema })
    .nullable()
    .default(null),
  text: z.string(),
  recipient_agent_ids: z.array(z.string()).optional(),
  mentioned_participant_ids: z.array(z.string()).optional(),
  created_at: z.string(),
});
export type AssistantGroupMessage = z.infer<typeof assistantGroupMessageSchema>;

/** A member's action card waiting for the owner; answered by posting its phrase. */
export const assistantGroupPendingActionSchema = z.object({
  conversation_id: z.string(),
  acknowledgement_id: z.string().optional(),
  approval_request_id: z.string().optional(),
  agent_id: z.string().nullable().optional(),
  summary: z.string(),
  /** "yes 1234": posting it confirms; "no 1234" cancels. */
  confirm_phrase: z.string().regex(/^yes \d{4}$/).optional(),
  triggering_person: groupPersonSchema.optional(),
  can_decide: z.boolean().optional(),
  authored_skill: z.boolean().optional(),
  review_url: z.string().optional(),
  expires_at: z.string(),
});
export type AssistantGroupPendingAction = z.infer<typeof assistantGroupPendingActionSchema>;

export const assistantGroupMessagesSchema = z.object({
  task_proposal_messages: z.array(assistantGroupMessageSchema).optional(),
  collaboration_decisions: z.array(collaborationDecisionSchema).optional(),
  group: assistantGroupSchema,
  pending_actions: z.array(assistantGroupPendingActionSchema).default([]),
  /** Ascending by `seq`. */
  messages: z.array(assistantGroupMessageSchema),
  /** Pass as `before_seq` to read the next older page; null at the start. */
  before_seq: z.number().int().positive().nullable().default(null),
});
export type AssistantGroupMessages = z.infer<typeof assistantGroupMessagesSchema>;

export const assistantGroupPostedSchema = z.object({
  message: assistantGroupMessageSchema,
  addressed_agent_ids: z.array(z.string()).default([]),
});
export type AssistantGroupPosted = z.infer<typeof assistantGroupPostedSchema>;

/** "New group" and group settings: a name and its agents. */
export const assistantGroupFormSchema = z.object({
  collaboration: z.boolean().optional(),
  org: z.string().optional(),
  participant_user_ids: z.array(z.string()).max(16).optional(),
  lead_agent_id: z.string().optional(),
  name: z
    .string()
    .trim()
    .min(1, "Name the group")
    .max(ASSISTANT_GROUP_NAME_MAX, `Keep the name under ${String(ASSISTANT_GROUP_NAME_MAX)} characters`),
  member_agent_ids: z
    .array(z.string())
    .min(1, "Pick at least one agent")
    .max(ASSISTANT_GROUP_MAX_MEMBERS, `A group has at most ${String(ASSISTANT_GROUP_MAX_MEMBERS)} agents`),
});
export type AssistantGroupForm = z.infer<typeof assistantGroupFormSchema>;
export type AssistantGroupUpdate = Partial<Omit<AssistantGroupForm, "org">> & { leave?: boolean };

export const ASSISTANT_MEMORY_NOTE_MAX = 500;
export const assistantMemoryNoteSchema = z.object({
  text: z
    .string()
    .trim()
    .min(1, "Enter a shared note")
    .max(ASSISTANT_MEMORY_NOTE_MAX),
});

export const nyxAgentChannelThreadSchema = z.object({
  busy_count: z.number().optional(), dropped_message_count: z.number().optional(),
  id: z.string(), parent_chat_id: z.string().nullable(), conversation_id: z.string().nullable(),
  agent_id: z.string().nullable(), label: z.string(),
  state: z.enum(["opening", "active", "stopped", "expired", "unavailable"]).catch("unavailable"),
  kind: z.string().nullable(), followed_at: z.string().nullable(), last_admitted_at: z.string().nullable(),
  expires_at: z.string().nullable(), context_status: z.string(), context_message_count: z.number(),
  follow_readiness: z.string(),
});
export type NyxAgentChannelThread = z.infer<typeof nyxAgentChannelThreadSchema>;
export const nyxAgentChannelThreadListSchema = z.object({
  threads: z.array(nyxAgentChannelThreadSchema), next_cursor: z.string().nullable(),
});
export const nyxAgentChannelThreadStoppedSchema = z.object({ thread: nyxAgentChannelThreadSchema });

/** Organization settings expose only the organization-owned live-specialist cap. */
export const nyxBotOrgLimitSchema = z.object({
  org_id: z.string(), name: z.string(), slug: z.string(),
  role: z.enum(["admin", "member"]), can_edit: z.boolean(),
  live_specialists: z.number().int().nonnegative(),
  max_live_subagents: z.number().int().nonnegative(),
});
export const nyxBotOrgLimitsSchema = z.object({
  organizations: z.array(nyxBotOrgLimitSchema),
  max_live_subagents_limit: z.number().int().nonnegative(),
});
export function nyxBotOrgLimitFormSchema(ceiling: number) {
  return z.object({max_live_subagents: z.number({error:"Enter a whole number"})
    .int("Enter a whole number").min(0,"Must be at least 0")
    .max(ceiling, `Must be at most ${String(ceiling)}`)});
}
export type NyxBotOrgLimit = z.infer<typeof nyxBotOrgLimitSchema>;
export type NyxBotOrgLimits = z.infer<typeof nyxBotOrgLimitsSchema>;
