import { createContext, lazy, Suspense, useContext, useRef, type ReactNode } from "react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { MessageCircle } from "lucide-react";
import { useWorkspaceSnapshot, type Board } from "@/hooks/use-assistant-workspaces";
import { useFeature } from "@/hooks/use-feature-flag";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { team } from "@/schemas/workspace-map";
import { AssistantButton } from "./ui/button";
import { WorkspaceChatContext, useOpenWorkspaceChat } from "./workspace-chat-context";

const Panel = lazy(() => import("./workspace-chat-panel"));
const ChatLinks = createContext<ReadonlyMap<string, string>>(new Map());

export function WorkspaceChats({ children }: { children: ReactNode }) {
  const { chat } = useSearch({ from: "/assistantLayout/assistant/workspaces" });
  const navigate = useNavigate();
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const setup = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP);
  const visible = engine && chat && (chat !== "setup" || setup);
  const opener = useRef<HTMLElement | null>(null);
  function open(target: string, button: HTMLElement) {
    opener.current = button;
    void navigate({
      to: "/assistant/workspaces",
      search: previous => ({ ...previous, chat: target }),
      state: { workspaceChat: target },
      replace: !!visible,
      resetScroll: false,
    });
  }
  return <WorkspaceChatContext value={engine ? open : null}>
    <div data-workspace-chat-open={visible || undefined} className={visible ? "min-[1152px]:pr-[420px]" : undefined}>
      {children}
    </div>
    {visible && <Suspense fallback={<p role="status" className="sr-only">{t("Loading conversation...")}</p>}>
      <Panel target={chat} opener={opener} />
    </Suspense>}
  </WorkspaceChatContext>;
}

// Only the Team and Work snapshots carry the server's mapping from a
// workspace agent to this person's local agent. Share one lookup per board.
export function WorkspaceChatDirectory({ board, children, showFeedback = true }: { board: Board; children: ReactNode; showFeedback?: boolean }) {
  const enabled = !!useOpenWorkspaceChat();
  const query = useWorkspaceSnapshot({ ...board, view: "team" }, team, enabled);
  const links = new Map<string, string>();
  if (enabled && query.isSuccess) {
    for (const page of query.data.pages) {
      for (const agent of page.agents) if (agent.chat) links.set(agent.id, agent.chat.agent);
    }
  }
  return <ChatLinks value={links}>
    {children}
    {enabled && showFeedback && (query.interrupted || query.isError) && <p role="alert" className="type-secondary">
      {t("Some entries couldn’t be loaded.")}{" "}
      <AssistantButton variant="quiet" onClick={() => void (query.isFetchNextPageError ? query.fetchNextPage() : query.refetch())}>{t("Retry")}</AssistantButton>
    </p>}
    {enabled && query.hasNextPage && !query.isError && <AssistantButton variant="quiet" isLoading={query.isFetchingNextPage}
      onClick={() => void query.fetchNextPage()}>{t("Load more chat links")}</AssistantButton>}
  </ChatLinks>;
}

export function WorkspaceAgentChat({ name, agent, id }: { name: string; agent?: string; id?: string }) {
  const open = useOpenWorkspaceChat();
  const links = useContext(ChatLinks);
  const local = agent ?? (id && links.get(id));
  if (!local || !open) return null;
  return <AssistantButton variant="text" data-workspace-chat={`agent:${local}`} aria-haspopup="dialog" aria-label={t("Chat with {{name}}", { name })}
    className="h-auto min-h-6 gap-1 px-1 text-violet-deep [&_svg]:size-3.5"
    onClick={event => open(`agent:${local}`, event.currentTarget)}>
    <MessageCircle aria-hidden />{t("Chat")}
  </AssistantButton>;
}
