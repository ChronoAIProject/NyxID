export const AGUIEventType = {
  RUN_STARTED: "RUN_STARTED",
  RUN_FINISHED: "RUN_FINISHED",
  RUN_ERROR: "RUN_ERROR",
  RUN_STOPPED: "RUN_STOPPED",
  STEP_STARTED: "STEP_STARTED",
  STEP_FINISHED: "STEP_FINISHED",
  TEXT_MESSAGE_START: "TEXT_MESSAGE_START",
  TEXT_MESSAGE_CONTENT: "TEXT_MESSAGE_CONTENT",
  TEXT_MESSAGE_END: "TEXT_MESSAGE_END",
  STATE_SNAPSHOT: "STATE_SNAPSHOT",
  TOOL_CALL_START: "TOOL_CALL_START",
  TOOL_CALL_END: "TOOL_CALL_END",
  TOOL_APPROVAL_REQUEST: "TOOL_APPROVAL_REQUEST",
  HUMAN_INPUT_REQUEST: "HUMAN_INPUT_REQUEST",
  HUMAN_INPUT_RESPONSE: "HUMAN_INPUT_RESPONSE",
  MEDIA_CONTENT: "MEDIA_CONTENT",
  CUSTOM: "CUSTOM",
} as const;

export type AGUIEventType = (typeof AGUIEventType)[keyof typeof AGUIEventType];

interface EventBase {
  readonly type: AGUIEventType;
  readonly timestamp?: number;
}

export interface RunStartedEvent extends EventBase {
  readonly type: typeof AGUIEventType.RUN_STARTED;
  readonly actorId?: string;
  readonly commandId?: string;
  readonly correlationId?: string;
  readonly threadId: string;
  readonly runId: string;
}

export interface RunFinishedEvent extends EventBase {
  readonly type: typeof AGUIEventType.RUN_FINISHED;
  readonly commandId?: string;
  readonly correlationId?: string;
  readonly threadId?: string;
  readonly runId?: string;
  readonly result?: unknown;
}

export interface RunErrorEvent extends EventBase {
  readonly type: typeof AGUIEventType.RUN_ERROR;
  readonly code?: string;
  readonly commandId?: string;
  readonly correlationId?: string;
  readonly message: string;
  readonly runId?: string;
}

export interface RunStoppedEvent extends EventBase {
  readonly type: typeof AGUIEventType.RUN_STOPPED;
  readonly reason?: string;
  readonly runId?: string;
}

export interface StepStartedEvent extends EventBase {
  readonly type: typeof AGUIEventType.STEP_STARTED;
  readonly stepName: string;
}

export interface StepFinishedEvent extends EventBase {
  readonly type: typeof AGUIEventType.STEP_FINISHED;
  readonly stepName: string;
}

export interface TextMessageStartEvent extends EventBase {
  readonly type: typeof AGUIEventType.TEXT_MESSAGE_START;
  readonly messageId: string;
  readonly role: string;
}

export interface TextMessageContentEvent extends EventBase {
  readonly type: typeof AGUIEventType.TEXT_MESSAGE_CONTENT;
  readonly messageId: string;
  readonly delta: string;
}

export interface TextMessageEndEvent extends EventBase {
  readonly type: typeof AGUIEventType.TEXT_MESSAGE_END;
  readonly messageId: string;
  readonly delta?: string;
  readonly message?: string;
}

export interface StateSnapshotEvent extends EventBase {
  readonly type: typeof AGUIEventType.STATE_SNAPSHOT;
  readonly snapshot: unknown;
}

export interface ToolCallStartEvent extends EventBase {
  readonly type: typeof AGUIEventType.TOOL_CALL_START;
  readonly toolCallId: string;
  readonly toolName: string;
}

export interface ToolCallEndEvent extends EventBase {
  readonly type: typeof AGUIEventType.TOOL_CALL_END;
  readonly toolCallId: string;
  readonly result?: string;
}

export interface ToolApprovalRequestEvent extends EventBase {
  readonly type: typeof AGUIEventType.TOOL_APPROVAL_REQUEST;
  readonly argumentsJson: string;
  readonly isDestructive: boolean;
  readonly requestId: string;
  readonly timeoutSeconds: number;
  readonly toolCallId: string;
  readonly toolName: string;
}

export interface HumanInputRequestEvent extends EventBase {
  readonly type: typeof AGUIEventType.HUMAN_INPUT_REQUEST;
  readonly metadata?: Record<string, string>;
  readonly prompt: string;
  readonly runId: string;
  readonly stepId: string;
  readonly suspensionType: string;
  readonly timeoutSeconds: number;
}

export interface HumanInputResponseEvent extends EventBase {
  readonly type: typeof AGUIEventType.HUMAN_INPUT_RESPONSE;
  readonly approved: boolean;
  readonly runId: string;
  readonly stepId: string;
  readonly userInput?: string;
}

export interface MediaContentEvent extends EventBase {
  readonly type: typeof AGUIEventType.MEDIA_CONTENT;
  readonly dataBase64?: string;
  readonly kind?: string;
  readonly mediaType?: string;
  readonly name?: string;
  readonly text?: string;
  readonly uri?: string;
}

export interface CustomEvent extends EventBase {
  readonly type: typeof AGUIEventType.CUSTOM;
  readonly name: string;
  readonly value?: unknown;
}

export type AGUIEvent =
  | RunStartedEvent
  | RunFinishedEvent
  | RunErrorEvent
  | RunStoppedEvent
  | StepStartedEvent
  | StepFinishedEvent
  | TextMessageStartEvent
  | TextMessageContentEvent
  | TextMessageEndEvent
  | StateSnapshotEvent
  | ToolCallStartEvent
  | ToolCallEndEvent
  | ToolApprovalRequestEvent
  | HumanInputRequestEvent
  | HumanInputResponseEvent
  | MediaContentEvent
  | CustomEvent;
