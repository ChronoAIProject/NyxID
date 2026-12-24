import type { MachineReceipt } from "@/schemas/machine-activity";
import type { ServiceToolOutcome } from "@/schemas/assistant-nyxagent";
import type { AGUIEvent } from "./agui-types";

export type RuntimeEvent = AGUIEvent;

export type RuntimeStepInfo = {
  id?: string;
  name: string;
  status: "running" | "done" | "error";
  startedAt: number;
  finishedAt?: number;
  output?: string;
  error?: string;
  stepType?: string;
};

export type RuntimeToolCallInfo = {
  decision?: import("./activity-decision").ActivityDecision | null;
  machine?: MachineReceipt;
  conversationId?: string;
  id: string;
  name: string;
  status: "running" | "done" | "error" | "unknown";
  startedAt: number;
  finishedAt?: number;
  result?: string;
  error?: string;
  failure?: { readonly reason?: string; readonly kind: string; readonly status?: number; readonly provider_detail?: string } | null;
  memoryRecovery?: {
    readonly failed_activity_id: string;
    readonly part: number;
    readonly total: number;
    readonly committed: boolean;
  } | null;
  serviceOutcome?: ServiceToolOutcome;
};

export type RuntimeToolApprovalRequestInfo = {
  requestId: string;
  toolName: string;
  toolCallId: string;
  argumentsJson: string;
  isDestructive: boolean;
  timeoutSeconds: number;
};

export type RuntimeRunInterventionInfo = {
  key: string;
  kind: "human_input" | "human_approval" | "wait_signal";
  actorId?: string;
  prompt: string;
  runId: string;
  signalName?: string;
  stepId: string;
  timeoutSeconds?: number;
  variableName?: string;
};
