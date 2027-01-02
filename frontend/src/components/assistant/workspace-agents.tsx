import { workspaceRead } from "@/hooks/workspace-read";
import { organizationAgentLabel } from "@/lib/assistant/workspace-labels";
import { useRef, useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { restorePanelFocus } from "@/lib/assistant/panel-focus";
import type { Sharing } from "@/schemas/workspace-setup";
import { GuildAgentDialog } from "./guild-agent-dialog";
import { CmaAgentsButton, WorkspaceCmaAgents } from "./workspace-cma-agents";
import { useFeature } from "@/hooks/use-feature-flag";
import { accountKey, guard, type useWorkspaceChange, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { nyxBotApi } from "@/lib/assistant/nyxbot-api";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type * as schema from "@/schemas/assistant_workspaces";

type Props = {
  board: Board;
  onShare: (opener: HTMLButtonElement) => void;
  // Set when the page itself holds the CMA dialog.
  onCma?: () => void;
  workspace: ReturnType<typeof schema.workspace.parse>;
  manage: boolean;
  connections: ReturnType<typeof schema.connection.parse>[];
  complete: boolean;
  connect: ReturnType<typeof useWorkspaceChange>;
  empty: boolean;
};

function sharingStatus(workspace: Props["workspace"], connections: Props["connections"]) {
  const connection = connections.find((c) => c.runtime_id === workspace.nyxid_runtime);
  const ready = workspace.spend_unit === "credit" && connection && ["healthy","retrying"].includes(connection.delivery_state) &&
    ["agents_manage","work_perform","work_create"].every((scope) => connection.scopes.includes(scope));
  return { connection, ready };
}

export function PersonalWorkspaceAgents({ board, onShare, onCma, workspace, manage, connections, complete, connect, empty }: Props) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const team = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_ORG_AGENTS) && workspace.owner?.type === "organization";
  const disabled = !enabled || !engine ||
    (connect.error instanceof ApiError && connect.error.errorResponse.error === "agents_disabled");
  const cma = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CMA_AGENTS);
  const { connection, ready } = sharingStatus(workspace, connections);
  // Keep the same dialog mounted when the picker takes over its trigger.
  const hideTrigger = !disabled && (!!workspace.stopped || !!ready);
  const withCma = (controls: ReactNode) => <>
    {!onCma ? <WorkspaceCmaAgents board={board} name={workspace.name} stopped={!!workspace.stopped} hideTrigger={hideTrigger} />
      : cma && !hideTrigger && <CmaAgentsButton data-workspace-cma="" aria-haspopup="dialog" onClick={onCma} />}
    {controls}
  </>;
  if (workspace.stopped) return withCma(!disabled && <Button className="mb-3" size="sm" data-workspace-share=""
    aria-haspopup="dialog" onClick={event => onShare(event.currentTarget)}>{t("Manage sharing")}</Button>);
  if (disabled) return withCma(!cma && (empty || connect.isError) && <p className="type-secondary text-text-secondary">
    {t("Agent sharing isn’t enabled for your account. Ask a NyxID administrator to enable it.")}
  </p>);
  const reason = !workspace.nyxid_runtime ? t("Agent sharing is unavailable in this workspace.")
    : workspace.spend_unit !== "credit" ? t("This workspace does not use credits.")
    : !connection && !complete ? t("Load the remaining connections to check sharing.")
    : manage ? t("Check the workspace’s agent permissions before sharing.")
    : t("Ask a workspace administrator to turn on agents.");
  if (workspace.spend_unit === "credit" && workspace.nyxid_runtime && manage && complete && !connection) {
    return withCma(<TurnOnAgents connect={connect} name={workspace.name} />);
  }
  return withCma(<div className="mb-3 space-y-2">
    {ready
      ? <>
        {empty && <p className="type-secondary text-text-secondary">{team || cma ? t("Share an agent to give it work here.") : t("Share your NyxBot or a personal specialist to give it work here.")}</p>}
        <Button data-workspace-share="" aria-haspopup="dialog" size="sm" onClick={(event) => onShare(event.currentTarget)}>{cma ? t("Add an agent") : team ? t("Share an agent") : t("Share my agent")}</Button>
      </>
      : <p className="type-secondary text-text-secondary">{reason}</p>}
  </div>);
}

// The sharing address opens the same picker without a button press. Keep the
// return link in the active surface, including the full-screen phone dialog.
export function WorkspaceShareActions({ board, places, returnLink, more, ...props }: Omit<Props, "empty" | "onShare" | "onCma"> & {
  places: schema.Membership[];
  returnLink: ReactNode;
  more: ReactNode;
}) {
  const [dialog, setDialog] = useState<"open" | "closed" | "saved">(props.workspace.stopped ? "closed" : "open");
  const { connection, ready } = sharingStatus(props.workspace, props.connections);
  return <>
    {dialog === "saved" && <p role="status">{t("Sharing settings saved.")}</p>}
    <PersonalWorkspaceAgents board={board} {...props} empty={dialog !== "saved"} onShare={() => setDialog("open")} />
    {!connection && more}
    {dialog === "open" && (ready || props.workspace.stopped)
      ? <WorkspaceAgentPicker board={board} workspace={props.workspace} places={places}
          close={(saved) => setDialog(saved ? "saved" : "closed")} returnLink={returnLink} />
      : returnLink}
  </>;
}

