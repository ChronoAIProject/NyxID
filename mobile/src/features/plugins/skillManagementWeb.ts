/** Existing Web search contract for the selected agent and optional draft. */
export function skillManagementWeb(frontend: string, agentId: string, proposalId?: string) {
  const url = new URL("/assistant", frontend);
  url.searchParams.set("agent", agentId);
  url.searchParams.set("details", "skills");
  if (proposalId) url.searchParams.set("proposal", proposalId);
  return url.toString();
}
