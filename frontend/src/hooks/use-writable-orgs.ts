import { useOrgs } from "@/hooks/use-orgs";
import type { OrgRole } from "@/schemas/orgs";

const WRITER_ROLES: readonly OrgRole[] = ["owner", "admin", "member"];

/** Organizations the person may create agents and crews for: every role but Viewer. */
export function useWritableOrgs() {
  const orgs = useOrgs();
  return (orgs.data ?? []).filter((org) => WRITER_ROLES.includes(org.your_role));
}
