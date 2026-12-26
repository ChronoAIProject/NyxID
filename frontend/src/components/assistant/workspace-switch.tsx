import { Button } from "@/components/ui/button";
import { useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { offMessage } from "@/lib/assistant/workspace-labels";
import type { Agent } from "@/schemas/assistant_workspaces";

export function AgentSwitch({ board, agent, member, writable, admin, payingOwner, problem }: {
  problem: (error: unknown) => string; board: Board; agent: Agent; member?: string | null; writable: boolean; admin: boolean; payingOwner: boolean;
}) {
  const submit = useWorkspaceChange(board);
  const own = !!member && agent.owner.type === "member" && member === agent.owner.id;
  const shared = agent.owner.type === "workspace";
  const { enabled, revision } = agent;
  const reason = agent.switched_off?.reason;
  const canSwitch = () => {
    if (!writable || !member || !revision || !["active", "paused", "archived"].includes(agent.state)) return false;
    if (!(shared || (agent.owner.type === "member" && agent.owner.id))) return false;
    if (enabled) return agent.state !== "archived" && reason === undefined && (own || admin);
    switch (reason) {
      case "owner": return shared ? admin : own;
      case "admin": return admin;
      case "new_owner": return shared && admin && payingOwner;
      case undefined: return own || admin;
      default: return false;
    }
  };
  return <>
    {!enabled && <p className="type-secondary text-text-secondary">{offMessage(agent)}</p>}
    {canSwitch() && revision && <Button variant="secondary" size="sm" disabled={submit.isPending}
      aria-label={enabled ? t("Stop new work for {{agent}}", { agent: agent.name }) : t("Turn on {{agent}}", { agent: agent.name })}
      onClick={() => submit.mutate({ kind: "switch_agent", agent: agent.id, revision, enabled: !enabled })}>
      {enabled ? t("Stop new work") : t("Turn on")}
    </Button>}
    {submit.isError && <p role="alert" className="type-secondary text-text-secondary">{problem(submit.error)}</p>}
  </>;
}
