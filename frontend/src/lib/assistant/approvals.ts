import { primaryActionLabel } from "@/lib/approval-labels";
import type { ApprovalRequestItem } from "@/types/approvals";
import type {
  ApprovalCardContentBlock,
  ApprovalDecision,
  ApprovalDecisionChannel,
} from "@/types/assistant";

/**
 * A real `/approvals/requests` row shaped for the assistant approval
 * card. Unlike the mock `ApprovalListEntry` there is no conversation —
 * real approval requests originate from agent/proxy activity, not from
 * assistant chat turns.
 */
export interface AssistantApprovalEntry {
  readonly requestId: string;
  readonly serviceName: string;
  readonly requestedAt: string;
  readonly decidedAt: string | null;
  readonly block: ApprovalCardContentBlock;
  /** The agent or key that asked, as the server labels it; null when unlabelled. */
  readonly requesterLabel?: string | null;
  /** What kind of action this is, when the request says; null when it does not. */
  readonly kind?: ApprovalKind | null;
}

/**
 * "What kind" fact on an approval card. Derived only from the request's own
 * `verb` and `is_destructive` fields; anything else is unknown and not shown.
 */
export type ApprovalKind = "look" | "change" | "undo";

export function approvalKind(
  request: Pick<ApprovalRequestItem, "verb" | "is_destructive">,
): ApprovalKind | null {
  if (request.is_destructive === true || request.verb === "destructive") return "undo";
  if (request.verb === "write") return "change";
  if (request.verb === "read") return "look";
  return null;
}

/** NyxID "rejected" ⇄ assistant-block "denied" (PRD §5.5). */
function toDecision(
  status: ApprovalRequestItem["status"],
): ApprovalDecision | null {
  switch (status) {
    case "pending":
      return null;
    case "approved":
      return "approved";
    case "rejected":
      return "denied";
    case "expired":
      return "expired";
  }
}

/** The decide paths stamp web/telegram/mobile/push; push is the mobile app. */
function toDecisionChannel(
  channel: string | null,
): ApprovalDecisionChannel | null {
  switch (channel) {
    case "web":
      return "web";
    case "telegram":
      return "telegram";
    case "mobile":
    case "push":
      return "mobile";
    default:
      return null;
  }
}

export function toAssistantApprovalEntry(
  request: ApprovalRequestItem,
  grantDurationSec: number | null = null,
): AssistantApprovalEntry {
  return {
    requestId: request.id,
    serviceName: request.service_name,
    requestedAt: request.created_at,
    decidedAt: request.decided_at,
    requesterLabel: request.requester_label,
    kind: approvalKind(request),
    block: {
      type: "approval_card",
      block_id: request.id,
      approval_request_id: request.id,
      decision_destination: request.decision_destination,
      ...(request.execution_proposal ? { execution_proposal: request.execution_proposal } : {}),
      ...(request.presentation ? { presentation: request.presentation } : {}),
      body: primaryActionLabel(request),
      service_slug: request.service_slug,
      agent_key_prefix: request.requester_label ?? request.requester_type,
      approval_mode: request.approval_mode,
      grant_duration_sec:
        request.approval_mode === "grant" ? (request.grant_expiry_days == null ? grantDurationSec : request.grant_expiry_days * 86400) : null,
      expires_at: request.expires_at,
      decision: toDecision(request.status),
      decision_channel: toDecisionChannel(request.decision_channel),
    },
  };
}
