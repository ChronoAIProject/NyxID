import { Button } from "@/components/ui/button";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import type { ControlWait, DeliveryHold } from "./machine-desktop-recovery-state";

export function MachineDesktopRecoveryNotice({
  delivery,
  wait,
  seconds,
  legacyGuidance,
  transportStatus,
  recoverTransport,
}: {
  readonly delivery: DeliveryHold | undefined;
  readonly wait: ControlWait | undefined;
  readonly seconds: number;
  readonly legacyGuidance: boolean;
  readonly transportStatus?: string;
  readonly recoverTransport?: () => void;
}) {
  const { t } = useUiTranslation();
  if (delivery) {
    return (
      <div role="alert" className="space-y-2 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-destructive">
        <p>{delivery.kind === "restart"
          ? t("Text may already have arrived. Desktop input, Take control and Hand back are blocked. Restart the NyxID node on this machine, then reload this page. Reloading alone will not recover control. The agent may then see text typed before the restart.")
          : t("The control change is paused while the node checks text delivery. Do not resend the text.")}</p>
        {transportStatus && <p>{transportStatus}</p>}
        {recoverTransport && <Button type="button" variant="outline" size="sm" className="h-auto max-w-full whitespace-normal py-1" onClick={recoverTransport}>
          {delivery.kind === "restart" ? t("Reload page after restarting the node") : t("Reconnect")}
        </Button>}
      </div>
    );
  }
  if ((!wait || wait.kind === "none") && !legacyGuidance) return null;
  const counting = wait?.kind === "lease_active" && seconds > 0;
  return (
    <div className="space-y-2 rounded-lg border border-warning/30 bg-warning/10 p-3 text-warning">
      <p role="status" className={counting ? "sr-only" : undefined}>
        {counting || wait?.kind === "unavailable"
          ? t("A previous desktop control session is still active.")
          : wait?.kind === "lease_active"
            ? t("You can try Take control again. Control has not changed automatically.")
            : null}
        {wait?.kind === "unavailable" && <> {t("The remaining wait is unavailable.")}</>}
      </p>
      {counting && <p aria-hidden="true">
        {t("A previous desktop control session is still active. Try Take control again in {{count}} seconds. If its viewer is still open, hand back there first; otherwise the wait may be extended.", { count: seconds })}
      </p>}
      {legacyGuidance && <p>{t("This node cannot report recovery status after a reload. If control stopped during a paste, restart the NyxID node, then reload. The agent may then see text typed before the restart. Updating the node enables recovery status after reload.")}</p>}
    </div>
  );
}
