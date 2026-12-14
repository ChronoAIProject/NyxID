export type DesktopInputErrorReason =
  | "field_limit_exceeded"
  | "input_limit_exceeded"
  | "text_limit_exceeded"
  | "redactor_full"
  | "input_delivery_uncertain"
  | "input_queue_full"
  | "paste_not_accepted"
  | "input_refused";

const INPUT_ERROR_REASONS = new Set<DesktopInputErrorReason>([
  "field_limit_exceeded",
  "input_limit_exceeded",
  "text_limit_exceeded",
  "redactor_full",
  "input_delivery_uncertain",
  "input_queue_full",
  "paste_not_accepted",
  "input_refused",
]);

export interface DesktopInputError {
  readonly inputTool: string;
  readonly reason: DesktopInputErrorReason;
  readonly limitBytes?: number;
  readonly code?: number;
  readonly inputPaused?: true;
  readonly textNotInserted?: true;
}

export function parseDesktopInputError(
  value: Record<string, unknown> | undefined,
): DesktopInputError | undefined {
  if (!value || value.event !== "input_error") return;
  if (
    typeof value.input_tool !== "string" ||
    !/^[a-z_]{1,40}$/.test(value.input_tool)
  )
    return;
  const rawReason = value.reason;
  const reason: DesktopInputErrorReason =
    typeof rawReason === "string" &&
    INPUT_ERROR_REASONS.has(rawReason as DesktopInputErrorReason)
      ? (rawReason as DesktopInputErrorReason)
      : "input_refused";
  const limitBytes =
    typeof value.limit_bytes === "number" &&
    Number.isInteger(value.limit_bytes) &&
    value.limit_bytes > 0
      ? value.limit_bytes
      : undefined;
  const code =
    typeof value.code === "number" &&
    Number.isInteger(value.code) &&
    value.code > 0
      ? value.code
      : undefined;
  return {
    inputTool: value.input_tool,
    reason,
    limitBytes,
    code,
    ...((reason === "redactor_full" || reason === "input_delivery_uncertain") &&
      value.input_paused === true ? { inputPaused: true } : {}),
    ...(reason === "redactor_full" && value.input_paused === true &&
      value.input_tool === "type_text" && value.text_not_inserted === true
      ? { textNotInserted: true } : {}),
  };
}
