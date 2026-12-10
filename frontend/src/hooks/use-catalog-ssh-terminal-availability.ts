import { useKey } from "@/hooks/use-keys";
import {
  getSshTerminalAvailability,
  type SshTerminalQuery,
} from "@/lib/ssh-terminal-availability";
import type { DownstreamService } from "@/types/api";

export function useCatalogSshTerminalAvailability(
  serviceQuery: SshTerminalQuery<DownstreamService>,
  returnKeyId?: string,
) {
  const service = serviceQuery.data;
  // The browser socket is catalog-addressed. The service response can identify
  // a single personal binding. It does not expose organization route selection.
  const connectionId = service?.service_type === "ssh" && service.is_active && service.ssh_config
    ? service.your_user_service_id ?? returnKeyId
    : undefined;
  const connectionQuery = useKey(connectionId ?? "");
  return getSshTerminalAvailability(serviceQuery, connectionId ? connectionQuery : undefined);
}
