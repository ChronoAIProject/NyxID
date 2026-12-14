import { Button } from "@/components/ui/button";
import { translateUi } from "@/i18n/use-ui-translation";
import {
  DESKTOP_INPUT_MAX_BYTES, DESKTOP_OWNER_FIELD_MAX_BYTES, DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES,
  LEGACY_PASTE_MAX_SLOW_CHARS,
  type DesktopInputErrorReason,
} from "@/lib/machine-desktop";
import type { DesktopPrivacyPause } from "./use-machine-desktop-privacy-pause";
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
  | { readonly kind: "legacy_limit" }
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
    case "legacy_limit":
      return translateUi(
        "This machine runs an older NyxID version. Each paste must fit in one input frame (up to {{limit}} UTF-8 bytes and {{count}} characters above U+00FF, such as Chinese characters or emoji). Try a smaller paste or update the machine to allow long pastes.",
        {
          limit: formatBytes(DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES),
          count: LEGACY_PASTE_MAX_SLOW_CHARS,
        },
      );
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

export function MachineDesktopPrivacyNotice({
  pause, collapsed, connected, drawn, holdsControl, controller, handBackPending,
  controlRequested, handBack, takeControl,
}: {
  readonly pause: DesktopPrivacyPause;
  readonly collapsed: boolean;
  readonly connected: boolean;
  readonly drawn: boolean;
  readonly holdsControl: boolean;
  readonly controller: string;
  readonly handBackPending: boolean;
  readonly controlRequested: boolean;
  readonly handBack: () => void;
  readonly takeControl: () => void;
}) {
  const canResume = connected && drawn && !handBackPending && !controlRequested
    && (holdsControl || controller === "agent" || controller === "requested");

  return (
    <div role="alert" className="space-y-2 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-destructive">
      {pause.kind === "uncertain" ? (
        <p>{translateUi("Text may already have arrived. Desktop input and hand-back are blocked. Reopening or retrying leaves this protection active. Restart the NyxID node on this machine and reload this page to recover. The agent may then see text typed before the restart.")}</p>
      ) : collapsed ? (
        <p>{translateUi("Desktop input paused. Open the panel to review.")}</p>
      ) : (
        <>
          <p>{pause.textNotInserted
            ? translateUi("The machine could not protect more typed text, so this text was not entered. Further input is paused. Check the remote form before resuming navigation. Reopening this panel does not free the privacy limit.")
            : translateUi("The machine refused an input action because its privacy limit was reached. Check the remote form: some text or earlier actions may already have arrived. Reopening this panel does not free that limit.")}</p>
          {pause.nodePaused ? (
            <>
              <p>{translateUi("Hand back and take control again to resume navigation. The privacy limit still applies to typing.")}</p>
              <Button type="button" variant="outline" size="sm" onClick={holdsControl ? handBack : takeControl} disabled={!canResume}>
                {holdsControl ? translateUi("Hand back to resume navigation") : translateUi("Resume navigation")}
              </Button>
            </>
          ) : <p>{translateUi("The machine has reached its limit for hiding typed text from the agent. Restart the NyxID node on this machine to clear the limit. The agent may then see text typed before the restart.")}</p>}
        </>
      )}
    </div>
  );
}
