import type {
  RuntimeEvent,
  RuntimeRunInterventionInfo,
  RuntimeStepInfo,
  RuntimeToolApprovalRequestInfo,
  RuntimeToolCallInfo,
} from "@/lib/assistant/runtime-event-semantics";
import type { ChatAuthorizationBlocker } from "@/lib/assistant/chat-authorization";
import type { ArtifactContentBlock } from "@/types/assistant";

export type { RuntimeEvent };

type ExtensibleString<T extends string> = T | (string & Record<never, never>);

export type ChatMessageRole = ExtensibleString<"user" | "assistant">;
export type ChatMessageStatus = ExtensibleString<
  "complete" | "streaming" | "error" | "stopped"
>;
export type StoredChatMessageStatus = ExtensibleString<"complete" | "error">;

export interface ChatMessage {
  readonly voice?: {
    readonly session_id: string;
    readonly segment_id: string;
    readonly sealed: boolean;
    readonly complete: boolean;
    readonly interrupted?: boolean;
  } | null;
  readonly voiceGroup?: readonly ChatMessage[];
  readonly anchorId?: string;
  readonly artifactDelivery?: {readonly rejected?: readonly {readonly index: number; readonly filename: string; readonly reason: string}[]; readonly state: string; readonly count: number; readonly recoveryAvailable: boolean; readonly endpoint: string; readonly conversationId: string; readonly messageSeq: number};
  readonly actionOutcome?: import("@/schemas/assistant-nyxagent").NyxAgentHistory["messages"][number]["action_outcome"];
  readonly recovery?: import("@/schemas/assistant-nyxagent").NyxAgentHistory["messages"][number]["recovery"];
  readonly feedback?: { readonly vote: "up" | "down"; readonly comment?: string | null } | null;
  readonly continuation_of?: string | null;
  readonly steering?: Omit<import("@/schemas/assistant-nyxagent").NyxAgentSteering, "outcome"> & { readonly outcome: string } | null;
  readonly artifacts?: ArtifactContentBlock[];
  readonly id: string;
  readonly role: ChatMessageRole;
  readonly content: string;
  readonly timestamp: number;
  readonly status: ChatMessageStatus;
  readonly turnId?: string | null;
  readonly authorId?: string | null;
  readonly authorName?: string | null;
  readonly authorizationBlockers?: ChatAuthorizationBlocker[];
  readonly error?: string | null;
  /** NyxID display metadata; never model-authored reply content. */
  readonly systemNote?: "capacity_wait";
  readonly waitingForCapacity?: boolean;
  /** Waiting for one of the owner's other replies to finish. */
  readonly queued?: boolean;
  readonly capacityWaitStartedAt?: string | null;
  readonly capacityWaitDeadline?: string | null;
  readonly channelDelivery?: { readonly status: string; readonly heard_prefix_chars?: number | null; readonly heard_prefix_matches_sent: boolean } | null;
  readonly channelBotNotices?: readonly (import("@/schemas/assistant-nyxagent").ChannelBotNotice | null)[];
  readonly turnMetadata?: { readonly attempts?: number | null; readonly capacityWaitMs?: number | null } | null;
  readonly errorDetail?: { readonly failureReason?: import("@/schemas/assistant-nyxagent").NyxAgentFailureReason | null; readonly attempts?: number | null; readonly capacityWaitMs?: number | null; readonly upstreamCode?: string | null; readonly stage: string; readonly httpStatus?: number | null; readonly upstreamRequestId?: string | null; readonly responseId?: string | null; readonly continuations: number; readonly turnId: string; readonly occurredAt?: string } | null;
  readonly errorCode?: string | null;
  readonly events?: RuntimeEvent[];
  readonly pendingApproval?: RuntimeToolApprovalRequestInfo;
  readonly pendingRunIntervention?: RuntimeRunInterventionInfo;
  readonly steps?: RuntimeStepInfo[];
  readonly thinking?: string | null;
  readonly toolCalls?: RuntimeToolCallInfo[];
  /** Images a tool returned, fetched through the authenticated assistant client. */
  readonly images?: readonly ChatImage[];
  /** A user message written in a chat app: its platform. */
  readonly via?: string | null;
  readonly activityTotal?: number;
  readonly continuedAfterRestart?: boolean;
  readonly turnStatus?: import("./turn-status").TurnStatus | null;
  /** Settled permission decisions and automatic receipts of this reply's turn. */
  readonly decisions?: readonly import("@/schemas/assistant-nyxagent").NyxAgentAcknowledgement[];
  /** Who started the turn this message opens (`trigger` for an automation). */
  readonly origin?: string | null;
  /** The automation behind an automation-started message. */
  readonly automation?: { readonly triggerId: string; readonly runId: string; readonly label: string } | null;
  /** Skill cards of one proposal (main first), on a virtual card row (#2331). */
  readonly skillCards?: readonly import("@/schemas/assistant-skill-runs").SkillCard[];
  /** A skill run's checklist, on a virtual run row (#2331). */
  readonly skillRun?: import("@/schemas/assistant-skill-runs").SkillRun;
  /** Human skill-card actions that admitted this turn, with the skill's name when known. */
  readonly skillActions?: readonly SkillActionLine[];
}

