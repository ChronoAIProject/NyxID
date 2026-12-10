import { z } from "zod";
import {
  automationReferenceSchema,
  utf8Length,
  type Automation,
  type AutomationSchedule,
  type CreateAutomationInput,
  type UpdateAutomationInput,
} from "./automationContracts";

export type AutomationPrefill = {
  label: string;
  agent_id: string;
  instruction: string;
  confirmation_policy: "changes" | "destructive";
  thread_policy?: "home" | "dedicated" | "new" | null;
};

export function automationEditorDraft(
  timezone: string,
  row?: Automation,
  prefill?: AutomationPrefill,
  agentId = "",
  now = Date.now(),
) {
  const nextHour = new Date(now + 3_600_000).toISOString();
  const schedule = row?.schedule;
  const delivery = row?.delivery;
  const verification = row?.verification;
  const source = row
    ? (row.source ??
      (verification?.mode === "schedule" ? "schedule" : "webhook"))
    : prefill
      ? "webhook"
      : "schedule";
  return {
    label: row?.label ?? prefill?.label ?? "",
    source: source as "schedule" | "webhook",
    kind: schedule?.kind ?? "cron",
    expression: schedule?.kind === "cron" ? schedule.expression : "0 8 * * 1-5",
    timezone: schedule?.kind === "cron" ? schedule.timezone : timezone,
    amount: schedule?.kind === "every" ? String(schedule.amount) : "1",
    unit: schedule?.kind === "every" ? schedule.unit : ("hours" as const),
    anchor: schedule?.kind === "every" ? schedule.anchor : nextHour,
    at: schedule?.kind === "at" ? schedule.at : nextHour,
    start: schedule?.start ?? "",
    end: schedule?.end ?? "",
    maxRuns: schedule?.max_runs?.toString() ?? "",
    graceSeconds: schedule?.grace_seconds?.toString() ?? "",
    overlap: row?.overlap ?? ("skip" as const),
    delivery: delivery?.type ?? ("assistant" as const),
    agentId:
      delivery?.type === "assistant"
        ? delivery.agent_id
        : (prefill?.agent_id ?? agentId),
    instruction:
      delivery?.type === "assistant"
        ? delivery.instruction
        : (prefill?.instruction ?? ""),
    thread:
      (delivery?.type === "assistant"
        ? delivery.thread_policy
        : prefill?.thread_policy) ?? ("default" as const),
    confirmation:
      (delivery?.type === "assistant"
        ? delivery.confirmation_policy
        : prefill?.confirmation_policy) ?? ("changes" as const),
    destination:
      delivery?.type === "assistant"
        ? delivery.deliver_to.type
        : ("thread" as const),
    chat:
      delivery?.type === "assistant" && delivery.deliver_to.type === "chat"
        ? delivery.deliver_to.chat_id
        : "",
    webhookUrl: delivery?.type === "webhook" ? delivery.url : "",
    conversation: delivery?.type === "agent" ? delivery.conversation_id : "",
    verification:
      verification?.mode === "hmac_sha256"
        ? ("hmac" as const)
        : verification?.mode === "token"
          ? verification.location
          : ("bearer" as const),
    signatureHeader:
      verification?.mode === "hmac_sha256"
        ? verification.header_name
        : "X-Hub-Signature-256",
  };
}

export type AutomationEditorDraft = ReturnType<typeof automationEditorDraft>;
export type AutomationEditorField = keyof AutomationEditorDraft;

export class AutomationEditorValidationError extends Error {
  constructor(
    readonly field: AutomationEditorField,
    message: string,
  ) {
    super(message);
  }
}

function check(
  condition: boolean,
  field: AutomationEditorField,
  message: string,
): asserts condition {
  if (!condition) throw new AutomationEditorValidationError(field, message);
}

const instantSchema = z.string().datetime({ offset: true });

function instant(value: string, field: AutomationEditorField): string {
  const normalized = value.trim();
  check(
    instantSchema.safeParse(normalized).success,
    field,
    "Enter a date and time with a timezone offset",
  );
  return normalized;
}

function positiveInteger(
  value: string,
  maximum: number,
  field: AutomationEditorField,
) {
  const normalized = value.trim();
  const number = Number(normalized);
  check(
    /^\d+$/.test(normalized) &&
      Number.isSafeInteger(number) &&
      number >= 1 &&
      number <= maximum,
    field,
    "Enter a whole number within the allowed range",
  );
  return number;
}

