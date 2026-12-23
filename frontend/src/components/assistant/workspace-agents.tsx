import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { GuildAgentDialog } from "./guild-agent-dialog";
import { useFeature } from "@/hooks/use-feature-flag";
import { accountKey, guard, useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type * as schema from "@/schemas/assistant_workspaces";

type Props = {
  board: Board;
  workspace: ReturnType<typeof schema.workspace.parse>;
  manage: boolean;
  connections: ReturnType<typeof schema.connection.parse>[];
  complete: boolean;
};

export function PersonalWorkspaceAgents({ board, workspace, manage, connections, complete }: Props) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<AssistantAgent>();
  const own = useQuery({
    queryKey: [...accountKey(board), "personal-agents"],
    queryFn: () => nyxBotApi.agents(false, guard(board)),
    enabled: enabled && engine && open, retry: false, gcTime: 0,
    refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  if (!enabled || !engine) return null;
  const candidates = own.data?.agents.filter((agent) =>
    agent.status !== "destroyed" && !agent.share_role && agent.owner_kind !== "org" &&
    (!agent.owner_id || agent.owner_id === board.user));
  const connection = connections.find((c) => c.runtime_id === workspace.nyxid_runtime);
  const ready = connection && ["healthy","retrying"].includes(connection.delivery_state) &&
    ["agents_manage","work_perform","work_create"].every((scope) => connection.scopes.includes(scope));
  const reason = workspace.spend_unit !== "credit" ? t("This workspace does not use credits.")
    : !connection && !complete ? t("Load the remaining connections to check sharing.")
    : manage ? t("Check the NyxID connection and its permissions before sharing.")
    : t("Ask a workspace administrator to connect NyxID before sharing.");
  if (workspace.spend_unit === "credit" && workspace.nyxid_runtime && manage && complete && !connection) {
    return <ConnectNyxid board={board} name={workspace.name} />;
  }
  return <div className="mb-3 space-y-2">
    {ready && workspace.spend_unit === "credit"
      ? <Button size="sm" onClick={() => setOpen(true)}>{t("Share my agent")}</Button>
      : <p className="type-secondary text-text-secondary">{reason}</p>}
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("Share my agent")}</DialogTitle>
          <DialogDescription>{t("Choose your NyxBot or a personal specialist for {{workspace}}. You pay for its runs.", { workspace: workspace.name })}</DialogDescription>
        </DialogHeader>
        {own.isPending && <p role="status">{t("Loading…")}</p>}
        {own.isError && <Button onClick={() => void own.refetch()}>{t("Retry")}</Button>}
        {own.isSuccess && !candidates?.length && <p>{t("No personal agents available.")}</p>}
        <div className="max-h-[55dvh] overflow-y-auto">
          {candidates?.map((agent) => <button key={agent.id} type="button"
            className="flex w-full items-center justify-between gap-3 border-b border-hairline px-2 py-3 text-left hover:bg-overlay"
            onClick={() => { setSelected(agent); setOpen(false); }}>
            <span className="min-w-0 break-words type-secondary-emphasis">{agent.display_name || agent.name}</span>
            <span className="type-secondary text-text-secondary">{agent.kind === "nyxbot" ? t("NyxBot") : t("Specialist")}</span>
          </button>)}
        </div>
      </DialogContent>
    </Dialog>
    {selected && <GuildAgentDialog key={selected.id} agent={selected}
      target={{ id: workspace.id, name: workspace.name, close: () => setSelected(undefined) }} />}
  </div>;
}

function ConnectNyxid({ board, name }: { board: Board; name: string }) {
  const [open, setOpen] = useState(false);
  const connect = useWorkspaceChange(board);
  const status = connect.error instanceof ApiError ? connect.error.status : undefined;
  const error = status === 403 ? t("You don’t have access to this workspace or action.")
    : status === 409 ? t("Check the NyxID connection and its permissions before sharing.")
    : t("Workspaces cannot be reached right now");
  return <div className="mb-3 space-y-2">
    <p className="type-secondary text-text-secondary">{t("Connect NyxID to let members share their agents.")}</p>
    <Button size="sm" onClick={() => { connect.reset(); setOpen(true); }}>{t("Connect NyxID")}</Button>
    <Dialog open={open} onOpenChange={(next) => { if (!connect.isPending) setOpen(next); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("Connect NyxID")}</DialogTitle>
          <DialogDescription>{t("Allow NyxID to see the directory for {{workspace}}, manage its own agents, create work and act on their assignments. Each person still chooses which agents to share.", { workspace: name })}</DialogDescription>
        </DialogHeader>
        {connect.isError && <p role="alert" className="type-secondary text-destructive">{error}</p>}
        <div className="flex justify-end gap-2">
          <Button disabled={connect.isPending} variant="ghost" onClick={() => setOpen(false)}>{t("Back")}</Button>
          <Button disabled={connect.isPending} variant="primary"
            onClick={() => connect.mutate({ kind: "connect_nyxid" }, { onSuccess: () => setOpen(false) })}>
            {t("Connect NyxID")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  </div>;
}
