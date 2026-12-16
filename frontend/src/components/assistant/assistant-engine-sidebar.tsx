import { readGroupInvite, clearGroupInvite } from "@/lib/collaboration-invite";
import { GroupInviteDialog } from "./collaboration-group-controls";
import { useConnectionDown } from "@/hooks/use-connection-down";
import { useRosterActivity } from "@/hooks/use-agent-activity";
import { lazy, Suspense, useContext, useEffect, useMemo, useState, useSyncExternalStore, type ComponentProps } from "react";
import { AssistantMobileThreadsContext } from "./assistant-threads-context";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useRouterState } from "@tanstack/react-router";
import {
  AssistantSidebar,
  type SidebarAgents,
  type SidebarGroups,
} from "@/components/assistant/assistant-sidebar";
import { useFeature } from "@/hooks/use-feature-flag";
import {
  unreadSources,
  useNotificationSourceRead,
  useNotificationSummary,
  useNotificationsEnabled,
} from "@/hooks/use-assistant-notifications";
import { useNyxAgentThreads } from "@/hooks/use-assistant-nyxagent";
import { useOrgGuestConversations } from "@/hooks/use-org-guest-conversations";
import { selectedAgentOf, useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { useNyxBotGroups } from "@/hooks/use-nyxbot-groups";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { chatHistoryApi } from "@/lib/assistant/chat-history-api";
import { directAssistantTransport } from "@/lib/assistant/direct-transport";
import { isDirectConversationId, isNyxAgentConversationId } from "@/lib/assistant/conversation-ids";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { groupWithDisplayNames } from "@/lib/assistant/nyxbot-labels";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { useAuthStore } from "@/stores/auth-store";
import { orgGuestConversationId } from "@/schemas/org-guest-conversation";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import type { Conversation } from "@/types/assistant";

const NewAgentDialog = lazy(() => import("./nyxbot-agent-forms").then((m) => ({ default: m.NewAgentDialog })));
const AgentDetailsSheet = lazy(() => import("./nyxbot-agent-details").then((m) => ({ default: m.AgentDetailsSheet })));
const NewGroupDialog = lazy(() => import("./nyxbot-group-forms").then((m) => ({ default: m.NewGroupDialog })));

export function AssistantEngineSidebar({
  engine,
  guestAgentId,
  ...props
}: ComponentProps<typeof AssistantSidebar> & {
  readonly engine: "actor" | "direct" | "nyxagent";
  readonly guestAgentId?: string;
}) {
  const { t } = useUiTranslation();
  const userId = useAuthStore((state) => state.user?.id);
  const mobileDrawer = useContext(AssistantMobileThreadsContext);
  const [mobileBrowse, setMobileBrowse] = useState<{ owner?: string; agent?: string; workspace: boolean }>();
  const browse = mobileBrowse?.owner === userId ? mobileBrowse : undefined;
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const search = useRouterState({
    select: (state) => parseAssistantSearch(state.location.search as Record<string, unknown>),
  });
  const onChatRoute = useRouterState({
    select: (state) => state.location.pathname.replace(/\/+$/, "") === "/assistant",
  });
  const directEnabled = useFeature(FEATURE_FLAG.DIRECT_CHAT_ENGINE);
  const nyxagentEnabled = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const groups = useNyxBotGroups(nyxagentEnabled);
  const [creationOpener, setCreationOpener] = useState<HTMLElement | null>(null);
  const [creatingAgent, setCreatingAgent] = useState<"personal" | "org">();
  const orgAgentsEnabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const [creatingGroup, setCreatingGroup] = useState(false);
  const [inviteToken, setInviteToken] = useState(readGroupInvite);
  useEffect(() => {
    const change = () => setInviteToken(readGroupInvite());
    window.addEventListener("hashchange", change);
    return () => window.removeEventListener("hashchange", change);
  }, []);
  const closeInvite = () => { clearGroupInvite(); setInviteToken(null); };
  const [detailsAgentId, setDetailsAgentId] = useState<string>();
  const openThread = search.draft ? undefined : search.c;
  const openGroup = onChatRoute ? search.g : undefined;
  const home = onChatRoute && !search.c && !search.draft && !search.agent && !search.g;
  const openThreadAgentId = useSyncExternalStore(
    nyxAgentTransport.subscribe,
    () => nyxAgentTransport.getConversation(openThread)?.agent?.id,
  );
  const agents = useNyxBotAgents(nyxagentEnabled);
  const activityMood = useRosterActivity(agents.dataUpdatedAt, nyxagentEnabled);
  // Unread markers come from the notification summary; opening a thread or
  // crew reports it read once the tab has shown it for a moment.
  const notificationsEnabled = useNotificationsEnabled();
  const notificationSummary = useNotificationSummary(notificationsEnabled);
  const unread = useMemo(() => unreadSources(notificationSummary.data), [notificationSummary.data]);
  useNotificationSourceRead({
    conversationId: openThread && !orgGuestConversationId.test(openThread) ? openThread : undefined,
    groupId: openGroup,
    enabled: notificationsEnabled,
  });
  // An open group expands no agent; otherwise the open thread's agent, the
  // agent in the URL, or NyxBot.
  const selectedAgent = mobileDrawer && browse?.agent
    ? agents.data?.agents.find((agent) => agent.id === browse.agent)
    : openGroup
    ? undefined
    : selectedAgentOf(agents.data?.agents, guestAgentId ?? openThreadAgentId, search.agent);
  const nyx = useNyxAgentThreads({ agentId: selectedAgent?.id, enabled: nyxagentEnabled && selectedAgent?.can_use !== false });
  const guest = useOrgGuestConversations(nyxagentEnabled && selectedAgent?.owner_kind === "org" && selectedAgent.can_govern
    ? selectedAgent.id : undefined);
  const guestThreads: Conversation[] = guest.isError ? [] : (guest.data?.pages ?? [])
    .flatMap((page) => page.conversations.map((conversation) => ({
      ...conversation,
      title: t("Guest conversation"),
      channel: {
        ...conversation.channel,
        channel_agent_id: conversation.channel.nyxbot_channel_id,
      },
    })));
  const actorKey = ["assistant", "actor", userId, "sidebar"];
  // The earlier engines' chats are not listed in NyxAgent mode, so they are
  // not fetched either.
  const actors = useQuery({
    queryKey: actorKey,
    queryFn: ({ signal }) => chatHistoryApi.listConversationMetas(signal),
    enabled: engine !== "actor" && !nyxagentEnabled,
    retry: false,
  });
  useSyncExternalStore(
    directAssistantTransport.subscribeState,
    directAssistantTransport.getRevision,
    directAssistantTransport.getRevision,
  );
  // Chats from the earlier engines (NyxAgent mode lists threads under their
  // agent instead).
  const rows = new Map<string, Conversation>();
  for (const row of nyxagentEnabled ? [] : (actors.data ?? [])) {
    rows.set(row.id, {
      id: row.id,
      title: row.title,
      created_at: row.createdAt,
      last_message_at: row.updatedAt,
      message_count: row.messageCount,
    });
  }
  if (directEnabled && !nyxagentEnabled) {
    for (const row of directAssistantTransport.getConversationsSnapshot()) {
      const turn = directAssistantTransport.getHistorySnapshot(row.id)?.activeTurn;
      rows.set(row.id, {
        ...row,
        active_turn:
          turn && ["running", "waiting"].includes(turn.status)
            ? { turn_id: turn.turnId ?? row.id, started_at: row.last_message_at }
            : null,
      });
    }
  }
  if (!nyxagentEnabled) {
    for (const row of props.conversations) rows.set(row.id, row);
  }

  function goTo(next: { c?: string; draft?: true; agent?: string; g?: string }) {
    void navigate({
      to: "/assistant" as never,
      search: { ...next, ...(search.mock ? { mock: 1 } : {}) } as never,
    });
  }

  const agentsModel: SidebarAgents | undefined = nyxagentEnabled
    ? {
        agents: agents.data?.agents ?? [],
        activityMood,
        destroyedTruncated: agents.data?.destroyed_truncated,
        loading: agents.isPending || agents.isFetching,
        loadError: agents.error
          ? (agents.data ? t("Could not refresh agents.") : t("Could not load agents."))
          : undefined,
        onRetry: () => { void agents.refetch(); },
        selectedAgentId: selectedAgent?.id,
        threads: [...nyx.conversations, ...guestThreads].sort((a, b) =>
          b.last_message_at.localeCompare(a.last_message_at)),
        threadsLoading: Boolean(selectedAgent) && !nyx.threadsLoaded,
        onMoreGuestThreads: guest.hasNextPage ? () => { void guest.fetchNextPage(); } : undefined,
        loadingGuestThreads: guest.isFetchingNextPage,
        guestThreadsError: guest.isError,
        // An agent lands on its latest thread (or a new one when it has none).
        onSelectAgent: (agentId) => {
          if (mobileDrawer) setMobileBrowse({ owner: userId, agent: agentId, workspace: false });
          else goTo({ agent: agentId });
        },
        mobileThreadList: mobileDrawer && !browse?.workspace && Boolean(selectedAgent) &&
          (Boolean(browse?.agent) || (onChatRoute && !home && !openGroup)),
        onBackToWorkspace: mobileDrawer ? () => setMobileBrowse({ owner: userId, agent: selectedAgent?.id, workspace: true }) : undefined,
        onNewThread: (agentId) => goTo({ draft: true, agent: agentId }),
        onAgentDetails: setDetailsAgentId,
        onNewAgent: (owner, opener) => { setCreationOpener(opener ?? null); setCreatingAgent(owner); },
        canCreateOrgAgent: orgAgentsEnabled,
        homeActive: home && !search.skill,
        onHome: () => goTo({}),
        unreadThreadIds: unread.conversationIds,
      }
    : undefined;
  const groupsModel: SidebarGroups | undefined = nyxagentEnabled
    ? {
        // Group payloads name members by handle; show their display names.
        groups: (groups.data ?? []).map((group) =>
          groupWithDisplayNames(group, agents.data?.agents),
        ),
        selectedGroupId: openGroup,
        loading: groups.isPending,
        onSelectGroup: (groupId) => goTo({ g: groupId }),
        onNewGroup: (opener) => { setCreationOpener(opener ?? null); setCreatingGroup(true); },
        unreadGroupIds: unread.groupIds,
      }
    : undefined;
  // Offline, the window's banner says it once; the lists refresh when the
  // connection returns. A dropped connection is not a sent message here.
  const online = !useConnectionDown();
  const loadError = !online || !groups.error
    ? undefined
    : groups.error.message.startsWith("Connection interrupted")
      ? t("Could not load crews. Check your connection; they reload when it's back.")
      : t("Could not load crews. {{error}}", { error: translateErrorMessage(groups.error.message) });

  return (
    <>
      <AssistantSidebar
        {...props}
        agents={agentsModel}
        groups={groupsModel}
        notice={props.notice ?? loadError}
        conversations={[...rows.values()].sort((a, b) =>
          b.last_message_at.localeCompare(a.last_message_at),
        )}
        onSelect={(id) => {
          if (orgGuestConversationId.test(id)) goTo({ c: id, agent: selectedAgent?.id });
          else props.onSelect(id);
        }}
        onRename={(id, title) => nyxAgentTransport.rename(id, title)}
        onDelete={async (id) => {
          if (isNyxAgentConversationId(id)) {
            await nyxAgentTransport.delete(id);
          } else if (isDirectConversationId(id)) {
            if (rows.get(id)?.active_turn) return;
            await directAssistantTransport.deleteConversation(id);
          } else if (engine !== "actor") {
            await chatHistoryApi.deleteConversation(id);
            await queryClient.invalidateQueries({ queryKey: actorKey });
          } else {
            await props.onDelete(id);
            return;
          }
          // Let the owning page perform its route cleanup after successful deletion.
          if (id === props.activeConversationId) props.onNewChat();
        }}
      />
      {inviteToken && nyxagentEnabled ? <GroupInviteDialog token={inviteToken} onClose={closeInvite} onJoined={(group) => {closeInvite(); goTo({ g: group.id });}} /> : null}
      {creatingGroup && <Suspense fallback={null}>
        <NewGroupDialog
          returnFocus={creationOpener}
          agents={agents.data?.agents ?? []}
          onClose={() => setCreatingGroup(false)}
          onCreated={(group) => {
            setCreatingGroup(false);
            goTo({ g: group.id });
          }}
        />
      </Suspense>}
      {creatingAgent && <Suspense fallback={null}>
        <NewAgentDialog
          returnFocus={creationOpener}
          owner={creatingAgent}
          onClose={() => setCreatingAgent(undefined)}
          onCreated={(created) => {
            setCreatingAgent(undefined);
            goTo({ c: created.home_conversation_id });
          }}
        />
      </Suspense>}
      {detailsAgentId !== undefined && <Suspense fallback={null}>
        <AgentDetailsSheet
          agentId={detailsAgentId}
          agents={agents.data?.agents ?? []}
          open
          onOpenChange={(open) => {
            if (!open) setDetailsAgentId(undefined);
          }}
          onDeleted={() => {
            setDetailsAgentId(undefined);
            goTo({});
          }}
        />
      </Suspense>}
    </>
  );
}
