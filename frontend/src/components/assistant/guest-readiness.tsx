import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { isGuestSetupPending, type GuestReadiness as Readiness } from "@/schemas/assistant-nyxagent";

/** Settings-only: the model check does not grant visitor access to services. */
export function GuestReadiness({ readiness, billingOwner = "person" }: {
  readiness?: Readiness | null;
  billingOwner?: "person" | "organization";
}) {
  useUiTranslation();
  if (!readiness) return null;
  const ready = readiness.status === "ready";
  const settingUp = readiness.status === "setting_up";
  const pending = isGuestSetupPending(readiness);
  const needsAttention = readiness.status === "not_ready" && !pending;
  const label = pending
    ? translateUi("Setup starts automatically when the first visitor sends a message.")
    : settingUp
      ? translateUi("Setting up for visitors…")
      : ready ? translateUi("Model ready for visitors") : translateUi("Visitor setup needs attention");
  return (
    <div role="status" className="space-y-1 text-13">
      <p className={needsAttention ? "text-warning" : "text-muted-foreground"}>
        {label}
      </p>
      {needsAttention && readiness.fix ? <p className="text-muted-foreground">{readiness.fix}</p> : null}
      {ready && <p className="text-text-tertiary">{billingOwner === "organization"
        ? translateUi("Service permissions still apply. The organization pays for guest usage when guest access is enabled.")
        : translateUi("Service permissions still apply. Visitor usage is billed to you.")}</p>}
    </div>
  );
}
