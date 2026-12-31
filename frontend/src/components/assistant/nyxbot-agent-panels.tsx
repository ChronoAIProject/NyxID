import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { ThreadTitle } from "./thread-title";
import { useContext, type ComponentProps, type ReactNode } from "react";
import { MotionConfig, motion } from "motion/react";
import { ChatHeaderAnimateContext, ChatHeaderCompactContext } from "./chat-header-context";
import { MessagesSquare, PanelRightOpen } from "lucide-react";
import { ChannelPlatformGlyph } from "@/components/shared/channel-platform-glyph";
import { channelSourceTitle } from "@/lib/assistant/channel-thread-presentation";
import type { Conversation } from "@/types/assistant";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { AssistantThreadsSlot } from "./assistant-thread-menu";
import { AssistantButton } from "./ui/button";
import type { AvatarConfig, AvatarMood } from "@/lib/assistant/agent-avatar-model";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import {
  AGENT_KIND_LABEL,
  channelPlatformName,
} from "@/lib/assistant/nyxbot-labels";
import { REFLOW } from "@/hooks/use-card-sequence";
import { cn, formatTimeDistance } from "@/lib/utils";
import type {
  AssistantAgentKind,
  AssistantAgentStatus,
  NyxAgentWaiting,
} from "@/schemas/assistant-nyxagent";

/** Running = working now; idle = alive, waiting; destroyed = read-only. */
export function AgentStatusDot({
  status,
  className,
}: {
  readonly status: AssistantAgentStatus;
  readonly className?: string;
}) {
  useUiTranslation();
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-block h-1.5 w-1.5 shrink-0 rounded-full",
        status === "running" && "animate-pulse bg-success",
        status === "idle" && "bg-muted-foreground",
        status === "destroyed" && "border border-text-tertiary bg-transparent",
        className,
      )}
    />
  );
}

/** NyxBot is the identity (accent); specialists are neutral. */
export function AgentKindBadge({ kind }: { readonly kind: AssistantAgentKind | "unknown" }) {
  useUiTranslation();
  return (
    <Badge variant={kind === "nyxbot" ? "accent" : "secondary"}>{kind === "unknown" ? translateUi("Agent") : AGENT_KIND_LABEL[kind]}</Badge>
  );
}

/** A thread that came from a chat app (Telegram, ...). */
export function ChannelBadge({ platform }: { readonly platform: string }) {
  useUiTranslation();
  return <Badge variant="secondary" className="shrink-0 gap-1.5 whitespace-nowrap">
    <ChannelPlatformGlyph platform={platform === "telegram-new" ? "telegram" : platform} className="size-3.5 shrink-0" />
    <span>{translateUi("via ")}{channelPlatformName(platform)}</span>
  </Badge>;
}

export function ThreadPanels({ children }: { readonly children: ReactNode }) {
  useUiTranslation();
  // The header row carries its own 18 px top padding.
  return (
    <div
      data-chat-thread-panels=""
      className="shrink-0 px-4 sm:px-6 md:px-10"
      style={{ width: "calc(100% - var(--assistant-content-inset, 0px))" }}
    >
      <div className="mx-auto w-full max-w-[var(--chat-content-width,758px)] space-y-2">{children}</div>
    </div>
  );
}

/**
 * A thread's header row. Once the transcript scrolls past it, the row glides
 * into a pill aligned with the header's right edge, above the conversation
 * index rail (`ChatContentLayout` decides when). A pill too narrow for one
 * line wraps after the name instead of cutting it. Wrap each child in
 * `HeaderItem` so it slides at its final size instead of stretching with the
 * row.
 */
export function HeaderBar({ children }: { readonly children: ReactNode }) {
  useUiTranslation();
  const compact = useContext(ChatHeaderCompactContext);
  const animate = useContext(ChatHeaderAnimateContext);
  return (
    <MotionConfig reducedMotion="user" transition={animate ? REFLOW : { duration: 0 }}>
      <motion.div
        layout
        layoutDependency={compact}
        role="group"
        aria-label={translateUi("Conversation controls")}
        data-chat-header-controls=""
        data-compact={compact}
        style={{ borderRadius: 12 }}
        className={cn(
          "flex flex-wrap",
          compact
            // 12px from the top and from the column's edge: level with the
            // machine card's top and mirroring its inset across the divider.
            ? "absolute top-3 right-3 z-35 max-w-[calc(100%-1.5rem)] items-center gap-x-2 gap-y-1 border border-hairline bg-background/95 px-2 py-1 shadow-sm backdrop-blur-sm"
            : "items-center gap-x-4 gap-y-3 pt-[18px] pb-3.5",
        )}
      >
        {children}
      </motion.div>
    </MotionConfig>
  );
}

