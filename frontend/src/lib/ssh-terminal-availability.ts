import { translateUi } from "@/i18n/use-ui-translation";
import { inferSshAuthMode } from "@/lib/ssh-auth-mode";
import type { DownstreamService, SshServiceConfig } from "@/types/api";
import type { KeyInfo } from "@/types/keys";

export type SshTerminalAvailability =
  | {
      readonly status: "available";
      readonly config: SshServiceConfig;
      readonly principal: string;
    }
  | { readonly status: "loading" | "unavailable"; readonly reason: string };

export type SshTerminalService = Pick<DownstreamService, "id" | "is_active" | "service_type" | "ssh_config">;
export type SshTerminalConnection = Pick<KeyInfo, "catalog_service_id" | "is_active" | "ssh_auth_mode">;
export interface SshTerminalQuery<T> {
  readonly data: T | undefined;
  readonly isPending: boolean;
  readonly error: Error | null;
}

export function getSshTerminalAvailability(
  { data: service, isPending, error }: SshTerminalQuery<SshTerminalService>,
  connectionQuery?: SshTerminalQuery<SshTerminalConnection>,
): SshTerminalAvailability {
  if (isPending || connectionQuery?.isPending) {
    return { status: "loading", reason: translateUi("Checking SSH service configuration…") };
  }
  if (error || !service || (connectionQuery && (connectionQuery.error || !connectionQuery.data))) {
    return { status: "unavailable", reason: translateUi("Could not load SSH service configuration. Try again.") };
  }
  if (service.service_type !== "ssh") {
    return { status: "unavailable", reason: translateUi("This service is not an SSH service. The web terminal is only available for SSH services.") };
  }
  if (!service.is_active) {
    return { status: "unavailable", reason: translateUi("This SSH service is inactive.") };
  }
  const config = service.ssh_config;
  if (!config) {
    return { status: "unavailable", reason: translateUi("This service has no SSH configuration.") };
  }
  const connection = connectionQuery?.data;
  const connectionMode = connection?.is_active && connection.catalog_service_id === service.id
    ? connection.ssh_auth_mode
    : undefined;
  const mode = inferSshAuthMode(connectionMode ?? config.ssh_auth_mode, config.certificate_auth_enabled);
  if (mode === "proxy_only") {
    return { status: "unavailable", reason: translateUi("The web terminal is unavailable in proxy-only SSH mode.") };
  }
  if (mode === "cert" && config.certificate_auth_enabled !== true) {
    return { status: "unavailable", reason: translateUi("Certificate authentication is not enabled for this SSH service. Enable it to use the web terminal.") };
  }
  const [principal] = config.allowed_principals;
  if (principal === undefined) {
    return { status: "unavailable", reason: translateUi("No SSH principal is configured for this service") };
  }
  return { status: "available", config, principal };
}
