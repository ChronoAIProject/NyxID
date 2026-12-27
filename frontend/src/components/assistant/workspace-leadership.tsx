import { Button } from "@/components/ui/button";
import { useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { appointment } from "@/lib/assistant/workspace-labels";
import type { Agent } from "@/schemas/assistant_workspaces";

export function CreationNotice({ choice }: { choice?: ReturnType<typeof appointment> }) {
  if (!choice?.text) return null;
  return <div className="space-y-1 type-secondary text-text-secondary" role={choice.blocked && !choice.saving ? "alert" : "status"}>
    <p>{choice.text}</p>
    {choice.restricted && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
    {choice.grant && <p>{t("This permission stays until you change it, even if the role changes or can’t be saved.")}</p>}
  </div>;
}

export function CreationRepair({ board, agent, department, writable, problem }: {
  board: Board; agent: Agent; department?: string; writable: boolean; problem: (error: unknown) => string;
}) {
  const submit = useWorkspaceChange(board);
  const choice = appointment(agent);
  const grant = choice.grant;
  if (!agent.leadership || !choice.text || !agent.enabled || agent.state !== "active") return null;
  return <div className="space-y-1 type-secondary text-text-secondary">
    {grant && <p>{t("This agent can’t create work for others yet.")}</p>}
    {grant && writable ? <>
      <CreationNotice choice={choice} />
      <Button variant="secondary" size="sm" disabled={submit.isPending}
        onClick={() => submit.mutate({ kind: "grant_creation", agent: agent.id, department, grant })}>
        {t("Allow creation of work")}
      </Button>
    </> : !grant && <p>{choice.text}</p>}
    {submit.isError && <p role="alert">{problem(submit.error)}</p>}
  </div>;
}