export function HeaderItem(props: ComponentProps<typeof motion.div>) {
  useUiTranslation();
  const compact = useContext(ChatHeaderCompactContext);
  return <motion.div {...props} layout="position" layoutDependency={compact} />;
}

/**
 * Which agent this thread talks to. Threads of a destroyed specialist are
 * read-only; the banner says so and the page disables the composer.
 */
export function ThreadHeader({
  name,
  handle,
  kind,
  loading = false,
  agentId,
  avatar,
  mood,
  destroyed,
  channelPlatform,
  sourceChannel,
  onOpenDetails,
  threads = false,
  controls,
  title,
  displayTitle,
  titleKey,
  onRenameTitle,
}: {
  /** The thread's title, shown above the agent in the expanded header. */
  readonly title?: string;
  readonly displayTitle?: string;
  /** Resets an open rename when another thread is shown. */
  readonly titleKey?: string;
  /** Makes the title editable in place. */
  readonly onRenameTitle?: (title: string) => Promise<void>;
  /** The agent's display name (or handle). */
  readonly name: string;
  /** "@handle", shown when a display name hides it. */
  readonly handle?: string;
  readonly kind: AssistantAgentKind | "unknown";
  readonly loading?: boolean;
  /** Picks the specialist's avatar tint (or derived avatar). */
  readonly agentId?: string;
  /** The agent's chosen avatar, when it has one. */
  readonly avatar?: AvatarConfig | null;
  /** The live mood; decorative, the status notes keep carrying the state. */
  readonly mood?: AvatarMood;
  readonly destroyed: boolean;
  /** Set when the thread answers one of the user's channel bots. */
  readonly channelPlatform?: string | null;
  readonly sourceChannel?: Conversation["channel"];
  readonly onOpenDetails?: () => void;
  /** Holds the agent's Threads menu; off where the sidebar shows another agent. */
  readonly threads?: boolean;
  /** Additional thread controls. */
  readonly controls?: ReactNode;
}) {
  useUiTranslation();
  const compact = useContext(ChatHeaderCompactContext);
  const platform = channelPlatform ?? sourceChannel?.platform;
  const channelBadge = !loading && platform ? (
    <ChannelBadge platform={platform} />
  ) : null;
  const channelContext = sourceChannel && !sourceChannel.thread_id
    ? [...new Set([sourceChannel.bot_label?.trim(), channelSourceTitle(sourceChannel)].filter(Boolean))].join(" · ")
    : null;
  const detailsButton = onOpenDetails ? (
    compact ? (
      <Button
        size="icon"
        variant="ghost"
        aria-label={translateUi("Agent details")}
        title={translateUi("Agent details")}
        onClick={onOpenDetails}
      >
        <PanelRightOpen aria-hidden="true" />
        <span className="sr-only">{translateUi("Details")}</span>
      </Button>
    ) : (
      <AssistantButton
        variant="text"
        className="-mr-[9px]"
        aria-label={translateUi("Agent details")}
        title={translateUi("Agent details")}
        onClick={onOpenDetails}
      >
        <PanelRightOpen aria-hidden="true" />
        <span>{translateUi("Details")}</span>
      </AssistantButton>
    )
  ) : null;
  const avatarAgent = { id: agentId ?? name, name, kind, avatar };
  return (
    <div className="space-y-2">
      <HeaderBar>
        {compact ? (
          <>
            <HeaderItem className="shrink-0">
              {loading ? (
                <span aria-hidden="true" className="block h-5 w-5 rounded-full bg-overlay" />
              ) : (
                <AgentAvatar agent={avatarAgent} size="sm" mood={mood} animated />
              )}
            </HeaderItem>
            <HeaderItem className="min-w-0">
              <div className="flex min-w-0 items-center gap-2">
                <h2 className="truncate type-secondary-strong text-foreground">{name}</h2>
                {channelBadge}
              </div>
            </HeaderItem>
          </>
        ) : (
          // "Title first" (DESIGN.md "Chat heading"): the thread title is
          // the page heading, with one quiet line under it naming the agent.
          // The agent's name appears once.
          <HeaderItem className="min-w-0 flex-1 basis-64">
            {title ? (
              onRenameTitle ? (
                <ThreadTitle key={titleKey} title={title} displayTitle={displayTitle} onRename={onRenameTitle} heading />
              ) : (
                <h1 title={title} className="truncate type-assistant-chat-title text-foreground">{displayTitle ?? title}</h1>
              )
            ) : null}
            <div className={cn("flex min-w-0 flex-wrap items-center gap-1.5", title ? "mt-1 type-secondary text-faint" : "")}>
              {loading ? (
                <span aria-hidden="true" className={cn("block rounded-full bg-overlay", title ? "h-5 w-5" : "h-6 w-6")} />
              ) : (
                <AgentAvatar agent={avatarAgent} size={title ? "sm" : "md"} mood={mood} animated />
              )}
              {title ? <span>{translateUi("with")}</span> : null}
              <h2 className={cn("truncate", title ? "type-secondary text-muted-foreground" : "type-assistant-chat-title text-foreground")}>{name}</h2>
              {handle ? <span className="max-w-full type-secondary text-faint [overflow-wrap:anywhere]">{handle}</span> : null}
              {loading ? null : <AgentKindBadge kind={kind} />}
              {channelBadge}
            </div>
            {channelContext ? <p className="mt-0.5 max-w-full type-secondary text-faint [overflow-wrap:anywhere]">{channelContext}</p> : null}
          </HeaderItem>
        )}
        {/* Pushes the controls right while they fit beside the title; when
            they wrap to their own line they start at the left. */}
        {compact && (threads || controls || onOpenDetails) ? <div aria-hidden="true" className="min-w-0 flex-1 basis-0" /> : null}
        {threads || controls || onOpenDetails ? (
          <HeaderItem className={cn("flex flex-wrap items-center gap-1.5", !compact && "min-h-8")}>
            {threads ? <AssistantThreadsSlot /> : null}
            {controls}
            {detailsButton}
          </HeaderItem>
        ) : null}
      </HeaderBar>
      {sourceChannel?.thread_id && !compact ? (
        <div data-channel-thread-context="" className="flex items-start gap-2 rounded-lg border border-hairline px-3 py-2 type-secondary text-text-tertiary">
          <MessagesSquare aria-hidden="true" className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span>{translateUi("{{agent}}’s conversation for a thread in {{chat}} on {{platform}}.", {
            agent: name, chat: channelSourceTitle(sourceChannel), platform: channelPlatformName(sourceChannel.platform),
          })}</span>
        </div>
      ) : null}
      {destroyed ? (
        <p
          role="status"
          className="rounded-lg bg-overlay px-3 py-2 text-13 text-muted-foreground"
        >
          {name}{translateUi(" was destroyed. Its access is revoked and this thread is read-only.")}</p>
      ) : null}
    </div>
  );
}

