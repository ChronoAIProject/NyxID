import { canEditConnection, type ServiceConnection } from "../serviceContracts";

/** Web only exposes the ordinary Advanced tab for user-managed connections. */
export function advancedConnectionDestination(connection: ServiceConnection) {
  if (connection.auto_connected || connection.credential_binding === "platform")
    return "details";
  return canEditConnection(connection) ? "edit" : "view";
}