export function automationEditorSchedule(
  draft: AutomationEditorDraft,
): AutomationSchedule {
  const limits = {
    start: draft.start.trim() ? instant(draft.start, "start") : undefined,
    end: draft.end.trim() ? instant(draft.end, "end") : undefined,
    max_runs: draft.maxRuns.trim()
      ? positiveInteger(draft.maxRuns, 1_000_000, "maxRuns")
      : undefined,
    grace_seconds: draft.graceSeconds.trim()
      ? positiveInteger(draft.graceSeconds, 86_400, "graceSeconds")
      : undefined,
  };
  if (limits.start && limits.end) {
    check(
      Date.parse(limits.start) < Date.parse(limits.end),
      "end",
      "End must be after the start",
    );
  }
  if (draft.kind === "cron") {
    const expression = draft.expression.trim();
    const timezone = draft.timezone.trim();
    check(
      expression.length <= 256 && expression.split(/\s+/).length === 5,
      "expression",
      "Cron needs five fields",
    );
    try {
      new Intl.DateTimeFormat("en", { timeZone: timezone });
    } catch {
      throw new AutomationEditorValidationError(
        "timezone",
        "Enter an IANA timezone",
      );
    }
    check(timezone.length <= 100, "timezone", "Enter an IANA timezone");
    return { kind: "cron", expression, timezone, ...limits };
  }
  if (draft.kind === "every") {
    return {
      kind: "every",
      amount: positiveInteger(draft.amount, 4_294_967_295, "amount"),
      unit: draft.unit,
      anchor: instant(draft.anchor, "anchor"),
      ...limits,
    };
  }
  return { kind: "at", at: instant(draft.at, "at"), ...limits };
}

function deliveryInput(draft: AutomationEditorDraft): Automation["delivery"] {
  switch (draft.delivery) {
    case "assistant": {
      const agentId = draft.agentId.trim();
      check(
        automationReferenceSchema.safeParse(agentId).success,
        "agentId",
        "Choose an agent",
      );
      check(
        !!draft.instruction.trim() && utf8Length(draft.instruction) <= 8192,
        "instruction",
        "Enter an instruction of up to 8 KB",
      );
      const chatId = draft.chat.trim();
      if (draft.destination === "chat") {
        check(
          automationReferenceSchema.safeParse(chatId).success,
          "chat",
          "Choose a chat that allows posts",
        );
      }
      return {
        type: "assistant",
        agent_id: agentId,
        instruction: draft.instruction,
        thread_policy: draft.thread === "default" ? null : draft.thread,
        confirmation_policy: draft.confirmation,
        deliver_to:
          draft.destination === "chat"
            ? { type: "chat", chat_id: chatId }
            : { type: draft.destination },
      };
    }
    case "webhook": {
      const url = draft.webhookUrl.trim();
      let valid = false;
      try {
        const destination = new URL(url);
        valid =
          destination.protocol === "https:" &&
          !destination.username &&
          !destination.password;
      } catch {
        // The error below does not echo the supplied URL.
      }
      check(valid, "webhookUrl", "Enter a public HTTPS URL");
      return { type: "webhook", url };
    }
    case "agent": {
      const conversationId = draft.conversation.trim();
      check(
        automationReferenceSchema.safeParse(conversationId).success,
        "conversation",
        "Enter the device conversation ID",
      );
      return { type: "agent", conversation_id: conversationId };
    }
    case "notification":
      return { type: "notification" };
  }
}

function verificationInput(
  draft: AutomationEditorDraft,
): Automation["verification"] {
  if (draft.source === "schedule") return { mode: "schedule" };
  if (draft.verification !== "hmac")
    return { mode: "token", location: draft.verification };
  const header = draft.signatureHeader.trim();
  check(
    /^[!#$%&'*+.^_`|~0-9A-Za-z-]{1,128}$/.test(header),
    "signatureHeader",
    "Enter a valid HTTP header name",
  );
  return { mode: "hmac_sha256", header_name: header };
}

function labelInput(draft: AutomationEditorDraft): string {
  const label = draft.label.trim();
  check(
    !!label && utf8Length(label) <= 128,
    "label",
    "Enter a name of up to 128 bytes",
  );
  return label;
}

export function createAutomationFromDraft(
  draft: AutomationEditorDraft,
  watchId?: string,
): CreateAutomationInput {
  return {
    label: labelInput(draft),
    source: draft.source,
    ...(draft.source === "schedule"
      ? { schedule: automationEditorSchedule(draft) }
      : {}),
    verification: verificationInput(draft),
    delivery: deliveryInput(draft),
    overlap: draft.overlap,
    ...(watchId ? { watch_id: watchId } : {}),
  };
}

const scheduleFields = {
  cron: ["expression", "timezone"],
  every: ["amount", "unit", "anchor"],
  at: ["at"],
} as const;
const deliveryFields = {
  assistant: [
    "agentId",
    "instruction",
    "thread",
    "confirmation",
    "destination",
    "chat",
  ],
  webhook: ["webhookUrl"],
  notification: [],
  agent: ["conversation"],
} as const;

export function updateAutomationFromDraft(
  draft: AutomationEditorDraft,
  initial: AutomationEditorDraft,
): UpdateAutomationInput {
  const changed = (field: AutomationEditorField) =>
    draft[field] !== initial[field];
  const scheduleRelatedFields: readonly AutomationEditorField[] = [
    "kind",
    "start",
    "end",
    "maxRuns",
    "graceSeconds",
    ...scheduleFields[draft.kind],
  ];
  const scheduleChanged =
    draft.source === "schedule" && scheduleRelatedFields.some(changed);
  const deliveryChanged =
    changed("delivery") ||
    deliveryFields[draft.delivery].some((field) => changed(field));
  return {
    ...(changed("label") ? { label: labelInput(draft) } : {}),
    ...(changed("overlap") ? { overlap: draft.overlap } : {}),
    ...(scheduleChanged ? { schedule: automationEditorSchedule(draft) } : {}),
    ...(deliveryChanged ? { delivery: deliveryInput(draft) } : {}),
  };
}