/**
 * What the thread is waiting for outside the chat (a bot being created, a
 * service being connected, the owner verifying a chat app). The agent
 * continues by itself when it happens, so the user never has to say "done".
 */
export function WaitingNote({
  items,
  agentName,
}: {
  readonly items: readonly NyxAgentWaiting[];
  readonly agentName: string;
}) {
  useUiTranslation();
  if (!items.length) return null;
  return (
    <div
      role="status"
      aria-label={translateUi("Waiting")}
      className="space-y-1 rounded-lg border border-border px-3 py-2"
    >
      {items.map((item) => (
        <div key={`${item.kind}:${item.since}:${item.title}`}>
          <p className="flex items-center gap-2 text-14 text-foreground">
            <span
              aria-hidden="true"
              className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-success"
            />
            <span className="min-w-0 truncate">{item.title}</span>
            {item.expires_at ? (
              <span className="ml-auto shrink-0 text-13 text-text-tertiary">{translateUi("expires ")}{formatTimeDistance(item.expires_at)}
              </span>
            ) : null}
          </p>
          {item.detail ? (
            <p className="pl-3.5 text-13 text-muted-foreground">{item.detail}</p>
          ) : null}
        </div>
      ))}
      <p className="text-13 text-text-tertiary">
        {agentName}{translateUi(" continues here by itself when this happens; no need to reply.")}</p>
    </div>
  );
}

/** Wake-up items the agent will see at the start of this thread's next turn. */
export function PendingEventsNote({
  count,
  agentName,
}: {
  readonly count: number;
  readonly agentName: string;
}) {
  useUiTranslation();
  if (count <= 0) return null;
  return (
    <p role="status" className="px-1 text-13 text-text-tertiary">
      {count} {count === 1 ? translateUi("update") : translateUi("updates")}{translateUi(" waiting for ")}{agentName}{translateUi("'s next turn")}</p>
  );
}