/** A translated system line for a human skill action (#2331). */
export interface SkillActionLine {
  readonly kind: import("@/schemas/assistant-skill-runs").SkillAction["kind"];
  /** From the card or run record; absent when neither is loaded. */
  readonly name?: string;
}

export interface ChatImage {
  readonly pdf?: import("@/schemas/assistant-nyxagent").NyxAgentAttachment["pdf"];
  readonly origin?: string;
  readonly filename?: string;
  readonly source?: string;
  readonly resultVersion?: string;
  readonly previewKind?: string;
  readonly size?: number;
  readonly expiresAt?: string;
  readonly expired?: boolean;
  readonly imageInput?: "sent" | "unavailable" | "unknown";
  readonly imageInputReason?: string;
  readonly id: string;
  /** Assistant API endpoint, relative to the API root. */
  readonly endpoint: string;
  readonly contentType: string;
  readonly label: string;
}

export interface ConversationRuntimeIdentity {
  readonly actorId?: string;
  readonly commandId?: string;
  readonly runId?: string;
}

export interface ConversationLlmPreferences {
  readonly llmModel?: string;
  readonly llmRoute?: string;
}

export interface ConversationSessionSnapshot {
  readonly preferences?: ConversationLlmPreferences;
  readonly runtime?: ConversationRuntimeIdentity;
}

export interface ConversationMeta {
  readonly id: string;
  readonly title: string;
  readonly createdAt: string;
  readonly updatedAt: string;
  readonly messageCount: number;
  readonly serviceId?: string;
  readonly serviceKind?: string;
  readonly llmRoute?: string | null;
  readonly llmModel?: string | null;
  readonly stateVersion?: number;
  readonly taskStatus?: string | null;
  readonly attentionKind?: string | null;
  readonly attentionSince?: string | null;
  readonly activeStepSummary?: string | null;
}

export interface ConversationSessionMeta extends ConversationMeta {
  readonly actorId?: string;
  readonly commandId?: string;
  readonly runId?: string;
  readonly session?: ConversationSessionSnapshot;
}

export interface StoredChatMessage {
  readonly id: string;
  readonly turnId?: string | null;
  readonly role: ChatMessageRole;
  readonly content: string;
  readonly timestamp: number;
  readonly status: StoredChatMessageStatus;
  readonly error?: string | null;
  readonly authorId?: string | null;
  readonly authorName?: string | null;
  readonly thinking?: string | null;
}

export interface ChatConversationDetail {
  readonly messages: StoredChatMessage[];
  readonly stateVersion: number;
  readonly projectionStatus: "current" | "pending";
}

export interface ChatUsageSummary {
  readonly completionTokens?: number;
  readonly cost?: number;
  readonly latencyMs?: number;
  readonly model?: string;
  readonly promptTokens?: number;
  readonly totalTokens?: number;
}

export interface ChatTarget {
  readonly memberId?: string;
  readonly runId?: string;
  readonly scopeId?: string;
  readonly studioUrl?: string;
  readonly teamId?: string;
  readonly workflowId?: string;
}

export interface ChatHistoryIndex {
  readonly conversations: ConversationMeta[];
  readonly nextCursor?: string | null;
}

export interface ChatSessionState {
  readonly cmaOperations?: readonly import("@/schemas/cma-operation").CmaOperation[];
  readonly clientId: string;
  readonly conversationId?: string;
  readonly expectedTurnCount: number;
  readonly latestTurnId?: string;
  readonly messages: readonly ChatMessage[];
  readonly status:
    | "draft"
    | "streaming"
    | "completed_text"
    | "error"
    | "stopped";
  readonly target?: ChatTarget;
  readonly title: string;
  readonly usage?: ChatUsageSummary;
  readonly runtime?: ConversationRuntimeIdentity;
}
