import { useKey } from "@/hooks/use-keys";
import { ApiError } from "@/lib/api-error";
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
  const catalogConnectionId = service?.your_user_service_id;
  const connectionId = service?.service_type === "ssh" && service.is_active && service.ssh_config
    ? catalogConnectionId ?? returnKeyId
    : undefined;
  const connectionQuery = useKey(connectionId ?? "");
  const { error } = connectionQuery;
  // A deleted or inaccessible return target only affects navigation.
  const staleReturnTarget = Boolean(connectionId) && !catalogConnectionId &&
    error instanceof ApiError && (error.status === 404 || error.status === 403);

  return {
    availability: getSshTerminalAvailability(
      serviceQuery,
      connectionId && !staleReturnTarget ? connectionQuery : undefined,
    ),
    returnKeyId: staleReturnTarget ? undefined : returnKeyId,
  };
}