function sharingReason(reason: string) {
  switch (reason) {
    case "administrator": return t("An organization administrator must approve this change.");
    case "confirmation": return t("An organization administrator needs to confirm this agent’s settings.");
    case "reconnect": return t("This agent is no longer connected to this workspace.");
    case "membership": return t("You don’t have an active membership here. Ask a workspace administrator to restore access.");
    case "viewer": return t("Your agents can’t work while you’re a viewer. Sharing resumes when you become a member again.");
    case "permission": return t("You can’t share agents here. Ask a workspace administrator to allow it.");
    case "disabled": return t("This agent is disabled here. Ask a workspace administrator to enable it.");
    case "pending": return t("The workspace hasn’t confirmed the change. NyxID will retry.");
    default: return t("Could not load workspace sharing settings. Try again.");
  }
}

export function WorkspaceSharingIssues({ board, workspace, role, places }: {
  board: Board; workspace: Props["workspace"]; role?: string; places: schema.Membership[];
}) {
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const client = useQueryClient();
  const [review, setReview] = useState<{ issue: schema.SharingIssue; opener: HTMLButtonElement }>();
  if (!enabled || !engine || workspace.stopped || !role) return null;
  if (workspace.state === "archived") return <p className="type-secondary text-text-secondary">
    {t("This workspace is archived. No changes are possible.")}
  </p>;
  if (workspace.state !== "active") return null;
  return <>
    {workspace.sharing_issues?.map(issue => {
      const name = issue.organization_id ? organizationAgentLabel(issue.name, issue.belongs_to ?? undefined) : issue.name;
      const reason = role === "viewer" ? "viewer" : issue.reason;
      return <div key={issue.agent_id} className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line p-3">
        <p className="type-body"><bdi className="type-secondary-emphasis">{name}</bdi> · {sharingReason(reason)}</p>
        {(reason === "reconnect" || reason === "confirmation") && <Button size="sm" aria-haspopup="dialog" onClick={e => setReview({ issue, opener: e.currentTarget })}>
          {reason === "confirmation" ? t("Review {{agent}}", { agent: name }) : t("Reconnect {{agent}}", { agent: name })}
        </Button>}
      </div>;
    })}
    {review && role !== "viewer" && <WorkspaceAgentPicker board={board} workspace={workspace} places={places}
      reconnect={review.issue} opener={review.opener} close={saved => {
        setReview(undefined);
        if (saved) void client.invalidateQueries({ queryKey: [...accountKey(board), board.workspace] });
      }} />}
  </>;
}

