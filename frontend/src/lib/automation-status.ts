import { translateUi } from "@/i18n/use-ui-translation";
import type { TriggerRun } from "@/schemas/automations";

type Delivery = NonNullable<TriggerRun["notification_delivery"]>;

export function automationPushStatus(delivery: Delivery): string {
  if (delivery.state === "failed") {
    switch (delivery.reason) {
      case "push_disabled":
        return translateUi("Push disabled");
      case "push_not_set_up":
        return translateUi("Push not set up");
      case "push_no_devices":
        return translateUi("No registered device");
    }
  }
  switch (delivery.state) {
    case "accepted":
      return translateUi("Push accepted");
    case "pending":
      return translateUi("Push pending");
    case "sending":
      return translateUi("Push sending");
    case "retrying":
      return translateUi("Push retrying");
    case "failed":
      return translateUi("Push failed");
    case "unknown":
      return translateUi("Push status unknown");
    default:
      return translateUi("Mobile push: {{value1}}", { value1: delivery.state });
  }
}

export function automationExecutionStatus(
  outcome: NonNullable<TriggerRun["execution_outcome"]>,
): string {
  switch (outcome) {
    case "completed":
      return translateUi("Task completed");
    case "failed":
      return translateUi("Task failed");
    case "pending":
      return translateUi("Task pending");
    case "started":
      return translateUi("Task running");
    case "waiting":
      return translateUi("Task waiting");
    case "skipped":
      return translateUi("Task skipped");
  }
}

export function automationRunStatus(run: TriggerRun): string {
  // Legacy rows have only the overall outcome; do not infer successful work.
  const task = run.execution_outcome
    ? automationExecutionStatus(run.execution_outcome)
    : translateUi(run.outcome.replaceAll("_", " "));
  return run.notification_delivery
    ? `${task} · ${automationPushStatus(run.notification_delivery)}`
    : task;
}

// Fixed reason codes are the contract, independent of the server's English copy.
export function automationPushMessage(delivery: Delivery): string | undefined {
  switch (delivery.reason) {
    case "push_not_set_up":
      return translateUi(
        "Mobile push is not set up. Sign in to the NyxID mobile app and enable notifications.",
      );
    case "push_disabled":
      return translateUi(
        "Mobile push is disabled. Enable push notifications in notification settings and allow notifications in the NyxID mobile app.",
      );
    case "push_no_devices":
      return translateUi(
        "No mobile device is registered. Sign in to the NyxID mobile app and enable notifications.",
      );
    case "push_provider_unavailable":
      return translateUi(
        "Mobile push is unavailable on this server. Ask the administrator to configure the push provider, or choose a channel chat for this automation.",
      );
    case "push_devices_invalid":
      return translateUi(
        "The registered mobile devices are no longer reachable. Open the NyxID mobile app and enable notifications to register again.",
      );
    case "push_provider_rejected":
      return translateUi(
        "The push provider rejected the notification. Ask the administrator to check push credentials and app configuration, or choose a channel chat.",
      );
    case "push_temporarily_refused":
      return translateUi(
        "The push provider temporarily refused the notification. NyxID will retry the saved report without running the task again.",
      );
    case "push_retries_exhausted":
      return translateUi(
        "The push provider kept refusing the notification and automatic retries have ended. Read the saved report and ask the administrator to check the push provider, or choose a channel chat.",
      );
    case "push_delivery_unknown":
      return translateUi(
        "Push acceptance could not be confirmed. To avoid a duplicate notification, NyxID will not resend it automatically. Read the saved report in this thread.",
      );
    default:
      return delivery.message ? translateUi(delivery.message) : undefined;
  }
}
