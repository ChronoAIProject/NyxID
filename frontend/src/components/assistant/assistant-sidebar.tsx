import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label } from "@/components/ui/label";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { AssistantAccountMenu } from "@/components/assistant/assistant-account-menu";
import { useContext, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useShallow } from "zustand/react/shallow";
import { createPortal } from "react-dom";
import { AssistantThreadsContext } from "./assistant-threads-context";
import { AssistantThreadList, ThreadChannelSummary } from "./assistant-thread-list";
import { conversationChannelName, conversationChannelPlatform, conversationDisplayTitle } from "@/lib/assistant/channel-thread-presentation";
import { ChannelPlatformGlyph } from "@/components/shared/channel-platform-glyph";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useQuery } from "@tanstack/react-query";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { SidebarRailContext } from "./sidebar-rail-context";
import { zodResolver } from "@hookform/resolvers/zod";
import { useAppForm } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { nyxAgentTitleSchema } from "@/schemas/assistant-nyxagent";
import { isNyxAgentConversationId } from "@/lib/assistant/conversation-ids";
import { AgentAvatar, AgentAvatarStack } from "@/components/assistant/nyxbot-agent-avatar";
import { AgentStatusDot } from "@/components/assistant/nyxbot-agent-panels";
import {
  ROSTER_ACTIVITY_LABELS,
  type AgentRosterMood,
} from "../../../../shared/agent-avatars/activity";
import { useAgentAvatarsEnabled } from "@/hooks/use-agent-avatars";
import { rosterMoodFor, type AgentActivityMood } from "@/hooks/use-agent-activity";
import {
  AGENT_STATUS_LABEL,
  agentHandle,
  agentOwnerSections,
  agentSectionTitle,
  agentTitle,
  channelPlatformName,
  crewOwnerSections,
  crewSectionTitle,
  splitChannelThreads,
  type ChannelThreadGroup,
} from "@/lib/assistant/nyxbot-labels";
import { ChatKindIcon } from "@/components/assistant/nyxbot-channel-chats";
import type { AssistantAgent, AssistantGroup } from "@/schemas/assistant-nyxagent";
import {
  Activity,
  BookOpen,
  Building2,
  ChevronRight,
  ChevronsUpDown,
  FileText,
  Loader2,
  MoreHorizontal,
  MessageSquare,
  MessagesSquare,
  PencilLine,
  Pin,
  PinOff,
  Plus,
  RefreshCw,
  Settings2,
  SlidersHorizontal,
  Trash2,
  User,
  Users,
  type LucideIcon,
} from "lucide-react";
import { Link } from "@tanstack/react-router";
import {
  ApprovalsGlyph,
  AutomationsGlyph,
  HomeGlyph,
  MachinesGlyph,
  WorkspacesGlyph,
  PluginsGlyph,
} from "@/components/assistant/sidebar-nav-glyphs";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { useAssistantWorkspaceCounts } from "@/hooks/use-assistant-workspace";
import { workspaceLinkEvents } from "@/lib/assistant/workspace-views";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { cn } from "@/lib/utils";
import { useAuthStore } from "@/stores/auth-store";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { usePinnedConversationIds } from "@/hooks/use-conversation-pins";
import { pinnedConversationsFirst, useAssistantPinsStore } from "@/stores/assistant-pins-store";
import type { Conversation } from "@/types/assistant";

/**
 * Titles run to the very end of the column, so whenever the 3-dot is showing
 * it would otherwise sit on top of the text. Masking the tail (rather than
 * covering it with a chip) keeps the fade correct on every row background --
 * default, hover and active are all translucent overlays over `background`,
 * so no single gradient colour would match all three.
 */
const TITLE_FADE =
  "[mask-image:linear-gradient(to_right,#000_calc(100%_-_3rem),transparent_calc(100%_-_1.75rem))]";

function PinnedChatMarker() {
  useUiTranslation();
  return <Pin role="img" aria-label={translateUi("Pinned chat")} className="h-3 w-3 shrink-0 text-text-tertiary" />;
}

/*
 * Sidebar rows (DESIGN.md "Assistant sidebar"): every row's content starts
 * 20 px from the sidebar edge (10 px column padding + 10 px row padding), rows
 * are 14 px text, and the open page tints lilac with a violet icon.
 */
const NAV_ROW =
  "assistant-ui flex w-full min-w-0 items-center gap-2.5 rounded-[10px] px-2.5 py-[7px] text-left transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.985] active:duration-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep motion-reduce:active:scale-100";
const NAV_ROW_ON = "bg-lilac-soft type-row-title text-violet-deep";
const NAV_ROW_OFF = "type-body text-muted-foreground hover:bg-overlay hover:text-foreground";
// Mockup icons: 18 px; the open page's icon turns violet with a soft tinted fill.
const NAV_ICON = (on: boolean) =>
  cn("size-[18px] shrink-0", on ? "text-violet-deep [--nav-glyph-fill:color-mix(in_srgb,var(--color-violet)_22%,transparent)]" : "text-current");
const LABEL_ROW = "flex min-h-0 items-center px-2.5 pt-3 pb-1.5 type-group-label uppercase tracking-[1.4px] text-faint";

function GroupLabel({ children, action }: { readonly children: string; readonly action?: ReactNode }) {
  useUiTranslation();
  return (
    // A label holding an action (PERSONAL AGENTS +) is 40 px, as in the mockup.
    <div className={cn(LABEL_ROW, action && "pb-2.5")}>
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {action}
    </div>
  );
}

/** Two initials for the account avatar: "Dannick Young" becomes "DY". */
function accountInitials(name: string | null | undefined, email: string | null | undefined): string {
  const source = (name ?? "").trim() || (email ?? "").split("@")[0] || "";
  const words = source.split(/[\s._-]+/u).filter(Boolean);
  const letters = words.length > 1 ? [words[0], words[words.length - 1]] : [source];
  return letters
    .map((word) => [...(word ?? "")][0] ?? "")
    .join("")
    .slice(0, 2)
    .toLocaleUpperCase();
}

/** Workspace destination that is visible per the mockup but not yet built. */
function ComingSoonItem({
  icon: Icon,
  label,
  trailing,
}: {
  readonly icon: LucideIcon;
  readonly label: string;
  readonly trailing?: ReactNode;
}) {
  useUiTranslation();
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-disabled="true"
          data-keep-drawer-open=""
          className="shell-nav-item flex w-full cursor-not-allowed items-center text-left text-muted-foreground opacity-50"
        >
          <Icon className="h-4 w-4 shrink-0 text-text-tertiary" />
          <span className="min-w-0 flex-1 truncate">{label}</span>
          {trailing}
        </button>
      </TooltipTrigger>
      <TooltipContent side="right">{translateUi("Coming soon")}</TooltipContent>
    </Tooltip>
  );
}

/**
 * One sidebar chat row: a full-width select button with the 3-dot menu laid
 * over its right edge, so the content uses the whole row. When the trigger
 * appears, the content fades beneath it without changing the layout.
 *
 * The always-on state is keyed on `(hover: none)`, not on a breakpoint: a
 * pointer-less device can be any width (an iPad is `md`), and app.css already
 * force-shows `group-hover:opacity-100` there. Revealing on width instead
 * would leave a wide tablet with a visible but `pointer-events: none` trigger
 * whose taps fall through to the title button underneath.
 *
 * The menu is a menu -- opening it must never look like a delete prompt --
 * and its Delete item raises the confirmation instead of deleting outright,
 * because the conversation and its history go permanently.
 */