// A live update can replace the empty board or the assignment picker while
// registration is pending. Keep the dialog mounted independently of either trigger.
export function WorkspaceAgentPicker({ board, workspace, places, refresh, opener, close, returnLink, suggestion, reconnect }: {
  board: Board;
  workspace: Pick<Props["workspace"], "id" | "name" | "stopped">;
  suggestion?: Sharing;
  reconnect?: schema.SharingIssue;
  places: schema.Membership[];
  refresh?: () => Promise<{ isError: boolean }>;
  opener?: HTMLButtonElement;
  close: (saved?: boolean) => void;
  returnLink?: ReactNode;
}) {
  const layer = useOverlayLayer();
  const title = useRef<HTMLHeadingElement>(null);
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const organizations = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_ORG_AGENTS);
  const owner = places.find(place => place.id === workspace.id)?.owner;
  const [selected, setSelected] = useState<AssistantAgent>();
  const own = useQuery({
    queryKey: [...accountKey(board), "personal-agents"],
    queryFn: ({ signal }) => workspaceRead(() => nyxBotApi.agents(false, guard(board), signal), signal),
    enabled: enabled && engine, retry: false, gcTime: 0, refetchOnMount: "always",
    refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const candidates = own.data?.agents.filter((agent) =>
    agent.status !== "destroyed" && !agent.share_role && (agent.owner_kind === "org"
      ? organizations && owner?.type === "organization" && !!owner.id && agent.owner_id === owner.id &&
        agent.kind === "specialist" && (agent.can_govern || agent.can_maintain)
      : !agent.owner_id || agent.owner_id === board.user));
  const cma = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_CMA_AGENTS);
  const withTeam = candidates?.some(a => a.owner_kind === "org");
  const fixed = suggestion ?? reconnect;
  const chosen = fixed ? own.isFetchedAfterMount && own.isSuccess &&
    candidates?.find(a => a.id === fixed.agent_id && (a.owner_kind === "org"
      ? fixed.organization_id === a.owner_id && (!(reconnect || suggestion?.reconnect) || a.can_govern)
      : !fixed.organization_id && a.owner_id === board.user)) : selected;
  return <OverlayLayer layer={layer}>
    <Dialog open={enabled && engine} onOpenChange={(next) => { if (!next) close(); }}>
      <DialogContent className="bg-popover [overflow-wrap:anywhere]" onOpenAutoFocus={(event) => {
        // Never give the outbound link initial focus while agents are loading.
        if (!opener) {
          event.preventDefault();
          title.current?.focus();
        }
      }} onCloseAutoFocus={(event) => {
        event.preventDefault();
        const fallback = document.querySelector<HTMLElement>('[role="dialog"] select[name="assignee"]')
          ?? document.querySelector<HTMLElement>("[data-workspace-share]");
        restorePanelFocus(opener?.isConnected ? opener : fallback);
      }}>
        {chosen ? <GuildAgentDialog agent={chosen}
          target={{ id: workspace.id, name: workspace.name, stopped: workspace.stopped, places, refresh, close, suggestion,
            reviewSettings: reconnect?.reason === "confirmation",
            reconnectGeneration: suggestion?.reconnect ? suggestion.generation : reconnect?.generation }} /> : fixed ? <DialogHeader>
            <DialogTitle ref={title} tabIndex={-1}>{t("Workspace sharing")}</DialogTitle>
            <DialogDescription>{own.isPending ? t("Loading…") : t("This agent is not available to you.")}</DialogDescription>
          </DialogHeader> : <>
          <DialogHeader>
            <DialogTitle ref={title} tabIndex={-1} className="pr-8 outline-none">{workspace.stopped ? t("Manage sharing") : cma ? t("Add an agent") : withTeam ? t("Share an agent") : t("Share my agent")}</DialogTitle>
            <DialogDescription>{workspace.stopped ? t("You can still stop sharing an agent.") : withTeam || cma
              ? t("Choose an agent for {{workspace}}. Its owner pays for its work.", { workspace: workspace.name })
              : t("Choose your NyxBot or a personal specialist for {{workspace}}. You pay for its runs.", { workspace: workspace.name })}</DialogDescription>
          </DialogHeader>
          <WorkspaceCmaAgents board={board} name={workspace.name} stopped={!!workspace.stopped} />
          {own.isPending && <p role="status">{t("Loading…")}</p>}
          {own.isError && <Button onClick={() => void own.refetch()}>{t("Retry")}</Button>}
          {own.isSuccess && !candidates?.length && <p>{t("No personal agents available.")}</p>}
          <div className="max-h-[55dvh] overflow-y-auto [&>button:last-child]:border-b-0">
            {candidates?.map((agent) => <button key={agent.id} type="button"
              className="flex w-full items-center justify-between gap-3 border-b border-hairline px-2 py-3 text-left hover:bg-overlay"
              onClick={() => setSelected(agent)}>
              <span className="min-w-0 break-words type-secondary-emphasis">{agent.display_name || agent.name}</span>
              <span className="type-secondary text-text-secondary">{agent.owner_kind === "org" ? agent.owner_name || t("Organization") : agent.kind === "nyxbot" ? t("NyxBot") : t("Specialist")}</span>
            </button>)}
          </div>
        </>}
        {returnLink}
      </DialogContent>
    </Dialog>
  </OverlayLayer>;
}

function TurnOnAgents({ connect, name }: { connect: Props["connect"]; name: string }) {
  const [open, setOpen] = useState(false);
  const status = connect.error instanceof ApiError ? connect.error.status : undefined;
  const error = status === 403 ? t("You don’t have access to this workspace or action.")
    : status === 409 ? t("Check the workspace’s agent permissions before sharing.")
    : t("Workspaces cannot be reached right now");
  return <div className="mb-3 space-y-2">
    <p className="type-secondary text-text-secondary">{t("Turn on agents so people can share their NyxBot or specialists and give them work here.")}</p>
    <Button size="sm" onClick={() => { connect.reset(); setOpen(true); }}>{t("Turn on agents")}</Button>
    <Dialog open={open} onOpenChange={(next) => { if (!connect.isPending) setOpen(next); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("Turn on agents")}</DialogTitle>
          <DialogDescription>{t("NyxID will be able to read the directory for {{workspace}}, manage its own agents, create work and carry out assignments. Each person still chooses which agents to share.", { workspace: name })}</DialogDescription>
        </DialogHeader>
        {connect.isError && <p role="alert" className="type-secondary text-destructive">{error}</p>}
        <div className="flex justify-end gap-2">
          <Button disabled={connect.isPending} variant="ghost" onClick={() => setOpen(false)}>{t("Back")}</Button>
          <Button disabled={connect.isPending} variant="primary"
            onClick={() => connect.mutate({ kind: "connect_nyxid" }, { onSuccess: () => setOpen(false) })}>
            {t("Turn on agents")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  </div>;
}
