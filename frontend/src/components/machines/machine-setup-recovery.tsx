import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import type { MachineSetup } from "@/schemas/machines";

type AvailableRecovery =
  | { kind: "issued-unavailable" }
  | { kind: "restart"; reason: "expired" | "failed" };

export function selectSetupRecovery({
  activeId, setup, hasCommand, issuing,
}: {
  readonly activeId: string | undefined;
  readonly setup: Pick<MachineSetup, "id" | "status" | "machine"> | undefined;
  readonly hasCommand: boolean;
  readonly issuing: boolean;
}): AvailableRecovery | { kind: "none" } {
  if (issuing || hasCommand || !setup || setup.id !== activeId || setup.machine) {
    return { kind: "none" };
  }
  switch (setup.status) {
    case "waiting":
      return { kind: "issued-unavailable" };
    case "expired":
    case "failed":
      return { kind: "restart", reason: setup.status };
    default:
      return { kind: "none" };
  }
}

export function MachineSetupRecovery({ recovery, onStartNew }: {
  readonly recovery: AvailableRecovery;
  readonly onStartNew: () => Promise<void>;
}) {
  useUiTranslation();
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const navigationInFlight = useRef(false);

  async function start() {
    if (navigationInFlight.current) return;
    navigationInFlight.current = true;
    setPending(true);
    setFailed(false);
    try {
      await onStartNew();
    } catch {
      setFailed(true);
    } finally {
      navigationInFlight.current = false;
      setPending(false);
    }
  }

  return (
    <GroupedList>
      {recovery.kind === "issued-unavailable" && (
        <GroupedRow>
          <div role="status" className="space-y-1">
            <p className="font-medium">{translateUi("Setup command unavailable")}</p>
            <p className="text-text-secondary">{translateUi("NyxID issued a setup command, but it is not available on this page. If you did not save or run it, start a new setup.")}</p>
            <p className="text-text-secondary">{translateUi("Unused setup commands expire automatically. Starting again does not cancel an earlier command.")}</p>
          </div>
        </GroupedRow>
      )}
      <GroupedRow
        description={translateUi("This starts a separate setup. Review the owner and tools again.")}
        accessory={
          <Button type="button" variant="primary" disabled={pending} onClick={() => void start()}>
            {translateUi("Start a new setup")}
          </Button>
        }
      />
      {failed && (
        <GroupedRow>
          <p role="alert" className="text-destructive">{translateUi("Could not open a new setup. Try again.")}</p>
        </GroupedRow>
      )}
    </GroupedList>
  );
}
