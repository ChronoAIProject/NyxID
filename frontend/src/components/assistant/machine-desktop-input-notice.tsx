import { Button } from "@/components/ui/button";
import { translateUi } from "@/i18n/use-ui-translation";
import {
  DESKTOP_INPUT_MAX_BYTES, DESKTOP_OWNER_FIELD_MAX_BYTES, DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES,
  type DesktopInputErrorReason,
} from "@/lib/machine-desktop";
import { getFormattingLocale } from "@/lib/formatting-locale";

export type InputNotice =
  | {
      readonly kind: "paste_too_large";
      readonly bytes: number;
      readonly limitBytes: number;
    }
  | {
      readonly kind: "paste_field_remaining";
      readonly bytes: number;
      readonly remainingBytes: number;
      readonly limitBytes: number;
    }
  | { readonly kind: "socket_busy" }
  | {
      readonly kind: "node_refused";
      readonly inputTool: string;
      readonly reason: DesktopInputErrorReason;
      readonly limitBytes?: number;
    };

function formatInputNotice(notice: InputNotice): string {
  const locale = getFormattingLocale();
  const formatBytes = (value: number) => value.toLocaleString(locale);
  switch (notice.kind) {
    case "paste_too_large":
      return translateUi(
        "Paste is too large ({{bytes}} bytes; limit is {{limit}} bytes). Nothing was sent. Paste the text in smaller parts.",
        {
          bytes: formatBytes(notice.bytes),
          limit: formatBytes(notice.limitBytes),
        },
      );
    case "paste_field_remaining":
      return translateUi(
        "Paste is too large for the current field ({{bytes}} bytes; {{remaining}} of {{limit}} bytes left). Nothing was sent. Click the field or press a key, or paste in smaller parts.",
        {
          bytes: formatBytes(notice.bytes),
          remaining: formatBytes(notice.remainingBytes),
          limit: formatBytes(notice.limitBytes),
        },
      );
    case "socket_busy":
      return translateUi(
        "The desktop connection is busy. Nothing was sent. Wait a moment and paste again.",
      );
    case "node_refused": {
      if (notice.reason === "field_limit_exceeded") {
        return translateUi(
          "The machine refused text input because the current field reached its {{limit}}-byte limit. Check what was entered, then click the field or press a key before pasting the rest.",
          {
            limit: formatBytes(
              notice.limitBytes ?? DESKTOP_OWNER_FIELD_MAX_BYTES,
            ),
          },
        );
      }
      if (
        notice.reason === "text_limit_exceeded" ||
        notice.reason === "input_limit_exceeded"
      ) {
        const fallback =
          notice.reason === "text_limit_exceeded"
            ? DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES
            : DESKTOP_INPUT_MAX_BYTES;
        return translateUi(
          "The machine refused text input because it exceeded the {{limit}}-byte frame limit. Check what was entered and paste the rest in smaller parts.",
          {
            limit: formatBytes(notice.limitBytes ?? fallback),
          },
        );
      }
      if (notice.reason === "redactor_full") {
        return translateUi(
          "The machine refused input because its session privacy scrub buffer is full. Hand back or reopen the desktop session before continuing.",
        );
      }
      if (notice.reason === "input_queue_full") {
        return translateUi(
          "The machine's input queue is full and refused an input event. Wait a moment, check the remote field, and retry.",
        );
      }
      if (notice.reason === "paste_not_accepted") {
        return translateUi(
          "The focused remote window did not accept pasted text. Click into the text field, check for partial text, and try again.",
        );
      }
      if (notice.inputTool === "type_text") {
        return translateUi(
          "The machine refused text input. Check the remote field before submitting so partial text is not sent.",
        );
      }
      return translateUi(
        "The machine refused an input event. Check the remote screen before continuing.",
      );
    }
  }
}

export function MachineDesktopInputNotice({ notice, dismiss }: {
  readonly notice: InputNotice;
  readonly dismiss: () => void;
}) {
  return (
    <div
      role="alert"
      className="flex items-start justify-between gap-2 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-destructive"
    >
      <p className="min-w-0 flex-1">{formatInputNotice(notice)}</p>
      <Button
        type="button"
        size="sm"
        variant="ghost"
        className="h-6 shrink-0 px-2 text-destructive hover:bg-destructive/10 hover:text-destructive"
        onClick={dismiss}
      >
        {translateUi("Dismiss")}
      </Button>
    </div>
  );
}
