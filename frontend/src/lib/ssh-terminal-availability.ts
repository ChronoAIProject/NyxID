import { translateUi } from "@/i18n/use-ui-translation";
import type { DownstreamService } from "@/types/api";

export type SshTerminalAvailability =
  | { readonly status: "available"; readonly service: DownstreamService }
  | { readonly status: "loading" | "unavailable"; readonly reason: string };

export function getSshTerminalAvailability({
  data: service,
  isPending,
  error,
}: {
  readonly data: DownstreamService | undefined;
  readonly isPending: boolean;
  readonly error: Error | null;
}): SshTerminalAvailability {
  if (isPending) {
    return { status: "loading", reason: translateUi("Checking SSH service configuration…") };
  }
  if (error || !service) {
    return { status: "unavailable", reason: translateUi("Could not load SSH service configuration. Try again.") };
  }
  if (service.service_type !== "ssh") {
    return { status: "unavailable", reason: translateUi("This service is not an SSH service. The web terminal is only available for SSH services.") };
  }
  if (service.ssh_config?.certificate_auth_enabled !== true) {
    return { status: "unavailable", reason: translateUi("Certificate authentication is not enabled for this SSH service. Enable it to use the web terminal.") };
  }
  return { status: "available", service };
}