function ConversationRow({
  conversation,
  active,
  ownerUserId,
  onSelect,
  onRequestDelete,
  onRequestRename,
  pinned,
  onTogglePin,
  showDetails = false,
  unread = false,
}: {
  readonly conversation: Conversation;
  readonly active: boolean;
  readonly ownerUserId: string | null;
  readonly onSelect: () => void;
  readonly onRequestDelete: () => void;
  readonly onRequestRename?: () => void;
  readonly pinned: boolean;
  readonly onTogglePin?: () => void;
  readonly showDetails?: boolean;
  /** The thread has unread notifications. */
  readonly unread?: boolean;
}) {
  useUiTranslation();
  const [menuOpen, setMenuOpen] = useState(false);
  const optionsTrigger = useRef<HTMLButtonElement>(null);
  const rowList = useRef<HTMLElement | null>(null);
  const pinAction = useRef(false);
  const draft = useAssistantDraftStore((state) =>
    ownerUserId && state.ownerUserId === ownerUserId
      ? (state.drafts[`conv:${conversation.id}`]?.text ?? "")
      : "",
  );
  const draftPreview = draft.replace(/\s+/g, " ").trim().slice(0, 80);
  // Today's threads show the time, older ones a short date (mockup thread list).
  const shownAtIso = conversation.channel?.thread_id ? conversation.created_at : conversation.last_message_at;
  const shownAtDate = new Date(shownAtIso);
  const shownAt = Number.isNaN(shownAtDate.getTime())
    ? ""
    : shownAtDate.toDateString() === new Date().toDateString()
      ? shownAtDate.toLocaleTimeString(getFormattingLocale(), { hour: "numeric", minute: "2-digit" })
      : shownAtDate.toLocaleDateString(getFormattingLocale(), { month: "short", day: "numeric" });
  // A chat app thread is named after its chat (group name, or the person).
  const shownTitle = conversationDisplayTitle(conversation);
  const showDraft = !active && draftPreview.length > 0;
  const draftPreviewId = `assistant-draft-${conversation.id}`;
  const channelDescriptionId = useId();
  const platform = conversationChannelPlatform(conversation);
  const channelName = conversationChannelName(conversation);
  const channel = platform ? (
    <span id={channelDescriptionId} title={channelName ?? undefined}
      className="inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap text-text-tertiary">
      <ChannelPlatformGlyph platform={platform} className="size-3.5 shrink-0" />
      <span className={showDetails ? undefined : "sr-only"}>{channelName}</span>
    </span>
  ) : null;
  const draftLine = showDraft ? (
    <span id={draftPreviewId} className="flex min-w-0 items-center gap-1 type-secondary text-text-tertiary">
      <PencilLine aria-hidden="true" className="h-2.5 w-2.5 shrink-0" />
      <span className="sr-only">{translateUi("Draft: ")}</span>
      <span className="min-w-0 flex-1 truncate">{draftPreview}</span>
    </span>
  ) : null;

  return (
    <div
      className={cn(
        "group relative flex items-center rounded-[10px] transition-[background-color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.985]",
        active ? "bg-overlay-strong" : "hover:bg-overlay",
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        aria-label={unread ? translateUi("{{title}}, unread", { title: shownTitle }) : shownTitle}
        aria-current={active ? "page" : undefined}
        aria-describedby={[platform ? channelDescriptionId : null, showDraft ? draftPreviewId : null].filter(Boolean).join(" ") || undefined}
        title={conversation.title}
        className={cn(
          "assistant-ui w-full overflow-hidden rounded-[10px] px-2.5 py-[7px] text-left transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep",
          showDetails && "py-[9px]",
          showDetails
            ? "type-row-title text-foreground"
            : active
              ? "type-row-title text-foreground"
              : "type-body text-muted-foreground group-hover:text-foreground",
          "[@media(hover:none)]:[mask-image:linear-gradient(to_right,#000_calc(100%_-_3rem),transparent_calc(100%_-_1.75rem))]",
          "group-hover:[mask-image:linear-gradient(to_right,#000_calc(100%_-_3rem),transparent_calc(100%_-_1.75rem))]",
          menuOpen && TITLE_FADE,
        )}
      >
        <span className="flex min-w-0 items-center gap-1.5">
          {!showDetails && pinned ? <PinnedChatMarker /> : null}
          {conversation.channel?.thread_id ? <MessagesSquare aria-hidden="true" className="h-3 w-3 shrink-0 text-text-tertiary" /> : !showDetails ? <ChatKindIcon
            kind={conversation.channel?.chat_kind}
            className="h-3 w-3 shrink-0 text-text-tertiary"
          /> : null}
          <span className="min-w-0 flex-1 truncate">{shownTitle}</span>
          {showDetails && pinned ? <PinnedChatMarker /> : null}
          {showDetails && !conversation.channel?.thread_id ? <ChatKindIcon kind={conversation.channel?.chat_kind} className="h-3 w-3 shrink-0 text-text-tertiary" /> : null}
          {!showDetails ? channel : null}
          {unread ? (
            <span aria-hidden="true" data-unread-marker="" className="h-1.5 w-1.5 shrink-0 rounded-full bg-primary" />
          ) : null}
          {/* Threads panel: the time sits at the end of the title line (mockup). */}
          {showDetails && !conversation.active_turn && shownAt ? (
            <time dateTime={shownAtIso} className="ml-1 shrink-0 type-account-email tabular-nums text-faint">{shownAt}</time>
          ) : null}
        </span>
        {showDetails ? (
          <span className="mt-0.5 flex items-center justify-between gap-2 type-secondary tracking-[0.01em] text-muted-foreground">
            <span className="min-w-0 flex-1">
              {showDraft ? draftLine : <span className="flex flex-wrap items-center gap-x-1.5">
                {conversation.active_turn ? <span>{translateUi("Working")}</span> : null}
                {conversation.active_turn && conversation.message_count !== undefined ? <span aria-hidden="true">·</span> : null}
                {conversation.message_count !== undefined ? (
                  <span>{translateUi("{{count}} messages", { count: conversation.message_count })}</span>
                ) : null}
              </span>}
            </span>
            {channel}
          </span>
        ) : showDraft ? <span className="mt-0.5 block">{draftLine}</span> : null}
      </button>
      {!conversation.read_only ? <DropdownMenu open={menuOpen} onOpenChange={(open) => {
        if (open) {
          rowList.current = optionsTrigger.current?.closest("nav") ?? null;
          pinAction.current = false;
        }
        setMenuOpen(open);
      }}>
        <DropdownMenuTrigger asChild>
          <button
            ref={optionsTrigger}
            data-conversation-options={conversation.id}
            type="button"
            aria-label={translateUi("Options for {{value1}}", { value1: shownTitle })}
            data-icon-button=""
            data-keep-drawer-open=""
            className={cn(
              "absolute flex items-center justify-center rounded-md bg-card text-15 text-muted-foreground shadow-sm outline-none transition-opacity hover:bg-overlay-strong hover:text-foreground",
              showDetails ? "right-2 top-1/2 -translate-y-1/2" : "right-1 top-1",
              "pointer-events-none opacity-0",
              "[@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100",
              "group-hover:pointer-events-auto group-hover:opacity-100",
              "focus-visible:pointer-events-auto focus-visible:opacity-100",
              "data-[state=open]:pointer-events-auto data-[state=open]:opacity-100",
            )}
          >
            <MoreHorizontal className="size-[1.1em]" />
          </button>
        </DropdownMenuTrigger>
        {/* Above the z-[80] mobile sidebar drawer this can be opened from. */}
        <DropdownMenuContent
          align="end"
          className="min-w-[160px]"
          onCloseAutoFocus={(event) => {
            if (!pinAction.current) return;
            pinAction.current = false;
            // Reordering may remount a row. Search the same sidebar instance:
            // the hidden desktop sidebar also stays mounted beside the mobile drawer.
            const channelKey = conversation.channel
              ? conversation.channel.channel_agent_id ?? `platform:${conversation.channel.platform}`
              : undefined;
            const options = rowList.current?.querySelector<HTMLElement>(`[data-conversation-options="${CSS.escape(conversation.id)}"]`);
            const pins = useAssistantPinsStore.getState();
            const sourceKey = channelKey ? JSON.stringify([channelKey, JSON.stringify([
              pins.ownerUserId === ownerUserId && pins.ids.includes(conversation.id),
              conversation.channel?.parent_chat_id ?? conversation.channel?.chat_id ?? conversation.id,
            ])]) : undefined;
            const trigger = options && !options.closest("[hidden]") ? options
              : (sourceKey ? Array.from(rowList.current?.querySelectorAll<HTMLElement>("[data-channel-source]") ?? [])
                .find((header) => header.dataset.channelSource === sourceKey) : null)
                ?? (channelKey ? rowList.current?.querySelector<HTMLElement>(`[data-channel-group="${CSS.escape(channelKey)}"]`) : null);
            if (trigger?.isConnected) {
              event.preventDefault();
              trigger.focus();
            }
          }}
        >
          {onTogglePin ? (
            <DropdownMenuItem onSelect={() => {
              pinAction.current = true;
              onTogglePin();
            }}>
              {pinned ? <PinOff aria-hidden="true" /> : <Pin aria-hidden="true" />}
              {pinned ? translateUi("Unpin chat") : translateUi("Pin chat")}
            </DropdownMenuItem>
          ) : null}
          {onRequestRename ? (
            <DropdownMenuItem
              onSelect={onRequestRename}
            >
              <PencilLine aria-hidden="true" />{translateUi("Rename")}</DropdownMenuItem>
          ) : null}
          <DropdownMenuItem
            onSelect={onRequestDelete}
            className="text-destructive focus:text-destructive"
          >
            <Trash2 aria-hidden="true" />{translateUi("Delete")}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu> : null}
    </div>
  );
}

/**
 * The NyxBot agents section: NyxBot pinned first, then specialists. Its
 * presence switches the sidebar to the NyxAgent layout (Home, Agents,
 * Groups; no generic New chat and no legacy Chats list).
 */
export interface SidebarAgents {
  readonly agents: readonly AssistantAgent[];
  readonly activityMood?: AgentActivityMood;
  readonly destroyedTruncated?: boolean;
  readonly loading?: boolean;
  readonly loadError?: string;
  readonly onRetry?: () => void;
  /** The agent whose threads are selected. */
  readonly selectedAgentId?: string;
  /** The selected agent's threads, newest first. */
  readonly threads: readonly Conversation[];
  readonly threadsLoading?: boolean;
  readonly onMoreGuestThreads?: () => void;
  readonly loadingGuestThreads?: boolean;
  readonly guestThreadsError?: boolean;
  readonly onSelectAgent: (agentId: string) => void;
  readonly onNewThread: (agentId: string) => void;
  /** Open an agent's details sheet; the row's hover menu offers it. */
  readonly onAgentDetails?: (agentId: string) => void;
  /** Create an agent: personal, or owned by an organization. */
  readonly onNewAgent: (owner: "personal" | "org", opener?: HTMLElement | null) => void;
  /** Offer organization ownership in "Create agent". */
  readonly canCreateOrgAgent?: boolean;
  /** The NyxBot home is open. */
  readonly homeActive?: boolean;
  readonly onHome?: () => void;
  readonly mobileThreadList?: boolean;
  readonly onBackToWorkspace?: () => void;
  /** Threads (including channel chats) with unread notifications. */
  readonly unreadThreadIds?: ReadonlySet<string>;
}

/** Group chats: the user plus several agents. */
export interface SidebarGroups {
  readonly groups: readonly AssistantGroup[];
  readonly selectedGroupId?: string;
  readonly loading?: boolean;
  readonly onSelectGroup: (groupId: string) => void;
  readonly onNewGroup: (opener?: HTMLElement | null) => void;
  /** Crews with unread notifications; collaboration groups keep their own badge. */
  readonly unreadGroupIds?: ReadonlySet<string>;
}

function agentAccessibleName(agent: AssistantAgent, activity?: AgentRosterMood): string {
  const title = agentTitle(agent);
  const handle = agentHandle(agent);
  const named = handle ? `${title} (${handle})` : title;
  const activeLabel = activity && activity !== "idle"
    ? translateUi(ROSTER_ACTIVITY_LABELS[activity])
    : undefined;
  if (agent.kind === "nyxbot") {
    const label = translateUi("{{name}} — your personal agent", { name: named });
    return activeLabel ? `${label}, ${activeLabel}` : label;
  }
  const pending = agent.pending_acknowledgements;
  const status = activeLabel ?? (activity === "idle" && agent.status !== "destroyed"
    ? AGENT_STATUS_LABEL.idle
    : AGENT_STATUS_LABEL[agent.status]);
  return translateUi("{{name}}, {{kind}}, {{status}}{{pending}}", {
    name: named,
    kind: translateUi("specialist"),
    status,
    pending: pending
      ? translateUi(", {{requests}}", {
          requests: translateUi("{{count}} pending requests", {
            count: pending,
          }),
        })
      : "",
  });
}

/**
 * One agent. Selecting it expands its threads beneath it with a
 * per-agent "New chat"; destroyed specialists are dimmed.
 */
/** Chats of one channel bot shown before "Show more". */
const CHANNEL_THREADS_SHOWN = 5;
const AGENT_THREADS_SHOWN = 5;

/**
 * One channel bot's chats under its agent: collapsed to a single row (open
 * while it holds the open thread) so busy bots do not flood the sidebar.
 */
function ChannelThreadsGroup({
  group,
  activeThreadId,
  renderThread,
  unreadThreadIds,
  forceOpen = false,
}: {
  readonly group: ChannelThreadGroup;
  readonly activeThreadId: string | undefined;
  readonly renderThread: (conversation: Conversation) => ReactNode;
  readonly unreadThreadIds?: ReadonlySet<string>;
  readonly forceOpen?: boolean;
}) {
  useUiTranslation();
  const holdsActive = group.threads.some((thread) => thread.id === activeThreadId);
  // A click opens or closes the section for the thread open at that moment;
  // opening another of its chats opens it again.
  const [pinned, setPinned] = useState<{ open: boolean; active: string | undefined }>();
  const [shown, setShown] = useState(CHANNEL_THREADS_SHOWN);
  const open = forceOpen || (
    pinned && (pinned.active === activeThreadId || !holdsActive) ? pinned.open : holdsActive
  );
  const running = group.threads.some((thread) => thread.active_turn);
  const unread = group.threads.some((thread) => unreadThreadIds?.has(thread.id));
  const pinnedIds = usePinnedConversationIds();
  const visible = pinnedConversationsFirst(group.threads, pinnedIds).filter(
    (thread, index) => index < shown || thread.id === activeThreadId,
  );
  const parentGroups = new Map<string, Conversation[]>();
  for (const thread of visible) {
    const parentChatId = thread.channel?.parent_chat_id ?? thread.channel?.chat_id ?? thread.id;
    const key = JSON.stringify([pinnedIds.has(thread.id), parentChatId]);
    const siblings = parentGroups.get(key);
    if (siblings) siblings.push(thread);
    else parentGroups.set(key, [thread]);
  }
  const hidden = group.threads.length - visible.length;
  const platform = channelPlatformName(group.platform);
  const count = group.threads.length;
  return (
    <div>
      <button
        type="button"
        aria-expanded={open}
        data-channel-group={group.key}
        aria-label={translateUi("{{label}} on {{platform}}, {{count}} chats{{status}}", {
          label: group.label,
          platform,
          count,
          status: `${running ? translateUi(", working") : ""}${unread ? translateUi(", unread") : ""}`,
        })}
        onClick={() => setPinned({ open: !open, active: activeThreadId })}
        data-keep-drawer-open=""
        className="flex w-full items-center gap-1.5 rounded-lg py-1 pl-2 pr-2 text-left text-14 text-text-tertiary transition-colors hover:bg-overlay hover:text-foreground"
      >
        <ChevronRight
          aria-hidden="true"
          className={cn("h-3 w-3 shrink-0 transition-transform", open && "rotate-90")}
        />
        <span className="min-w-0 flex-1 truncate">{group.label}</span>
        <span className="hidden shrink-0 rounded-md border border-hairline bg-overlay px-1 type-group-label text-text-tertiary @min-[15rem]:inline">
          {platform}
        </span>
        {running ? (
          <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-primary" />
        ) : unread && !open ? (
          <span aria-hidden="true" data-unread-marker="" className="h-1.5 w-1.5 shrink-0 rounded-full bg-primary" />
        ) : null}
        <span className="shrink-0 tabular-nums text-13">{count}</span>
      </button>
      {open ? (
        // The guide line runs down from the chevron's centre.
        <div className="ml-3.5 space-y-px border-l border-border/60 pl-1">
          {Array.from(parentGroups, ([key, children]) => {
            const followed = children.some((thread) => thread.channel?.thread_id);
            return <div key={key}>
              {followed ? <p className="px-3 pt-1 text-13 text-text-tertiary">{children.find((thread) => thread.channel?.parent_title)?.channel?.parent_title ?? translateUi("Channel chat")}</p> : null}
              <div className={followed ? "ml-2 border-l border-hairline pl-1" : undefined}>{children.map((thread) => renderThread(thread))}</div>
            </div>;
          })}
          {hidden > 0 ? (
            <button
              type="button"
              onClick={() => setShown((value) => value + CHANNEL_THREADS_SHOWN * 4)}
              data-keep-drawer-open=""
              className="w-full rounded-lg px-3 py-1 text-left text-13 text-text-tertiary transition-colors hover:bg-overlay hover:text-muted-foreground"
            >{translateUi("Show {{count}} more", { count: Math.min(hidden, CHANNEL_THREADS_SHOWN * 4) })}</button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/** The @handle a display name hides, a hover away (agents keep one line). */
function HandleTooltip({ handle, children }: { readonly handle?: string; readonly children: ReactNode }) {
  useUiTranslation();
  if (!handle) return children;
  return (
    <TooltipProvider delayDuration={200}>
      <Tooltip>
        <TooltipTrigger asChild>{children}</TooltipTrigger>
        <TooltipContent side="bottom" align="start" className="text-13">{handle}</TooltipContent>
      </Tooltip>
    </TooltipProvider>
  );
}

function AgentRow({
  agent,
  selected,
  model,
  activeThreadId,
  renderThread,
  threadColumnEnabled = true,
  resetVersion,
}: {
  readonly agent: AssistantAgent;
  readonly selected: boolean;
  readonly model: SidebarAgents;
  readonly activeThreadId: string | undefined;
  readonly renderThread: (conversation: Conversation, showDetails?: boolean) => ReactNode;
  readonly threadColumnEnabled?: boolean;
  readonly resetVersion: number;
}) {
  useUiTranslation();
  const activity = useAgentAvatarsEnabled()
    ? (model.activityMood ?? rosterMoodFor)(agent)
    : undefined;
  const nyxbot = agent.kind === "nyxbot";
  const threadsColumn = useContext(AssistantThreadsContext);
  // Clicking the selected agent folds its threads away for the thread open at
  // that moment; opening another of its threads unfolds them again.
  const [folded, setFolded] = useState<{ active: string | undefined }>();
  const expanded = !threadsColumn && !model.onBackToWorkspace && selected && !(folded && folded.active === activeThreadId);
  const separateThreads = Boolean(threadsColumn && threadColumnEnabled && selected && !model.homeActive);
  const highlighted = selected && (!threadsColumn || separateThreads);
  const platforms = [...new Set(agent.channels.map((channel) => channel.platform))];
  const pinnedIds = usePinnedConversationIds();
  const canReadGuestHistory = agent.owner_kind === "org" && agent.can_govern === true;
  const threads = expanded
    ? splitChannelThreads(agent.can_use === false ? model.threads.filter((thread) => thread.read_only) : model.threads)
    : { own: [], bots: [] };
  const ordered = pinnedConversationsFirst(threads.own, pinnedIds);
  const [showAllThreads, setShowAllThreads] = useState(false);
  const [wasSelected, setWasSelected] = useState(selected);
  const [lastResetVersion, setLastResetVersion] = useState(resetVersion);
  // Reset disclosure before rendering a new selection, keeping the row mounted.
  if (wasSelected !== selected || lastResetVersion !== resetVersion) {
    setWasSelected(selected);
    setLastResetVersion(resetVersion);
    setFolded(undefined);
    setShowAllThreads(false);
  }
  const threadListId = useId();
  const ownerUserId = useAuthStore((state) => state.user?.id ?? null);
  const draftedConversationIds = useAssistantDraftStore(
    useShallow((state) =>
      ownerUserId && state.ownerUserId === ownerUserId
        ? Object.entries(state.drafts)
            .filter(([key, draft]) => key.startsWith("conv:") && draft.text.trim())
            .map(([key]) => key.slice("conv:".length))
            .sort()
        : [],
    ),
  );
  const recentThreads = ordered.filter(
    (conversation, index) =>
      index < AGENT_THREADS_SHOWN ||
      pinnedIds.has(conversation.id) ||
      conversation.id === activeThreadId ||
      conversation.active_turn ||
      draftedConversationIds.includes(conversation.id) ||
      model.unreadThreadIds?.has(conversation.id),
  );
  const hiddenThreads = ordered.length - recentThreads.length;
  const pending = agent.pending_acknowledgements;
  const name = agentTitle(agent);
  const handle = agentHandle(agent);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuTrigger = useRef<HTMLButtonElement>(null);
  const sticky = useRef<HTMLDivElement>(null);
  // `data-stuck` marks the row while it is pinned (its threads scroll beneath
  // it). Only then does the list drop its top fade (app.css); otherwise rows
  // would end in a hard cut.
  useLayoutEffect(() => {
    const element = sticky.current;
    const scroller = element?.closest<HTMLElement>("[data-scroll-fade]");
    const block = element?.parentElement;
    if (!expanded || !element || !scroller || !block) return;
    const update = () => {
      const top = scroller.getBoundingClientRect().top;
      const box = block.getBoundingClientRect();
      element.toggleAttribute("data-stuck", box.top < top - 0.5 && box.bottom > top + element.offsetHeight);
    };
    update();
    scroller.addEventListener("scroll", update, { passive: true });
    return () => {
      scroller.removeEventListener("scroll", update);
      element.removeAttribute("data-stuck");
    };
  }, [expanded]);
  const { open: openPanel } = useAccountPanel();
  const canChat = agent.status !== "destroyed" && agent.can_use !== false;
  const hasMenu = canChat || nyxbot || Boolean(model.onAgentDetails);
  return (
    <div>
      {separateThreads && threadsColumn ? createPortal(
        <AssistantThreadList model={model} onClose={model.onHome} activeThreadId={activeThreadId}
          renderThread={(thread) => renderThread(thread, true)} />,
        threadsColumn,
      ) : null}
      {/* The open agent stays pinned to the top of the list while its threads
          scroll beneath it (app.css drops the list's top fade meanwhile). */}
      <div
        ref={sticky}
        data-sticky-agent={expanded ? "" : undefined}
        className={cn(
          "group relative",
          // Pinned, it fades the rows sliding under it instead of slicing them.
          expanded && "sticky top-0 z-10 bg-background after:pointer-events-none after:absolute after:inset-x-0 after:top-full after:hidden after:h-4 after:bg-gradient-to-b after:from-background after:to-transparent data-[stuck]:after:block",
        )}
      >
        <HandleTooltip handle={handle}>
          <button
            type="button"
            onClick={() => {
              if (agent.can_use === false && !canReadGuestHistory) {
                model.onAgentDetails?.(agent.id);
              } else if (model.onBackToWorkspace) {
                model.onSelectAgent(agent.id);
              } else if (threadsColumn) {
                if (!separateThreads) model.onSelectAgent(agent.id);
              } else if (selected) {
                if (expanded) setShowAllThreads(false);
                setFolded(expanded ? { active: activeThreadId } : undefined);
              } else {
                setFolded(undefined);
                model.onSelectAgent(agent.id);
              }
            }}
            aria-label={agentAccessibleName(agent, activity)}
            data-agent-id={agent.id}
            aria-expanded={threadsColumn || model.onBackToWorkspace ? undefined : expanded}
            aria-controls={separateThreads ? threadsColumn?.id : undefined}
            aria-current={highlighted ? "page" : undefined}
            // Folding is in place; keep the mobile drawer open for it.
            data-keep-drawer-open={selected || model.onBackToWorkspace ? "" : undefined}
            className={cn(
              // The whole row highlights (also while its options button is
              // hovered); only its content fades under that button.
              "assistant-ui assistant-agent-row flex w-full items-center rounded-[10px] py-[7px] pl-2.5 pr-2.5 text-left transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong group-hover:bg-overlay active:scale-[0.985] active:duration-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep",
              highlighted
                ? "bg-lilac-soft type-row-title text-violet-deep group-hover:bg-lilac-soft"
                : "type-body text-muted-foreground group-hover:text-foreground",
              agent.status === "destroyed" && "opacity-50",
            )}
          >
            <span className="-my-1 flex min-w-0 flex-1 items-center gap-2.5 py-1">
              <span className="relative flex shrink-0">
                <AgentAvatar agent={agent} size="sm" mood={activity} />
                {nyxbot || (activity && activity !== "idle") ? null : (
                  <AgentStatusDot
                    status={
                      activity === "idle" && agent.status !== "destroyed"
                        ? "idle"
                        : agent.status
                    }
                    className="absolute -bottom-0.5 -right-0.5 ring-2 ring-sidebar transition-colors group-hover:ring-sidebar-hover"
                  />
                )}
              </span>
              {/* Keep the avatar outside the text fade's compositing layer. */}
              <span className={cn(
                "flex min-w-0 flex-1 items-center gap-2.5",
                hasMenu && "[@media(hover:none)]:[mask-image:linear-gradient(to_right,#000_calc(100%_-_3rem),transparent_calc(100%_-_1.75rem))] group-hover:[mask-image:linear-gradient(to_right,#000_calc(100%_-_3rem),transparent_calc(100%_-_1.75rem))]",
                menuOpen && TITLE_FADE,
              )}>
              <span className="flex min-w-0 flex-1 items-center gap-1">
                <span className="min-w-0 truncate">{name}</span>
                {!threadsColumn ? <ChevronRight
                  aria-hidden="true"
                  className={cn(
                    "h-3.5 w-3.5 shrink-0 text-text-tertiary transition-transform",
                    expanded && "rotate-90",
                  )}
                /> : null}
              </span>
              {/* Only once the sidebar is wide enough; the bot's chats name it anyway. */}
              {platforms.slice(0, 1).map((platform) => (
                <span
                  key={platform}
                  className="hidden shrink-0 rounded-md border border-hairline bg-overlay px-1 type-group-label text-text-tertiary @min-[15rem]:inline"
                >
                  {channelPlatformName(platform)}
                  {platforms.length > 1 ? translateUi(" +{{value}}", { value: String(platforms.length - 1) }) : ""}
                </span>
              ))}
              {pending > 0 ? (
                <span className="grid h-5 min-w-5 shrink-0 place-items-center rounded-full bg-quiet px-1.5 type-assistant-count text-ask dark:bg-line">
                  {pending}
                </span>
              ) : null}
              </span>
            </span>
          </button>
        </HandleTooltip>
        {hasMenu ? (
          <DropdownMenu open={menuOpen} onOpenChange={setMenuOpen}>
            <DropdownMenuTrigger asChild>
              <button data-icon-button=""
                ref={menuTrigger}
                type="button"
                aria-label={translateUi("Options for {{value1}}", { value1: name })}
                data-keep-drawer-open=""
                className={cn(
                  "absolute right-1 top-1/2 flex size-[1.5em] -translate-y-1/2 items-center justify-center rounded-md bg-card text-15 text-muted-foreground shadow-sm outline-none transition-opacity hover:bg-overlay-strong hover:text-foreground",
                  "pointer-events-none opacity-0",
                  "[@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100",
                  "group-hover:pointer-events-auto group-hover:opacity-100",
                  "focus-visible:pointer-events-auto focus-visible:opacity-100",
                  "data-[state=open]:pointer-events-auto data-[state=open]:opacity-100",
                )}
              >
                <MoreHorizontal className="size-[1.1em]" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="min-w-[160px]">
              {canChat ? (
                <DropdownMenuItem onSelect={() => model.onNewThread(agent.id)}>
                  <Plus aria-hidden="true" />{translateUi("New chat")}</DropdownMenuItem>
              ) : null}
              {model.onAgentDetails ? (
                <DropdownMenuItem onSelect={() => model.onAgentDetails?.(agent.id)}>
                  <Settings2 aria-hidden="true" />{translateUi("Agent details")}</DropdownMenuItem>
              ) : null}
              {nyxbot ? (
                <DropdownMenuItem
                  onSelect={() => void openPanel("nyxbot", {}, menuTrigger.current ?? undefined)}
                >
                  <SlidersHorizontal aria-hidden="true" />{translateUi("NyxBot settings")}</DropdownMenuItem>
              ) : null}
            </DropdownMenuContent>
          </DropdownMenu>
        ) : null}
      </div>
      {expanded && (agent.can_use !== false || canReadGuestHistory) ? (
        // The guide line runs down from the avatar's centre.
        <div
          key={resetVersion}
          role="group"
          aria-label={translateUi("Threads with {{value1}}", { value1: name })}
          className="mb-1 ml-[22px] mt-0.5 space-y-px border-l border-border/60 pl-1"
        >
          <div id={threadListId} className="space-y-px">
            {(showAllThreads ? ordered : recentThreads).map((thread) => renderThread(thread))}
          </div>
          {hiddenThreads > 0 ? (
            <button
              type="button"
              aria-expanded={showAllThreads}
              aria-controls={threadListId}
              data-keep-drawer-open=""
              onClick={() => setShowAllThreads((value) => !value)}
              className="w-full rounded-lg px-3 py-1 text-left text-13 text-text-tertiary transition-colors hover:bg-overlay hover:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-input-focus"
            >
              {showAllThreads ? translateUi("Show fewer") : translateUi("Show {{count}} more", { count: hiddenThreads })}
            </button>
          ) : null}
          {model.threadsLoading && !model.threads.length ? (
            <p className="px-3 py-1.5 text-13 text-text-tertiary">{translateUi("Loading threads...")}</p>
          ) : null}
          {threads.bots.map((group) => (
            <ChannelThreadsGroup
              key={group.key}
              group={group}
              activeThreadId={activeThreadId}
              renderThread={renderThread}
              unreadThreadIds={model.unreadThreadIds}
            />
          ))}
          {model.onMoreGuestThreads ? (
            <button type="button" disabled={model.loadingGuestThreads} onClick={model.onMoreGuestThreads}
              className="w-full rounded-lg px-3 py-2 text-left type-secondary text-text-tertiary hover:bg-overlay">
              {translateUi("Load more guest conversations")}
            </button>
          ) : null}
          {canChat ? (
            <button
              type="button"
              onClick={() => model.onNewThread(agent.id)}
              aria-label={translateUi("New chat with {{value1}}", { value1: name })}
              className="flex w-full items-center gap-2 rounded-lg px-2 py-1 text-left text-14 text-text-tertiary transition-colors hover:bg-overlay hover:text-foreground"
            >
              <Plus aria-hidden="true" className="h-3 w-3" />{translateUi("New chat")}</button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function AgentsSection({
  model,
  activeThreadId,
  renderThread,
  threadColumnEnabled = true,
  createMenu,
  resetVersion,
}: {
  readonly model: SidebarAgents;
  /** The + beside the first label (personal agent, organization agent, crew). */
  readonly createMenu?: ReactNode;
  readonly activeThreadId: string | undefined;
  readonly renderThread: (conversation: Conversation, showDetails?: boolean) => ReactNode;
  readonly threadColumnEnabled?: boolean;
  readonly resetVersion: number;
}) {
  useUiTranslation();
  const [showDestroyed, setShowDestroyed] = useState(false);
  const [lastResetVersion, setLastResetVersion] = useState(resetVersion);
  if (lastResetVersion !== resetVersion) {
    setLastResetVersion(resetVersion);
    setShowDestroyed(false);
  }
  const destroyed = model.agents.filter((agent) => agent.status === "destroyed");
  const sections = agentOwnerSections(
    model.agents.filter((agent) => showDestroyed || agent.status !== "destroyed"),
  );
  // The personal label holds the + menu and the load state, so it stays even
  // while the roster loads, fails or has no personal agent.
  const personal = sections.find((section) => section.kind === "personal");
  const row = (agent: AssistantAgent) => (
    <AgentRow
      key={agent.id}
      agent={agent}
      selected={agent.id === model.selectedAgentId}
      model={model}
      activeThreadId={activeThreadId}
      renderThread={renderThread}
      threadColumnEnabled={threadColumnEnabled}
      resetVersion={resetVersion}
    />
  );
  return (
    <div className="flex flex-col">
      <section aria-label={translateUi("Personal agents")}>
        <GroupLabel action={createMenu}>{translateUi("Personal agents")}</GroupLabel>
        <AgentsLoadState model={model} />
        {personal?.agents.map(row)}
      </section>
      {sections.filter((section) => section !== personal).map((section) => (
        <section key={section.id} aria-label={agentSectionTitle(section)}>
          <GroupLabel>{agentSectionTitle(section)}</GroupLabel>
          {section.agents.map(row)}
        </section>
      ))}
      {destroyed.length ? (
        <div>
          <button
            type="button"
            aria-pressed={showDestroyed}
            onClick={() => setShowDestroyed((value) => !value)}
            className="w-full rounded-[10px] px-2.5 py-1.5 text-left text-13 text-faint transition-colors hover:bg-overlay hover:text-muted-foreground"
          >
            {showDestroyed ? translateUi("Hide destroyed") : translateUi("Show destroyed ({{value1}})", { value1: String(destroyed.length) })}
          </button>
          {model.destroyedTruncated ? (
            <p className="px-3 pb-1.5 type-secondary text-text-tertiary">{translateUi("Older destroyed agents not shown.")}</p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/** Keep a failed roster distinct from an empty one, including in the rail. */
function AgentsLoadState({ model, compact = false }: {
  readonly model: SidebarAgents;
  readonly compact?: boolean;
}) {
  useUiTranslation();
  if (model.loadError) {
    return compact ? (
      <RailItem label={translateUi("{{value1}} Retry", { value1: model.loadError })}>
        <button data-icon-button="" type="button" aria-label={translateUi("{{value1}} Retry", { value1: model.loadError })}
          onClick={model.onRetry} disabled={model.loading} className={cn(RAIL_BUTTON, "text-destructive")}>
          <RefreshCw aria-hidden="true" className="h-4 w-4" />
        </button>
      </RailItem>
    ) : (
      <div role="alert"><ErrorBanner message={model.loadError} onRetry={model.onRetry} /></div>
    );
  }
  if (model.agents.length) return null;
  const label = model.loading ? translateUi("Loading agents...") : translateUi("No agents to show.");
  return compact ? (
    <span role="status" aria-label={label} className={RAIL_BUTTON}>
      {model.loading ? <Loader2 aria-hidden="true" className="h-4 w-4 animate-spin" /> : null}
    </span>
  ) : <p role="status" className="px-2.5 py-1.5 text-13 text-faint">{label}</p>;
}

/**
 * The one place to create: a personal agent, an organization's agent, or a
 * crew (a group chat with several agents).
 */
function CreateAgentMenu({
  agents,
  onNewCrew,
  compact = false,
}: {
  readonly agents: SidebarAgents;
  readonly onNewCrew?: (opener?: HTMLElement | null) => void;
  /** An icon button for the sidebar rail. */
  readonly compact?: boolean;
}) {
  useUiTranslation();
  const trigger = useRef<HTMLButtonElement>(null);
  const openingDialog = useRef(false);
  return (
    <>
      {/* Creation opens a modal dialog; the menu must not retain a second pointer lock. */}
      <DropdownMenu modal={false} onOpenChange={open => { if (open) openingDialog.current = false; }}>
        <DropdownMenuTrigger asChild>
          {compact ? (
            <button ref={trigger} data-icon-button=""
              data-tour="create-agent"
              type="button"
              aria-label={translateUi("Create new agent")}
              title={translateUi("Create new agent")}
              className={RAIL_BUTTON}
            >
              <Plus aria-hidden="true" className="h-4 w-4" />
            </button>
          ) : (
            /* The + at the end of the AGENTS label. */
            <button
              ref={trigger}
              type="button"
              // The dialogs are rendered by this sidebar; closing the mobile
              // drawer would unmount them.
              data-keep-drawer-open=""
              data-tour="create-agent"
              data-icon-button=""
              aria-label={translateUi("Create new agent")}
              title={translateUi("Create new agent")}
              className="-my-1 ml-auto grid h-[22px] w-[22px] shrink-0 place-items-center rounded-[7px] text-faint normal-case tracking-normal transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay hover:text-foreground active:scale-[0.97] data-[state=open]:bg-overlay data-[state=open]:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
            >
              <Plus aria-hidden="true" className="size-3.5" strokeWidth={1.75} />
            </button>
          )}
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" side={compact ? "right" : undefined} className="min-w-[200px]" onCloseAutoFocus={event => { if (openingDialog.current) event.preventDefault(); }}>
          <DropdownMenuItem onSelect={() => { openingDialog.current = true; agents.onNewAgent("personal", trigger.current); }}>
            <User aria-hidden="true" />{translateUi("Personal agent")}</DropdownMenuItem>
          {agents.canCreateOrgAgent ? (
            <DropdownMenuItem onSelect={() => { openingDialog.current = true; agents.onNewAgent("org", trigger.current); }}>
              <Building2 aria-hidden="true" />{translateUi("Organization agent")}</DropdownMenuItem>
          ) : null}
          {onNewCrew ? (
            <DropdownMenuItem onSelect={() => { openingDialog.current = true; onNewCrew(trigger.current); }}>
              <Users aria-hidden="true" />{translateUi("Crew")}</DropdownMenuItem>
          ) : null}
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
}

function GroupsSection({ model }: { readonly model: SidebarGroups }) {
  useUiTranslation();
  const sections = crewOwnerSections(model.groups);
  // Crew creation remains available in the create menu and on the home page.
  if (!sections.length) return null;
  return (
    <div className="flex flex-col">
      {sections.map((section) => {
        const label = crewSectionTitle(section);
        return (
          <section key={section.id} aria-label={label}>
            <GroupLabel>{label}</GroupLabel>
            {section.crews.map((group) => {
              const working = group.working_agent_ids.length;
              const selected = group.id === model.selectedGroupId;
              const unread = !group.collaboration && (model.unreadGroupIds?.has(group.id) ?? false);
              return (
                <button
                  key={group.id}
                  type="button"
                  onClick={() => model.onSelectGroup(group.id)}
                  aria-current={selected ? "page" : undefined}
                  aria-label={translateUi("{{value1}}, group with {{value2}}{{value3}}", { value1: group.name, value2: group.members
                    .map((member) => agentTitle(member))
                    .join(", "), value3: `${working ? translateUi(", {{value}} working", { value: working }) : ""}${unread ? translateUi(", unread") : ""}` })}
                  className={cn("group", NAV_ROW, selected ? NAV_ROW_ON : NAV_ROW_OFF)}
                >
                  <AgentAvatarStack agents={group.members} size="xs" max={3} ring="ring-background" />
                  <span className="min-w-0 flex-1 truncate">{group.name}</span>
                  {unread ? (
                    <span aria-hidden="true" data-unread-marker="" className="h-1.5 w-1.5 shrink-0 rounded-full bg-primary" />
                  ) : null}
                  <GroupUnread group={group} />
                  {working ? (
                    <span
                      aria-hidden="true"
                      className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-success"
                    />
                  ) : null}
                </button>
              );
            })}
          </section>
        );
      })}
    </div>
  );
}

const workspacesDestination = {
  view: "workspaces",
  to: "/assistant/workspaces",
  get label() { return translateUi("Workspaces"); },
  icon: WorkspacesGlyph,
} as const;

const learnDestination = {
  view: "learn",
  to: "/assistant/learn",
  get label() { return translateUi("Learn"); },
  icon: BookOpen,
} as const;

export function AssistantSidebar({
  conversations,
  activeConversationId,
  activeView = "chat",
  deletingId,
  notice,
  onNewChat,
  onSelect,
  onDelete,
  onRename,
  agents,
  groups,
}: {
  readonly conversations: readonly Conversation[];
  readonly activeConversationId: string | undefined;
  readonly activeView?:
    | "chat"
    | "learn"
    | "plugins"
    | "approvals"
    | "automations"
    | "machines"
    | "workspaces"
    | "sandboxes";
  readonly deletingId?: string;
  readonly notice?: string;
  readonly onNewChat?: () => void;
  readonly onSelect: (conversationId: string) => void;
  readonly onDelete: (conversationId: string) => void | Promise<void>;
  readonly onRename?: (conversationId: string, title: string) => Promise<void>;
  /** NyxBot agents and the selected agent's threads (NyxAgent engine). */
  readonly agents?: SidebarAgents;
  /** NyxBot group chats (NyxAgent engine). */
  readonly groups?: SidebarGroups;
}) {
  useUiTranslation();
  const { current: accountPanel } = useAccountPanel();
  const rail = useContext(SidebarRailContext);
  const user = useAuthStore((state) => state.user);
  const pinnedIds = usePinnedConversationIds();
  const pinError = useAssistantPinsStore((state) =>
    state.ownerUserId === user?.id ? state.error : null,
  );
  const counts = useAssistantWorkspaceCounts();
  const workspacePreview = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_PREVIEW);
  const workspaces = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const pluginsActive = activeView === "plugins";
  const approvalsActive = activeView === "approvals";
  const nyxbotAgent = agents?.agents.find((agent) => agent.kind === "nyxbot");
  const [deleteTarget, setDeleteTarget] = useState<Conversation | undefined>();
  const [renameTarget, setRenameTarget] = useState<Conversation | undefined>();
  const [threadPreviewVersion, setThreadPreviewVersion] = useState(0);
  const sidebarRoot = useRef<HTMLDivElement>(null);
  const mobileThreads = Boolean(agents?.mobileThreadList);
  const mobileWorkspace = Boolean(agents?.onBackToWorkspace);
  const previousMobileThreads = useRef(mobileThreads);
  useLayoutEffect(() => {
    const returning = previousMobileThreads.current && !mobileThreads;
    previousMobileThreads.current = mobileThreads;
    if (returning && mobileWorkspace && agents?.selectedAgentId) {
      sidebarRoot.current?.querySelector<HTMLElement>(`[data-agent-id="${CSS.escape(agents.selectedAgentId)}"]`)?.focus({ preventScroll: true });
    }
  }, [mobileThreads, mobileWorkspace, agents?.selectedAgentId]);
  const [deletePendingIds, setDeletePendingIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  );

  // One dialog for the whole list rather than one per row. A rejected delete
  // has already been said out loud by the caller, so the dialog stays open
  // and the action remains retryable; a resolved one closes it (the row is
  // gone from the list by then anyway).
  //
  // Dismissal stays available at all times -- `apiClient` has no timeout, so
  // holding the dialog shut around a hung request would trap the user -- so a
  // request can outlive the dialog that started it, and several can be in
  // flight against different chats at once. Hence a set of pending ids rather
  // than one marker (a scalar would forget chat A the moment B was submitted,
  // and let A be submitted twice), and hence every read and write below keyed
  // on the id captured at submit rather than on whatever is open now.
  async function confirmDelete() {
    const target = deleteTarget;
    if (!target || deletePendingIds.has(target.id)) return;
    setDeletePendingIds((current) => new Set(current).add(target.id));
    try {
      await onDelete(target.id);
      setDeleteTarget((current) =>
        current?.id === target.id ? undefined : current,
      );
    } catch {
      /* keep the dialog open so Delete can be pressed again */
    } finally {
      setDeletePendingIds((current) => {
        const next = new Set(current);
        next.delete(target.id);
        return next;
      });
    }
  }

  function renderRow(conversation: Conversation, showDetails = false) {
    if (renameTarget?.id === conversation.id && onRename) {
      return <RenameChatInline key={conversation.id} conversation={conversation}
        onClose={() => setRenameTarget(undefined)} onRename={onRename} />;
    }
    return (
      <ConversationRow
        key={conversation.id}
        conversation={conversation}
        active={conversation.id === activeConversationId}
        ownerUserId={user?.id ?? null}
        showDetails={showDetails}
        pinned={pinnedIds.has(conversation.id)}
        onTogglePin={user ? () => useAssistantPinsStore.getState().toggle(user.id, conversation.id) : undefined}
        onSelect={() => onSelect(conversation.id)}
        onRequestDelete={() => setDeleteTarget(conversation)}
        onRequestRename={onRename && isNyxAgentConversationId(conversation.id)
          ? () => setRenameTarget(conversation)
          : undefined}
        unread={agents?.unreadThreadIds?.has(conversation.id) ?? false}
      />
    );
  }

  if (rail) {
    return (
      <SidebarRail
        conversations={conversations}
        onNewChat={onNewChat}
        agents={agents}
        groups={groups}
        activeView={activeView}
        activeConversationId={activeConversationId}
        pendingApprovals={counts.data?.pendingApprovals ?? 0}
        accountOpen={Boolean(accountPanel.panel)}
        onSelect={onSelect}
      />
    );
  }

  return (
    <div ref={sidebarRoot} className="flex h-full min-h-0 flex-col bg-sidebar">
      {agents?.mobileThreadList ? <AssistantThreadList model={agents} activeThreadId={activeConversationId}
        renderThread={(thread) => renderRow(thread, true)} notice={pinError ? <p role="alert" className="px-2 py-1 type-secondary text-destructive">
          {pinError === "load" ? translateUi("Could not load pinned chats in this browser. Try reloading the page.")
            : translateUi("Could not save pinned chats in this browser. Please try again.")}
        </p> : notice ? <p role="status" className="px-2 py-1 type-secondary text-text-tertiary">{notice}</p> : undefined} /> : <>
      {/* One scroll area for the whole column; the account button stays put. */}
      {/* Always a visible scrollbar, so the column reads as scrollable. */}
      <div data-scroll-fade="" className="min-h-0 flex-1 overflow-y-scroll overscroll-contain px-2.5">
      {/* NyxAgent mode: "New chat" starts a thread with NyxBot. */}
      {agents ? (
        nyxbotAgent && nyxbotAgent.status !== "destroyed" && nyxbotAgent.can_use !== false ? (
          <button
            type="button"
            onClick={() => agents.onNewThread(nyxbotAgent.id)}
            className="assistant-ui mb-2.5 flex h-10 w-full items-center gap-2.5 rounded-[12px] border border-quiet-edge bg-quiet px-[9px] text-left type-row-title text-foreground shadow-quiet transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-quiet-hover active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep dark:backdrop-blur-[12px] dark:backdrop-saturate-[1.4]"
          >
            {translateUi("New chat")}
          </button>
        ) : <div className="pt-1" />
      ) : onNewChat ? (
        <div className="pb-2.5">
          {/* No loading state: "New chat" is navigation only — it issues no
              requests. The conversation is allocated lazily by the first send. */}
          <Button
            type="button"
            variant="primary"
            className="w-full"
            onClick={onNewChat}
          >
            <Plus />{translateUi("New chat")}</Button>
        </div>
      ) : null}

      <GroupLabel>{translateUi("Workspace")}</GroupLabel>
      <div className="flex flex-col">
        {agents?.onHome ? (
          <button
            type="button"
            onClick={() => {
              setThreadPreviewVersion((value) => value + 1);
              agents.onHome?.();
            }}
            aria-current={agents.homeActive ? "page" : undefined}
            className={cn(NAV_ROW, agents.homeActive ? NAV_ROW_ON : NAV_ROW_OFF)}
          >
            <HomeGlyph className={NAV_ICON(Boolean(agents.homeActive))} />
            <span className="truncate">{translateUi("Home")}</span>
          </button>
        ) : (
          <Link
            to="/assistant"
            className={cn(NAV_ROW, NAV_ROW_OFF)}
          >
            <HomeGlyph className={NAV_ICON(false)} />{translateUi("Home")}</Link>
        )}
        {(
          [
            learnDestination,
            {
              view: "automations",
              to: "/assistant/automations",
              get label() { return translateUi("Automations"); },
              icon: AutomationsGlyph,
            },
            {
              view: "machines",
              to: "/assistant/machines",
              get label() { return translateUi("Machines"); },
              icon: MachinesGlyph,
            },
            ...(workspaces ? [workspacesDestination] : []),
          ] as const
        ).map((item) => (
          <Link
            key={item.view}
            to={item.to}
            {...workspaceLinkEvents(item.view)}
            data-tour={item.view}
            aria-current={activeView === item.view ? "page" : undefined}
            className={cn(NAV_ROW, activeView === item.view ? NAV_ROW_ON : NAV_ROW_OFF)}
          >
            <item.icon className={NAV_ICON(activeView === item.view)} />
            <span className="truncate">{item.label}</span>
          </Link>
        ))}
        <Link
          to="/assistant/plugins"
          {...workspaceLinkEvents("plugins")}
          aria-current={pluginsActive ? "page" : undefined}
          className={cn(NAV_ROW, pluginsActive ? NAV_ROW_ON : NAV_ROW_OFF)}
        >
          <PluginsGlyph className={NAV_ICON(pluginsActive)} />
          <span className="truncate">{translateUi("Plugins")}</span>
        </Link>
        {workspacePreview ? (
          <ComingSoonItem
            icon={FileText}
            label={translateUi("Artifacts")}
            trailing={
              <span className="font-mono text-12 text-text-tertiary">
                {counts.data?.artifacts ?? 0}
              </span>
            }
          />
        ) : null}
        <Link
          to="/assistant/approvals"
          {...workspaceLinkEvents("approvals")}
          data-tour="approvals"
          aria-current={approvalsActive ? "page" : undefined}
          className={cn(NAV_ROW, approvalsActive ? NAV_ROW_ON : NAV_ROW_OFF)}
        >
          <ApprovalsGlyph className={NAV_ICON(approvalsActive)} />
          <span className="min-w-0 flex-1 truncate">{translateUi("Approvals")}</span>
          {(counts.data?.pendingApprovals ?? 0) > 0 && (
            <span className="grid h-5 min-w-5 place-items-center rounded-full bg-quiet px-1.5 type-assistant-count text-ask dark:bg-line">
              {counts.data?.pendingApprovals}{counts.data?.morePending ? "+" : ""}
            </span>
          )}
        </Link>
        {workspacePreview ? (
          <ComingSoonItem icon={Activity} label={translateUi("Activity")} />
        ) : null}
      </div>

      {notice ? (
        <p
          role="status"
          className="mx-2 mb-2 rounded-md border border-border bg-overlay px-2.5 py-2 text-12 text-muted-foreground"
        >
          {notice}
        </p>
      ) : null}
      <nav aria-label={translateUi("Agents and conversations")} className="@container pb-3">
        {pinError ? (
          <p role="alert" className="px-2 py-1 type-secondary text-destructive">
            {pinError === "load"
              ? translateUi("Could not load pinned chats in this browser. Try reloading the page.")
              : translateUi("Could not save pinned chats in this browser. Please try again.")}
          </p>
        ) : null}
        {agents ? (
          <>
            <AgentsSection
              createMenu={<CreateAgentMenu agents={agents} onNewCrew={groups?.onNewGroup} />}
              key={user?.id}
              resetVersion={threadPreviewVersion}
              model={agents}
              activeThreadId={activeConversationId}
              renderThread={renderRow}
              threadColumnEnabled={activeView === "chat"}
            />
          </>
        ) : null}
        {groups ? <GroupsSection model={groups} /> : null}
        {/* The earlier engines' chats; NyxAgent mode lists threads under agents. */}
        {!agents ? (
          <>
            <GroupLabel>{translateUi("Chats")}</GroupLabel>
            <div className="flex flex-col">{pinnedConversationsFirst(conversations, pinnedIds).map((thread) => renderRow(thread))}</div>
          </>
        ) : null}
      </nav>
      </div>

      <div className="mx-2.5 mt-1.5 shrink-0 border-t border-line pt-1.5 pb-0.5">
        <AssistantAccountMenu align="start" side="top">
          <button
            type="button"
            aria-label={translateUi("Account menu")}
            data-keep-drawer-open=""
            data-assistant-account-fallback="menu"
            className={cn(
              "assistant-ui flex w-full min-w-0 items-center gap-2.5 rounded-[10px] px-2.5 py-1 text-left transition-colors hover:bg-overlay focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep",
              Boolean(accountPanel.panel) && "bg-overlay-strong",
            )}
          >
            <div aria-hidden="true" className="grid h-8 w-8 shrink-0 place-items-center rounded-[10px] bg-lilac type-avatar-initials-large text-[#17171A]">
              {accountInitials(user?.display_name, user?.email) || <User className="h-3.5 w-3.5" />}
            </div>
            <div className="shell-user-copy">
              <p className="truncate type-account-name text-foreground">
                {user?.display_name ?? translateUi("User")}
              </p>
              <p className="truncate type-secondary tracking-[0.01em] text-faint">
                {user?.email ?? ""}
              </p>
            </div>
            <ChevronsUpDown aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-text-tertiary" />
          </button>
        </AssistantAccountMenu>
      </div>

      </>}
      <Dialog
        open={deleteTarget !== undefined}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(undefined);
        }}
      >
        <DialogContent className="md:max-w-md">
          <DialogHeader>
            <DialogTitle>{translateUi("Delete chat?")}</DialogTitle>
            <DialogDescription>
              {deleteTarget?.active_turn
                ? translateUi("The running reply will stop. “{{value1}}” and its history are removed permanently.", { value1: deleteTarget.title })
                : translateUi("“{{value1}}” and its history are removed permanently.", { value1: deleteTarget?.title })}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              onClick={() => setDeleteTarget(undefined)}
            >{translateUi("Cancel")}</Button>
            <Button
              type="button"
              variant="destructive"
              isLoading={
                deleteTarget !== undefined &&
                (deletePendingIds.has(deleteTarget.id) ||
                  deleteTarget.id === deletingId)
              }
              onClick={() => void confirmDelete()}
            >{translateUi("Delete")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function RenameChatInline({
  conversation,
  onClose,
  onRename,
}: {
  readonly conversation: Conversation;
  readonly onClose: () => void;
  readonly onRename: (id: string, title: string) => Promise<void>;
}) {
  useUiTranslation();
  const form = useAppForm({
    resolver: zodResolver(nyxAgentTitleSchema),
    defaultValues: { title: conversation.title },
  });
  const [error, setError] = useState<string>();
  return (
        <form data-keep-drawer-open="" className="space-y-2 rounded-lg border border-hairline p-2" aria-label={translateUi("Rename chat")} onKeyDown={(event) => { if (event.key === "Escape") onClose(); }} onSubmit={form.handleSubmit(async ({ title }) => {
          try {
            await onRename(conversation.id, title);
            onClose();
          } catch {
            setError(translateUi("Could not rename this chat. Try again."));
          }
        })}>
          <Label htmlFor="chat-title">{translateUi("Title")}</Label>
          <Input autoFocus id="chat-title" maxLength={200} {...form.register("title")} />
          {error ? (
            <p role="alert" className="mt-2 text-14 text-destructive">
              {translateUi(error)}
            </p>
          ) : null}
          <div className="flex justify-end gap-1">
            <Button type="button" variant="ghost" onClick={onClose}>{translateUi("Cancel")}</Button>
            <Button
              type="submit"
              variant="primary"
              isLoading={form.formState.isSubmitting}
              disabled={!form.formState.isDirty || !form.watch("title").trim()}
            >{translateUi("Save")}</Button>
          </div>
        </form>
  );
}

const RAIL_BUTTON =
  "ui-icon-button relative inline-flex shrink-0 items-center justify-center rounded-lg text-text-tertiary transition-colors hover:bg-overlay hover:text-foreground focus-visible:outline-solid focus-visible:outline-2 focus-visible:outline-input-focus data-[state=open]:bg-overlay data-[state=open]:text-foreground";

/** One owner's agents or crews on the rail; a rule separates it from the owner above. */
const RAIL_SECTION = "shell-nav-stack mt-2 shrink-0 items-center";
const RAIL_SECTION_RULE = "border-t border-line pt-2";

/** One rail icon with its name in a tooltip. */
function RailItem({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  useUiTranslation();
  return (
    <Tooltip>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      <TooltipContent side="right">{label}</TooltipContent>
    </Tooltip>
  );
}

/**
 * The hidden sidebar: Workspace destinations as icons, then every agent as
 * an avatar (click lists its chats) and every crew, with the account last.
 */
function SidebarRail({
  conversations,
  onNewChat,
  agents,
  groups,
  activeView,
  activeConversationId,
  pendingApprovals,
  accountOpen,
  onSelect,
}: {
  readonly conversations: readonly Conversation[];
  readonly onNewChat?: () => void;
  readonly agents?: SidebarAgents;
  readonly groups?: SidebarGroups;
  readonly activeView: "chat" | "learn" | "plugins" | "approvals" | "automations" | "machines" | "workspaces" | "sandboxes";
  readonly activeConversationId: string | undefined;
  readonly pendingApprovals: number;
  readonly accountOpen: boolean;
  readonly onSelect: (conversationId: string) => void;
}) {
  useUiTranslation();
  const homeActive = agents ? Boolean(agents.homeActive) : false;
  const iconClass = (active: boolean) => cn("h-4 w-4", active && "text-nyx-secondary-400");
  const linkClass = (active: boolean) => cn(RAIL_BUTTON, active && "bg-overlay-strong text-foreground");
  const workspaces = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const destinations = [
    learnDestination,
    { view: "automations", to: "/assistant/automations", get label() { return translateUi("Automations"); }, icon: AutomationsGlyph },
    { view: "machines", to: "/assistant/machines", get label() { return translateUi("Machines"); }, icon: MachinesGlyph },
    ...(workspaces ? [workspacesDestination] : []),
    { view: "plugins", to: "/assistant/plugins", label: translateUi("Plugins"), icon: PluginsGlyph },
  ] as const;
  const agentSections = agentOwnerSections((agents?.agents ?? []).filter((agent) => agent.status !== "destroyed"));
  const crewSections = crewOwnerSections(groups?.groups ?? []);
  return (
    <TooltipProvider delayDuration={200}>
      <div className="flex h-full min-h-0 flex-col items-center bg-sidebar">
        <nav
          aria-label={translateUi("Workspace and agents")}
          className="shell-nav-stack min-h-0 w-full flex-1 items-center overflow-y-auto overscroll-contain py-1 [scrollbar-width:none]"
        >
          <RailItem label={translateUi("Home")}>
            {agents?.onHome ? (
              <button type="button" aria-label={translateUi("Home")} aria-current={homeActive ? "page" : undefined} onClick={agents.onHome} className={linkClass(homeActive)}>
                <HomeGlyph className={iconClass(homeActive)} />
              </button>
            ) : (
              <Link to="/assistant" aria-label={translateUi("Home")} className={linkClass(false)}>
                <HomeGlyph className="h-4 w-4" />
              </Link>
            )}
          </RailItem>
          {destinations.map((item) => (
            <RailItem key={item.view} label={item.label}>
              <Link
                to={item.to}
                {...workspaceLinkEvents(item.view)}
                data-tour={item.view}
                aria-label={item.label}
                aria-current={activeView === item.view ? "page" : undefined}
                className={linkClass(activeView === item.view)}
              >
                <item.icon className={iconClass(activeView === item.view)} />
              </Link>
            </RailItem>
          ))}
          <RailItem label={pendingApprovals ? translateUi("Approvals ({{value1}} waiting)", { value1: String(pendingApprovals) }) : translateUi("Approvals")}>
            <Link
              to="/assistant/approvals"
              {...workspaceLinkEvents("approvals")}
              data-tour="approvals"
              aria-label={pendingApprovals ? translateUi("Approvals, {{value1}} waiting", { value1: String(pendingApprovals) }) : translateUi("Approvals")}
              aria-current={activeView === "approvals" ? "page" : undefined}
              className={linkClass(activeView === "approvals")}
            >
              <ApprovalsGlyph className={iconClass(activeView === "approvals")} />
              {pendingApprovals ? (
                <span aria-hidden="true" className="absolute top-1.5 right-1.5 h-1.5 w-1.5 rounded-full bg-warning" />
              ) : null}
            </Link>
          </RailItem>
          {agents ? <CreateAgentMenu agents={agents} onNewCrew={groups?.onNewGroup} compact /> : null}
          {agents ? <AgentsLoadState model={agents} compact /> : null}
          {!agents && onNewChat ? (
            <>
              <RailItem label={translateUi("New chat")}>
                <button data-icon-button="" type="button" aria-label={translateUi("New chat")} onClick={onNewChat} className={RAIL_BUTTON}><Plus className="h-4 w-4" /></button>
              </RailItem>
              <LegacyRailChats conversations={conversations} activeConversationId={activeConversationId} onSelect={onSelect} />
            </>
          ) : null}
          {agents ? agentSections.map((section, index) => (
            <div key={section.id} role="group" aria-label={agentSectionTitle(section)} className={cn(RAIL_SECTION, index > 0 && RAIL_SECTION_RULE)}>
              {section.agents.map((agent) => (
                <RailAgent
                  key={agent.id}
                  agent={agent}
                  model={agents}
                  activeConversationId={activeConversationId}
                  onSelect={onSelect}
                />
              ))}
            </div>
          )) : null}
          {groups ? crewSections.map((section, index) => (
            <div key={section.id} role="group" aria-label={crewSectionTitle(section)} className={cn(RAIL_SECTION, index > 0 && RAIL_SECTION_RULE)}>
              {section.crews.map((group) => {
                const selected = group.id === groups.selectedGroupId;
                const unread = !group.collaboration && (groups.unreadGroupIds?.has(group.id) ?? false);
                return (
                  <RailItem key={group.id} label={group.name}>
                    <button
                      type="button"
                      aria-label={translateUi("{{value1}}, group{{status}}", { value1: group.name, status: unread ? translateUi(", unread") : "" })}
                      aria-current={selected ? "page" : undefined}
                      onClick={() => groups.onSelectGroup(group.id)}
                      className={linkClass(selected)}
                    >
                      <AgentAvatarStack agents={group.members} size="xs" max={2} ring="ring-sidebar" />
                      {unread ? (
                        <span aria-hidden="true" data-unread-marker="" className="absolute top-0.5 right-0.5 h-1.5 w-1.5 rounded-full bg-primary" />
                      ) : null}
                      <GroupUnread group={group} compact />
                    </button>
                  </RailItem>
                );
              })}
            </div>
          )) : null}
        </nav>
        <div className="shrink-0 py-2">
          <AssistantAccountMenu align="start" side="top">
            <button data-icon-button=""
              type="button"
              aria-label={translateUi("Account menu")}
              data-assistant-account-fallback="menu"
              className={cn(
                "flex items-center justify-center rounded-lg border border-hairline bg-overlay-strong text-text-tertiary transition-colors hover:text-foreground",
                accountOpen && "text-foreground",
              )}
            >
              <User aria-hidden="true" className="h-3.5 w-3.5" />
            </button>
          </AssistantAccountMenu>
        </div>
      </div>
    </TooltipProvider>
  );
}

function LegacyRailChats({ conversations, activeConversationId, onSelect }: {
  readonly conversations: readonly Conversation[];
  readonly activeConversationId: string | undefined;
  readonly onSelect: (conversationId: string) => void;
}) {
  useUiTranslation();
  const pinnedIds = usePinnedConversationIds();
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button data-icon-button="" type="button" aria-label={translateUi("Previous chats")} title={translateUi("Previous chats")} className={RAIL_BUTTON}><MessageSquare className="h-4 w-4" /></button>
      </PopoverTrigger>
      <PopoverContent side="right" align="start" className="w-72 p-2">
        <p className="px-2 py-1 type-row-title">{translateUi("Previous chats")}</p>
        <ul aria-label={translateUi("Previous chats")} className="max-h-80 shell-nav-stack overflow-y-auto">
          {pinnedConversationsFirst(conversations, pinnedIds).map((chat) => (
            <li key={chat.id}>
              <button type="button" aria-label={chat.title} aria-current={chat.id === activeConversationId ? "page" : undefined} onClick={() => { setOpen(false); onSelect(chat.id); }} className="flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-left text-14 text-muted-foreground hover:bg-overlay hover:text-foreground">
                {pinnedIds.has(chat.id) ? <PinnedChatMarker /> : null}
                <span className="min-w-0 truncate">{chat.title}</span>
              </button>
            </li>
          ))}
        </ul>
        {!conversations.length ? <p className="px-2 py-1.5 text-13 text-text-tertiary">{translateUi("No chats yet.")}</p> : null}
      </PopoverContent>
    </Popover>
  );
}

/** Threads shown in an agent's hover card before "All chats". */
const RAIL_THREADS = 8;

/** An agent on the rail: a click lists its chats, with "All chats" to open the agent. */
function RailAgent({
  agent,
  model,
  activeConversationId,
  onSelect,
}: {
  readonly agent: AssistantAgent;
  readonly model: SidebarAgents;
  readonly activeConversationId: string | undefined;
  readonly onSelect: (conversationId: string) => void;
}) {
  useUiTranslation();
  const activity = useAgentAvatarsEnabled()
    ? (model.activityMood ?? rosterMoodFor)(agent)
    : undefined;
  const [open, setOpen] = useState(false);
  const selected = agent.id === model.selectedAgentId;
  if (agent.can_use === false) return (
    <button type="button" className={RAIL_BUTTON} aria-label={agentAccessibleName(agent)}
      onClick={() => {
        if (agent.owner_kind === "org" && agent.can_govern) model.onSelectAgent(agent.id);
        else model.onAgentDetails?.(agent.id);
      }}><AgentAvatar agent={agent} /></button>
  );
  return (
    // Its chats open on click, never on a passing pointer; "All chats"
    // inside opens the agent itself.
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={agentAccessibleName(agent, activity)}
          aria-current={selected ? "true" : undefined}
          className={cn(RAIL_BUTTON, selected && "bg-overlay-strong")}
        >
          <AgentAvatar agent={agent} size="md" mood={activity} />
          {agent.status === "running" && activity === undefined ? (
            <span aria-hidden="true" className="absolute right-1 bottom-1 h-1.5 w-1.5 rounded-full bg-success motion-safe:animate-pulse" />
          ) : null}
        </button>
      </PopoverTrigger>
      <PopoverContent
        side="right"
        align="start"
        sideOffset={8}
        className="w-64 p-2"
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => event.preventDefault()}
      >
        {open ? (
          <RailAgentChats
            agent={agent}
            activity={activity}
            model={model}
            activeConversationId={activeConversationId}
            onPick={(conversationId) => {
              setOpen(false);
              onSelect(conversationId);
            }}
            onNewChat={() => {
              setOpen(false);
              model.onNewThread(agent.id);
            }}
            onAll={() => {
              setOpen(false);
              model.onSelectAgent(agent.id);
            }}
          />
        ) : null}
      </PopoverContent>
    </Popover>
  );
}

function RailAgentChats({
  agent,
  activity,
  model,
  activeConversationId,
  onPick,
  onNewChat,
  onAll,
}: {
  readonly agent: AssistantAgent;
  readonly activity?: AgentRosterMood;
  readonly model: SidebarAgents;
  readonly activeConversationId: string | undefined;
  readonly onPick: (conversationId: string) => void;
  readonly onNewChat: () => void;
  readonly onAll: () => void;
}) {
  useUiTranslation();
  const pinnedIds = usePinnedConversationIds();
  const userId = useAuthStore((state) => state.user?.id);
  const selected = agent.id === model.selectedAgentId;
  const channelDescriptionPrefix = useId();
  // The open agent's threads are already loaded; others load (and cache) on hover.
  const threads = useQuery({
    queryKey: nyxBotQueryKeys.threads(userId, agent.id),
    queryFn: () => nyxAgentTransport.list(agent.id),
    enabled: !selected && Boolean(userId),
  });
  // Preserve recent-list scope slots; a pin never moves a chat across bots.
  const sourceChats = selected ? model.threads : (threads.data ?? []);
  const scopes = new Map<string | null, Conversation[]>();
  const scopeOf = (chat: Conversation) => chat.channel
    ? chat.channel.channel_agent_id ?? `platform:${chat.channel.platform}`
    : null;
  for (const chat of sourceChats) {
    const key = scopeOf(chat);
    const scope = scopes.get(key) ?? [];
    scope.push(chat);
    scopes.set(key, scope);
  }
  const ordered = new Map([...scopes].map(([key, chats]) => [key, pinnedConversationsFirst(chats, pinnedIds)]));
  const offsets = new Map<string | null, number>();
  const chats = sourceChats.map((chat) => {
    const key = scopeOf(chat);
    const index = offsets.get(key) ?? 0;
    offsets.set(key, index + 1);
    return ordered.get(key)![index]!;
  });
  const loading = selected ? Boolean(model.threadsLoading) : threads.isPending;
  return (
    <div className="space-y-1 text-14">
      <div className="flex items-center gap-2 px-1 pb-1">
        <AgentAvatar agent={agent} size="sm" mood={activity} />
        <span className="min-w-0 flex-1 truncate font-medium text-foreground">{agentTitle(agent)}</span>
        <button
          type="button"
          onClick={onNewChat}
          className="flex shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 type-row-title text-text-tertiary transition-colors hover:bg-overlay hover:text-foreground"
        >
          <Plus aria-hidden="true" className="h-3 w-3" />{translateUi("New chat")}</button>
      </div>
      {chats.length ? <div className="px-2 pb-1"><ThreadChannelSummary threads={chats} /></div> : null}
      {loading && !chats.length ? (
        <p className="px-2 py-1.5 text-13 text-text-tertiary">{translateUi("Loading chats...")}</p>
      ) : !chats.length ? (
        <p className="px-2 py-1.5 text-13 text-text-tertiary">{translateUi("No chats yet.")}</p>
      ) : (
        <ul aria-label={translateUi("{{value1}} chats", { value1: agentTitle(agent) })} className="shell-nav-stack">
          {chats.slice(0, RAIL_THREADS).map((chat) => (
            <li key={chat.id}>
              <button
                type="button"
                onClick={() => onPick(chat.id)}
                aria-label={conversationDisplayTitle(chat) || translateUi("New conversation")}
                aria-describedby={conversationChannelPlatform(chat) ? `${channelDescriptionPrefix}-${chat.id}` : undefined}
                aria-current={chat.id === activeConversationId ? "page" : undefined}
                className={cn(
                  "flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-overlay hover:text-foreground",
                  chat.id === activeConversationId ? "bg-overlay-strong text-foreground" : "text-muted-foreground",
                )}
              >
                {pinnedIds.has(chat.id) ? <PinnedChatMarker /> : null}
                {chat.channel?.thread_id ? <MessagesSquare aria-hidden="true" className="h-3 w-3 shrink-0 text-text-tertiary" /> : null}
                <span className="min-w-0 flex-1 truncate">{conversationDisplayTitle(chat) || translateUi("New conversation")}</span>
                {conversationChannelPlatform(chat) ? (
                  <span id={`${channelDescriptionPrefix}-${chat.id}`} title={conversationChannelName(chat) ?? undefined}
                    className="inline-flex shrink-0 items-center whitespace-nowrap text-text-tertiary">
                    <ChannelPlatformGlyph platform={conversationChannelPlatform(chat)!} className="size-3.5 shrink-0" />
                    <span className="sr-only">{conversationChannelName(chat)}</span>
                  </span>
                ) : null}
              </button>
            </li>
          ))}
        </ul>
      )}
      {chats.length > RAIL_THREADS ? (
        <button
          type="button"
          onClick={onAll}
          className="w-full rounded-md px-2 py-1.5 text-left type-row-title text-text-tertiary transition-colors hover:bg-overlay hover:text-foreground"
        >{translateUi("All chats (")}{chats.length})
        </button>
      ) : null}
    </div>
  );
}
function GroupUnread({ group, compact = false }: {
  readonly group: AssistantGroup;
  readonly compact?: boolean;
}) {
  useUiTranslation();
  const unread = group.collaboration?.unread_count ?? 0;
  const mentions = group.collaboration?.mention_count ?? 0;
  return (
    <>
      {unread > 0 ? (
        <span
          aria-label={translateUi("Unread messages")}
          className={cn("h-1.5 w-1.5 shrink-0 rounded-full bg-primary", compact && "absolute top-0.5 right-0.5")}
        />
      ) : null}
      {mentions > 0 ? (
        <span
          aria-label={translateUi("{{value1}} mentions", { value1: mentions })}
          className={cn("rounded-full bg-primary/10 px-1.5 type-group-label text-primary", compact && "absolute -bottom-0.5 right-0 bg-primary px-1 text-primary-foreground")}
        >
          @{mentions > 99 ? "99+" : mentions}
        </span>
      ) : null}
    </>
  );
}
