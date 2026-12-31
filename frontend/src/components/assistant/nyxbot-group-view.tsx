import { useUiTranslation } from "@/i18n/use-ui-translation";
import { groupMemberMood } from "@/lib/assistant/use-agent-mood";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { GroupAgentAccessRequest } from "./group-agent-access";
import { groupAgentUnavailableReason } from "@/lib/assistant/nyxbot-labels";
import { CollaborationSettings, CollaborationCards } from "./collaboration-group-controls";
import { collaborationApi, useCollaborationRead } from "@/hooks/use-collaboration-groups";
import { navigateWithBuildUpdate } from "@/lib/build-update-navigation";
import { AssistantErrorNotice } from "./assistant-error-notice";
import { assistantErrorSummary } from "@/lib/assistant/request-error";
import { MachineToolCard } from "./machine-tool-card";
import { useReplyFeedback } from "@/hooks/use-assistant-feedback";
import { ReplyFeedbackFollowUp, ReplyFeedbackVotes } from "./reply-feedback";
import {
  Fragment,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type UIEvent,
} from "react";
import { Link, useNavigate } from "@tanstack/react-router";
import { ListChecks, PanelRightOpen, Users, X } from "lucide-react";
import { toast } from "sonner";
import { AssistantShell } from "@/components/assistant/assistant-shell";
import { AssistantLinkModalHost } from "@/components/assistant/assistant-link-modals";
import { AssistantEngineSidebar } from "@/components/assistant/assistant-engine-sidebar";
import { UploadComposer } from "@/components/assistant/upload-composer";
import { ToolImage } from "@/components/assistant/blocks/tool-image";
import { TextBlock } from "@/components/assistant/blocks/text-block";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { HeaderBar, HeaderItem, ThreadPanels } from "@/components/assistant/nyxbot-agent-panels";
import { JumpToLatestButton } from "@/components/assistant/jump-to-latest-button";
import { JUMP_TO_LATEST_DISTANCE, glideToEnd, prefersReducedMotion } from "@/lib/assistant/jump-to-latest";
import { ChatHeaderCompactContext } from "./chat-header-context";
import { ChatHeaderMenu } from "./assistant-thread-menu";
import { CrewPanel, LeadTag } from "./nyxbot-crew-panel";
import { AssistantButton } from "./ui/button";
import { MessageCopyAction } from "./message-copy-action";
import { MessageTime } from "@/components/assistant/message-time";
import { AgentDetailsSheet } from "@/components/assistant/nyxbot-agent-details";
import { GroupDeadlineTasks } from "./group-deadline-tasks";
import { GroupTaskProposalCard } from "./group-task-proposal";
import { GroupSettingsDialog } from "@/components/assistant/nyxbot-group-forms";
import { AccessModeSwitcher } from "@/components/assistant/nyxbot-access-controls";
import { Button } from "@/components/ui/button";
import { UserMessageBubble } from "@/components/ui/user-message-bubble";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { useDecideApproval } from "@/hooks/use-approvals";
import { useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { useNyxBotGroupMessages } from "@/hooks/use-nyxbot-groups";
import { sanitizeAssistantMessageContent } from "@/lib/assistant/chat-content";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import {
  agentHandle,
  agentTitle,
  groupWithDisplayNames,
  withDisplayName,
  workingLabel,
} from "@/lib/assistant/nyxbot-labels";
import { groupMentionProjection, type InlineMention } from "@/lib/assistant/group-mentions";
import { peopleMentions, personAlias, type MentionPerson } from "@/lib/assistant/collaboration-mentions";
import { mentionSegments, mentionTokens } from "@/lib/assistant/nyxbot-mentions";
import { SharedConsentCards } from "./shared-agent-controls";
import {
  NO_RECIPIENT_EDITS,
  memberMention,
  mentionedIds,
  resolveRecipients,
  withAdded,
  withDraft,
  withRemoved,
  type RecipientSelection,
} from "@/lib/assistant/nyxbot-recipients";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";
import type {
  AssistantAgent,
  AssistantGroup,
  AssistantGroupMember,
  AssistantGroupMessage,
  AssistantGroupPendingAction,
} from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";

export const GROUP_COMPOSER_PLACEHOLDER =
  "Message the group — @mention an agent";
/** The crew composer's hint (DESIGN.md "Crew page"): "Message Shop crew. Type @ to ask one agent". */
export function groupComposerPlaceholder(name: string | undefined): string {
  return name
    ? translateUi("Message {{name}}. Type @ to ask one agent", { name })
    : translateUi(GROUP_COMPOSER_PLACEHOLDER);
}
export const COLLABORATION_COMPOSER_PLACEHOLDER =
  "Message the group — @mention a person or agent";

function WorkingDots() {
  useUiTranslation();
  return (
    <span aria-hidden="true" className="flex items-center gap-1">
      {[0, 120, 240].map((delay) => (
        <span
          key={delay}
          className="h-1.5 w-1.5 animate-pulse rounded-full bg-muted-foreground"
          style={{ animationDelay: `${String(delay)}ms` }}
        />
      ))}
    </span>
  );
}

function UserText({ text, names, mentions = [] }: {
  readonly text: string;
  readonly names: readonly string[];
  readonly mentions?: readonly InlineMention[];
}) {
  useUiTranslation();
  return <>{mentionSegments(text, [...names, ...mentions.map((m) => m.handle)]).map((segment, index) => {
    const mention = segment.mention ? mentions.find((m) => m.handle.toLowerCase() === segment.text.slice(1).toLowerCase()) : undefined;
    return mention
      ? <span key={index} data-group-mention title={`@${mention.handle}`} className="inline-block rounded-full border border-border bg-muted px-1.5 py-0.5 text-13">@{mention.label}</span>
      : segment.mention ? <span key={index} className="font-semibold">{segment.text}</span> : <Fragment key={index}>{segment.text}</Fragment>;
  })}</>;
}

function recipientLine(
  ids: readonly string[],
  members: readonly AssistantGroupMember[],
): string {
  return `to ${ids
    .map((id) => {
      const member = members.find((row) => row.id === id);
      return member ? agentTitle(member) : "a removed agent";
    })
    .join(", ")}`;
}

export function GroupMessageRow({
  groupId,
  message,
  names,
  members = [],
  participants = [],
  leadAgentId,
  onOpenAgent,
}: {
  readonly groupId: string;
  readonly message: AssistantGroupMessage;
  readonly names: readonly string[];
  readonly members?: readonly AssistantGroupMember[];
  readonly participants?: readonly MentionPerson[];
  /** The crew's lead; its replies carry a "Lead" tag. */
  readonly leadAgentId?: string | null;
  readonly onOpenAgent: (agentId: string) => void;
}) {
  useUiTranslation();
  const feedback = useReplyFeedback({
    scope: "group",
    parentId: groupId,
    messageId: message.id,
    initialVote: message.feedback?.vote,
    initialComment: message.feedback?.comment,
  });
  const projection = groupMentionProjection(message.text, members, participants);
  if (message.role === "notice") {
    return (
      <div className="min-w-0 px-8">
        <p
          role="note"
          aria-label={translateUi("Group notice")}
          className="text-center text-13 text-text-tertiary"
        >
          {/* Name the agent unless the notice already starts with it
              ("<agent> could not reply (…)"). */}
          {message.agent && !message.text.startsWith(message.agent.name)
            ? `${agentTitle(message.agent)}: `
            : ""}
          <UserText text={projection.text} names={names} mentions={projection.mentions} />
        </p>
        {message.activities
          ?.filter((activity) => activity.machine)
          .map((activity) => (
            <MachineToolCard key={activity.id} receipt={activity.machine!} decision={activity.decision} />
          ))}
      </div>
    );
  }
  if (message.role === "user") {
    return (
      <div className="group/message ml-[30px] flex flex-col items-end gap-1">
        <UserMessageBubble className="max-w-[90%] px-[15px] py-2.5 text-16 [overflow-wrap:anywhere] sm:max-w-[78%]">
          {message.author ? <p className="mb-1 type-secondary-emphasis">{message.author.display_name}</p> : null}
          {message.recipient_agent_ids?.length ? (
            <p className="mb-1 text-13">
              {recipientLine(message.recipient_agent_ids, members)}
            </p>
          ) : null}
          <UserText text={projection.text} names={names} mentions={projection.mentions} />
          {message.attachments?.map((item) => (
            <ToolImage
              key={item.id}
              image={{
                id: item.id,
                label: item.label,
                contentType: item.content_type,
                origin: item.origin || undefined,
                pdf: item.pdf,
                imageInput: item.image_input ?? undefined,
                imageInputReason: item.image_input_reason ?? undefined,
                expired: item.expired,
                endpoint: `/assistant/nyxagent/groups/${groupId}/attachments/${item.id}`,
              }}
            />
          ))}
        </UserMessageBubble>
        {message.task_proposal && <GroupTaskProposalCard groupId={groupId} sourceMessageId={message.id} proposal={message.task_proposal} />}
        <div className="flex max-w-full flex-wrap items-center gap-1"><MessageCopyAction text={projection.copyText} /><MessageTime value={message.created_at} reveal /></div>
      </div>
    );
  }
  const agent = message.agent ?? {
    id: "unknown",
    name: "Agent",
    kind: "specialist" as const,
  };
  const title = agentTitle(agent);
  const handle = agentHandle(agent);
  return (
    <article
      aria-label={translateUi("Message from {{value1}}", { value1: title })}
      className="grid grid-cols-[30px_minmax(0,1fr)] items-start gap-2.5"
    >
      {/* The reply face (DESIGN.md "Crew page"): several
          agents answer here, so each reply starts with who wrote it. */}
      <button
        type="button"
        tabIndex={-1}
        aria-hidden="true"
        data-reply-avatar=""
        onClick={() => onOpenAgent(agent.id)}
        className="mt-0.5 flex w-6 justify-center rounded-full"
      >
        <AgentAvatar agent={agent} size="md" />
      </button>
      <div className="min-w-0">
        <div className="mb-1 mt-[3px] flex flex-wrap items-center gap-x-1.5 gap-y-0.5">
          <span className="type-secondary-strong text-foreground">{title}</span>
          {leadAgentId && agent.id === leadAgentId ? <LeadTag /> : null}
          {handle ? (
            <span className="type-secondary text-faint">{handle}</span>
          ) : null}
          <MessageTime value={message.created_at} />
          {message.requester_user_id ? <span className="text-13 text-text-tertiary">{translateUi("For ")}{participants.find((p) => p.id === message.requester_user_id)?.display_name ?? translateUi("participant")}{message.execution_mode === "guest" ? translateUi(" · Guest reply (owner pays)") : ""}</span> : null}
        </div>
        <div className="px-px text-foreground">
          {message.activities
            ?.filter((activity) => activity.machine)
            .map((activity) => (
              <MachineToolCard key={activity.id} receipt={activity.machine!} decision={activity.decision} />
            ))}
          {message.attachments?.map((item) => (
            <ToolImage
              key={item.id}
              image={{
                id: item.id,
                label: item.label,
                contentType: item.content_type,
                origin: item.origin || undefined,
                pdf: item.pdf,
                imageInput: item.image_input ?? undefined,
                imageInputReason: item.image_input_reason ?? undefined,
                expired: item.expired,
                endpoint: `/assistant/nyxagent/groups/${groupId}/attachments/${item.id}`,
              }}
            />
          ))}
          <TextBlock text={sanitizeAssistantMessageContent(projection.text)} mentions={projection.mentions} />
          <div className="mt-2 flex max-w-full flex-wrap items-center gap-1">
            <MessageCopyAction text={sanitizeAssistantMessageContent(projection.text)} mentions={projection.mentions} format="markdown" />
            <ReplyFeedbackVotes feedback={feedback} />
          </div>
          <ReplyFeedbackFollowUp feedback={feedback} />
        </div>
      </div>
    </article>
  );
}

/** The group's messages; follows new messages while the reader is at the bottom. */
function GroupTranscript({
  group,
  messages,
  pendingActions,
  hasOlder,
  onLoadOlder,
  onOpenAgent,
  bottomInset,
}: {
  readonly group: AssistantGroup;
  readonly messages: readonly AssistantGroupMessage[];
  /** Members' cards waiting for a decision (already loaded with the transcript). */
  readonly pendingActions: readonly AssistantGroupPendingAction[];
  readonly hasOlder: boolean;
  readonly onLoadOlder: () => Promise<void>;
  readonly onOpenAgent: (agentId: string) => void;
  readonly bottomInset: number;
}) {
  useUiTranslation();
  const scrollRef = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const lastScrollTop = useRef(0);
  const [awayFromLatest, setAwayFromLatest] = useState(false);
  const stopGlide = useRef<(() => void) | null>(null);
  useEffect(() => () => stopGlide.current?.(), []);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const names = group.members.map((member) => member.name);
  const working = group.members.filter((member) =>
    group.working_agent_ids.includes(member.id),
  );
  const lastSeq = messages.at(-1)?.seq;

  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (!following.current) return;
      element.scrollTop = element.scrollHeight;
      lastScrollTop.current = element.scrollTop;
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element || !following.current) return;
    element.scrollTop = element.scrollHeight;
    lastScrollTop.current = element.scrollTop;
  }, [lastSeq, working.length, bottomInset]);

  function handleScroll(event: UIEvent<HTMLDivElement>) {
    const element = event.currentTarget;
    const distance =
      element.scrollHeight - element.clientHeight - element.scrollTop;
    if (distance <= 48) following.current = true;
    else if (element.scrollTop < lastScrollTop.current - 1)
      following.current = false;
    lastScrollTop.current = element.scrollTop;
    setAwayFromLatest(distance > JUMP_TO_LATEST_DISTANCE);
  }

  function jumpToLatest() {
    const element = scrollRef.current;
    if (!element) return;
    stopGlide.current?.();
    const pin = () => {
      following.current = true;
      element.scrollTop = element.scrollHeight;
      lastScrollTop.current = element.scrollTop;
      setAwayFromLatest(false);
    };
    following.current = true;
    if (prefersReducedMotion()) pin();
    else stopGlide.current = glideToEnd(element, pin);
  }

  async function loadOlder() {
    const element = scrollRef.current;
    const before = element ? element.scrollHeight - element.scrollTop : 0;
    setLoadingOlder(true);
    try {
      await onLoadOlder();
    } catch {
      toast.error(translateErrorMessage("Could not load earlier messages. Try again."));
    } finally {
      setLoadingOlder(false);
      // Keep the reader's place once older messages are prepended.
      requestAnimationFrame(() => {
        if (element) {
          element.scrollTop = element.scrollHeight - before;
          lastScrollTop.current = element.scrollTop;
        }
      });
    }
  }

  return (
    <>
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        data-chat-transcript=""
        data-scroll-fade=""
        data-composer-mask={bottomInset > 0 ? "" : undefined}
        className="assistant-scrollbar min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-4 sm:px-6 md:px-10"
        style={{ "--composer-fade": `${bottomInset}px` } as React.CSSProperties}
      >
        <div
          className="mx-auto flex min-h-full w-full max-w-[var(--chat-content-width,758px)] flex-col gap-4 pt-4"
          style={{ paddingBottom: Math.max(bottomInset + 24, 96) }}
        >
          {hasOlder ? (
            <Button
              variant="ghost"
              size="sm"
              className="self-center"
              isLoading={loadingOlder}
              onClick={() => void loadOlder()}
            >{translateUi("Load earlier messages")}</Button>
          ) : null}
          {!messages.length ? (
            <p className="flex flex-1 items-center justify-center px-6 text-center text-14 text-text-tertiary">{translateUi("Say hello. Mention an agent with @ to ask it directly.")}</p>
          ) : null}
          {messages.map((message) => (
            <GroupMessageRow
              key={message.id}
              message={message}
              groupId={group.id}
              names={names}
              members={group.members}
              participants={group.participants}
              leadAgentId={group.lead_agent_id}
              onOpenAgent={onOpenAgent}
            />
          ))}
          {working.length ? (
            <div
              role="status"
              aria-label={translateUi("Agents working")}
              className="grid grid-cols-[30px_minmax(0,1fr)] items-center gap-2.5"
            >
              <span className="flex w-6 justify-center">
                {/* The agent producing the reply: decorative; the label below carries the state. */}
                <AgentAvatar agent={working[0]!} size="md" mood={groupMemberMood(working[0]!.id, pendingActions)} animated />
              </span>
              <span className="flex items-center gap-2 text-13 text-muted-foreground">
                <WorkingDots />
                {workingLabel(working.map((member) => agentTitle(member)))}
              </span>
            </div>
          ) : null}
        </div>
      </div>
      <JumpToLatestButton visible={awayFromLatest} bottomInset={bottomInset} onJump={jumpToLatest} />
    </>
  );
}

function MemberButton({
  member,
  size,
  stacked = false,
  onOpen,
}: {
  readonly member: AssistantGroupMember;
  readonly size: "sm" | "md";
  /** Overlaps the previous face, as in the heading's avatar stack. */
  readonly stacked?: boolean;
  readonly onOpen: () => void;
}) {
  useUiTranslation();
  const handle = agentHandle(member);
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          onClick={onOpen}
          aria-label={translateUi("{{value1}}{{value2}} — agent details", { value1: agentTitle(member), value2: member.destroyed ? translateUi(" (destroyed)") : member.unavailable ? translateUi(" (unavailable)") : member.shared ? translateUi(" (shared agent)") : "" })}
          className={cn(
            "assistant-ui relative rounded-full transition-[opacity,transform,translate,scale] duration-150 ease-out-strong hover:opacity-80 active:scale-[0.97] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep",
            stacked && "ring-2 ring-background [&:not(:first-child)]:-ml-1.5 md:ring-slab",
            (member.destroyed || member.unavailable) && "opacity-50",
          )}
        >
          <AgentAvatar agent={member} size={size} />
          {member.working ? (
            <span
              aria-hidden="true"
              className="absolute -bottom-0.5 -right-0.5 h-2 w-2 animate-pulse rounded-full bg-success ring-2 ring-background"
            />
          ) : null}
        </button>
      </TooltipTrigger>
      <TooltipContent side="bottom" className="text-13">
        <p className="font-medium">{agentTitle(member)}</p>
        {handle ? <p className="text-text-tertiary">{handle}</p> : null}
        {member.unavailable ? <p>{groupAgentUnavailableReason(member)}</p> : member.shared ? <p>{translateUi("Shared agent")}{member.owner_name ? ` · ${member.owner_name}` : ""}</p> : null}
      </TooltipContent>
    </Tooltip>
  );
}

/** "NyxBot, researcher and writer" */
function memberNames(members: readonly AssistantGroupMember[]): string {
  const names = members.map((member) => agentTitle(member));
  if (names.length < 2) return names.join("");
  return translateUi("{{names}} and {{last}}", { names: names.slice(0, -1).join(", "), last: names.at(-1)! });
}

/**
 * The crew chat's heading, "Title first" like a one-agent chat (DESIGN.md
 * "Crew page"): the crew's name as the heading, and one quiet line
 * under it with the members' faces and names. A crew has one conversation and
 * no thread title, so the crew's name is the title and the line names the
 * agents instead of repeating it. The faces open each agent's details, and
 * the Members menu holds the whole crew.
 */
function GroupHeader({
  group,
  agents,
  recipients,
  onOpenAgent,
  onOpenMember,
  onOpenSettings,
  onOpenTasks,
}: {
  readonly group?: AssistantGroup;
  readonly agents: readonly AssistantAgent[];
  readonly recipients: readonly AssistantGroupMember[];
  readonly onOpenAgent: (agentId: string) => void;
  /** Opens a member's own chat, or its details when it cannot chat. */
  readonly onOpenMember: (member: AssistantGroupMember) => void;
  readonly onOpenSettings: () => void;
  readonly onOpenTasks?: () => void;
}) {
  useUiTranslation();
  const hint = !group
    ? translateUi("Loading members…")
    : group.collaboration
      ? translateUi("Everyone in the group sees your messages. Select agents for a reply, or remove all recipients to chat with people only.")
      : recipients.length
        ? translateUi("Messages go to {{recipients}}. Selected recipients stay active until changed. @mention someone to change them.", {
            recipients: memberNames(recipients),
          })
        : null;
  const working = group?.working_agent_ids.length ?? 0;
  const compact = useContext(ChatHeaderCompactContext);
  const faces = (
    <HeaderItem
      aria-label={translateUi("Members")}
      role="group"
      className={cn("flex shrink-0 items-center", compact && "gap-0.5")}
    >
      <TooltipProvider delayDuration={200}>
        {group?.members.map((member) => (
          <MemberButton
            key={member.id}
            member={member}
            size="sm"
            stacked={!compact}
            onOpen={() => onOpenAgent(member.id)}
          />
        ))}
      </TooltipProvider>
    </HeaderItem>
  );
  return (
    <ThreadPanels>
      <div className="space-y-1.5">
        <HeaderBar>
          {compact ? (
            <>
              <HeaderItem className="flex h-7 min-w-0 items-center">
                <h2 className="truncate type-secondary-strong text-foreground">
                  {group?.name ?? translateUi("Loading group…")}
                </h2>
              </HeaderItem>
              {faces}
            </>
          ) : (
            <HeaderItem className="min-w-0 flex-1 basis-64">
              <h2 title={group?.name} className="truncate type-assistant-chat-title text-foreground">
                {group?.name ?? translateUi("Loading group…")}
              </h2>
              {group ? (
                <div className="mt-1 flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 type-secondary text-faint">
                  {faces}
                  <span className="min-w-0 truncate">
                    {translateUi("with")} <span className="text-muted-foreground">{memberNames(group.members)}</span>
                  </span>
                  {working ? (
                    <span className="flex shrink-0 items-center gap-1.5 text-muted-foreground">
                      <span
                        aria-hidden="true"
                        className="h-1.5 w-1.5 animate-pulse rounded-full bg-success"
                      />
                      {working}{translateUi(" working")}</span>
                  ) : null}
                </div>
              ) : null}
            </HeaderItem>
          )}
          {compact && group ? <div aria-hidden="true" className="min-w-0 flex-1 basis-0" /> : null}
          {group ? (
            <HeaderItem className={cn("flex flex-wrap items-center gap-1.5", !compact && "min-h-8")}>
              <ChatHeaderMenu
                label={translateUi("Members")}
                title={translateUi("Members of {{value1}}", { value1: group.name })}
                icon={<Users aria-hidden="true" />}
              >
                {(close) => (
                  <CrewPanel
                    group={group}
                    agents={agents}
                    onOpenMember={(member) => { close(); onOpenMember(member); }}
                    onOpenSettings={() => { close(); onOpenSettings(); }}
                  />
                )}
              </ChatHeaderMenu>
              {onOpenTasks ? <Button size={compact ? "icon" : "sm"} variant="ghost" aria-label={translateUi("Group tasks")} title={translateUi("Group tasks")} onClick={onOpenTasks}>
                <ListChecks aria-hidden="true" />
                <span className={compact ? "sr-only" : undefined}>{translateUi("Group tasks")}</span>
              </Button> : null}
              {compact ? (
                <Button
                  size="icon"
                  variant="ghost"
                  aria-label={translateUi("Details")}
                  title={translateUi("Who is in this crew and what they can use")}
                  onClick={onOpenSettings}
                >
                  <PanelRightOpen aria-hidden="true" />
                </Button>
              ) : (
                <AssistantButton
                  variant="text"
                  className="-mr-[9px]"
                  title={translateUi("Who is in this crew and what they can use")}
                  onClick={onOpenSettings}
                >
                  <PanelRightOpen aria-hidden="true" />
                  <span>{translateUi("Details")}</span>
                </AssistantButton>
              )}
            </HeaderItem>
          ) : null}
        </HeaderBar>
        {!compact && hint ? <p className="type-secondary text-faint">{hint}</p> : null}
      </div>
    </ThreadPanels>
  );
}

/** A group chat: the user plus several agents, in one transcript. */
/**
 * Members' actions waiting for the owner. A group cannot show confirmation
 * cards inline, so answering posts the card's phrase ("yes 1234" / "no 1234")
 * to the group: NyxID decides the card and sends the member back to it.
 */
export function GroupPendingActions({
  actions,
  members,
  sending,
  onAnswer,
  onDecide,
}: {
  readonly actions: readonly AssistantGroupPendingAction[];
  readonly members: readonly {
    readonly id: string;
    readonly name: string;
    readonly display_name?: string | null;
  }[];
  readonly sending: boolean;
  readonly onAnswer: (text: string) => Promise<void>;
  readonly onDecide?: (
    action: AssistantGroupPendingAction,
    decision: "allow" | "deny",
  ) => Promise<void>;
}) {
  useUiTranslation();
  const actorId = useAuthStore((state) => state.user?.id);
  if (!actions.length) return null;
  return (
    // Opaque and above the composer's fade: the transcript scrolls
    // underneath, and the fade must not cover these cards' buttons.
    <div className="relative z-[1] bg-background">
      <div
        aria-hidden="true"
        className="pointer-events-none absolute inset-x-0 bottom-full h-6 bg-gradient-to-t from-background to-transparent"
      />
      <div
        className="mx-auto w-full max-w-3xl space-y-1.5 px-4 pb-2"
        aria-label={translateUi("Actions waiting for you")}
      >
        {actions.map((action) => {
          const member = members.find(
            (candidate) => candidate.id === action.agent_id,
          );
          const who = member?.display_name ?? member?.name ?? "An agent";
          const code = action.confirm_phrase?.slice(4);
          return (
            <div
              key={action.acknowledgement_id ?? action.approval_request_id}
              role="region"
              aria-label={translateUi("Confirm: {{value1}}", { value1: action.summary })}
              className="flex items-center gap-3 rounded-lg border border-border bg-overlay px-3 py-2"
            >
              <p className="min-w-0 flex-1 text-14 text-foreground">
                <span className="font-medium">{who}</span>{translateUi(" wants to:")}{" "}
                {action.summary}
              </p>
              {action.authored_skill ? (
                action.acknowledgement_id && (!action.triggering_person || action.triggering_person.id === actorId) ? (
                  <Button size="sm" variant="outline" asChild><Link to="/assistant" search={{ c: action.conversation_id, card: action.acknowledgement_id }}>{translateUi("Review draft")}</Link></Button>
                ) : <span className="text-13 text-muted-foreground">{translateUi("Awaiting ")}{action.triggering_person?.display_name ?? translateUi("owner")}{translateUi(" review")}</span>
              ) : action.triggering_person ? (
                <>
                  <span className="text-13 text-muted-foreground">{translateUi("Awaiting ")}{action.triggering_person.display_name}
                  </span>
                  {action.can_decide ? (
                    <>
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={sending}
                        onClick={() => void onDecide?.(action, "deny")}
                      >{translateUi("Deny")}</Button>
                      <Button
                        size="sm"
                        disabled={sending}
                        onClick={() => void onDecide?.(action, "allow")}
                      >{translateUi("Allow")}</Button>
                    </>
                  ) : null}
                </>
              ) : action.confirm_phrase ? (
                <>
              <Button
                size="sm"
                variant="outline"
                disabled={sending}
                onClick={() => void onAnswer(`no ${code}`)}
              >{translateUi("Cancel")}</Button>
                  <Button
                    size="sm"
                    disabled={sending}
                    onClick={() => void onAnswer(action.confirm_phrase!)}
                  >{translateUi("Confirm")}</Button>
                </>
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

/**
 * Who the next message goes to, as small removable chips inside the
 * composer's row. Announced as a group so screen readers hear the set; an
 * empty set renders nothing visible.
 */
export function GroupRecipientChips({
  members,
  recipientIds,
  onRemove,
}: {
  readonly members: readonly AssistantGroupMember[];
  readonly recipientIds: readonly string[];
  readonly onRemove: (id: string) => void;
}) {
  useUiTranslation();
  const live = members.filter((member) => !member.destroyed && !member.unavailable);
  return (
    <div
      role="group"
      aria-label={translateUi("Message recipients")}
      className="flex min-w-0 flex-wrap items-center gap-1"
    >
      {recipientIds.flatMap((id) => {
        const member = live.find((row) => row.id === id);
        return member
          ? [
              <button
                key={id}
                type="button"
                aria-label={translateUi("Remove recipient {{value1}}", { value1: agentTitle(member) })}
                title={translateUi("Remove recipient {{value1}}", { value1: agentTitle(member) })}
                onClick={() => onRemove(id)}
                className="assistant-ui inline-flex h-6 min-w-0 max-w-[12rem] items-center gap-1 rounded-full bg-lilac-soft pl-2 pr-1.5 type-badge text-violet-deep transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-tint active:scale-[0.97] focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-violet-deep"
              >
                <span className="truncate">
                  {agentTitle(member)}{member.shared ? translateUi(" · Shared agent{{value1}}", { value1: member.owner_name ? ` · ${member.owner_name}` : "" }) : ""}
                </span>
                <X aria-hidden="true" className="size-3 shrink-0" />
              </button>,
            ]
          : [];
      })}
    </div>
  );
}

/**
 * The composer's @ button: picks another live member to ask. In a
 * collaboration group it also explains members that cannot reply.
 */
export function GroupRecipientPicker({
  members,
  recipientIds,
  onAdd,
  group,
}: {
  readonly group?: AssistantGroup;
  readonly members: readonly AssistantGroupMember[];
  readonly recipientIds: readonly string[];
  readonly onAdd: (id: string) => void;
}) {
  useUiTranslation();
  const live = members.filter((member) => !member.destroyed && !member.unavailable);
  const others = live.filter((member) => !recipientIds.includes(member.id));
  const blocked = group?.collaboration ? members.filter((m) => m.unavailable || m.destroyed) : [];
  if (!others.length && !blocked.length) return null;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        {/* The same 30 px square as the row's plus (the crew composer). */}
        <button
          type="button"
          aria-label={translateUi("Add recipient")}
          title={translateUi("Ask one agent")}
          className="assistant-ui grid size-[30px] shrink-0 cursor-pointer place-items-center rounded-lg text-16 text-muted-foreground transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay hover:text-foreground active:scale-[0.97] focus-visible:outline-2 focus-visible:outline-violet-deep"
        >
          <span aria-hidden="true">@</span>
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="end" collisionPadding={12}>
        {others.map((member) => (
          <DropdownMenuItem key={member.id} onSelect={() => onAdd(member.id)}>
            {agentTitle(member)}{member.shared ? translateUi(" · Shared agent") : ""}
          </DropdownMenuItem>
        ))}
        {blocked.map((member) => (
          <div key={member.id} className="max-w-sm space-y-2 p-2 text-14">
            <p className="font-medium">{agentTitle(member)}{member.owner_name ? ` · ${member.owner_name}` : ""}</p>
            <p className="text-muted-foreground">{groupAgentUnavailableReason(member)}</p>
            {group ? <GroupAgentAccessRequest group={group} member={member} /> : null}
          </div>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function NyxAgentGroupPage({
  groupId,
  mock,
}: {
  readonly groupId: string;
  readonly mock: boolean;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const user = useAuthStore((state) => state.user);
  const agents = useNyxBotAgents();
  const transcript = useNyxBotGroupMessages(groupId);
  const [deciding, setDeciding] = useState(false);
  const [requestError, setRequestError] = useState<{ owner: string | undefined; message: string }>();
  function reportError(error: unknown, fallback: string) {
    const message = error instanceof Error ? error.message : fallback;
    setRequestError({ owner: user?.id, message });
    toast.error(translateErrorMessage(assistantErrorSummary(message)));
  }
  const decideApproval = useDecideApproval();
  const composerRef = useRef<HTMLDivElement>(null);
  const [composerHeight, setComposerHeight] = useState(0);
  const [detailsAgentId, setDetailsAgentId] = useState<string>();
  const [tasksOpen, setTasksOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [draftText, setDraftText] = useState("");
  const [recipientSelection, setRecipientSelection] =
    useState<RecipientSelection>(NO_RECIPIENT_EDITS);
  // Set when a send is refused for having no recipient; the hint shows then.
  const [recipientRefused, setRecipientRefused] = useState(false);
  // Server names are authoritative; the inventory only fills older payloads.
  const namedGroup =
    transcript.data && !transcript.error
    ? groupWithDisplayNames(transcript.data.group, agents.data?.agents)
    : undefined;
  const restricted = new Set(agents.data?.agents.filter((agent) => agent.can_use === false).map((agent) => agent.id));
  const group = namedGroup && { ...namedGroup, members: namedGroup.members.map((member) =>
    restricted.has(member.id) ? { ...member, unavailable: true } : member) };
  const messages = (
    transcript.error ? [] : (transcript.data?.messages ?? [])
  ).map((message) =>
    message.agent
      ? {
          ...message,
          agent: withDisplayName(message.agent, agents.data?.agents),
        }
      : message,
  );
  useCollaborationRead(groupId, messages.at(-1)?.seq ?? 0, Boolean(group?.collaboration));
  const people = group?.collaboration ? (group.participants ?? []).filter((p) => p.handle) : [];
  const draftPeople = peopleMentions(draftText, people, group?.members ?? [], Boolean(group?.collaboration));
  const recipients = resolveRecipients(
    recipientSelection,
    draftPeople.hasPeople ? [] : (group?.default_recipient_ids ?? []),
    group?.members ?? [],
  );
  const recipientMembers = recipients.ids.flatMap(
    (id) => group?.members.find((member) => member.id === id) ?? [],
  );
  // Shown only when it matters: a refused send, or a collaboration group
  // whose message will reach people but no agent.
  const recipientHint = recipients.ids.length
    ? null
    : group?.collaboration
      ? translateUi("Everyone in the group · no agent reply")
      : recipientRefused
        ? translateUi("Choose at least one recipient.")
        : null;
  const onComposerContentChange = (content: string) => {
    setDraftText(content);
    if (!group) return;
    const draft = peopleMentions(content, people, group.members, Boolean(group.collaboration));
    setRecipientSelection((current) =>
      withDraft(current, draft.agentText, group.members),
    );
  };

  useLayoutEffect(() => {
    const element = composerRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      setComposerHeight(entries[0]?.contentRect.height ?? 0);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  function goTo(search: { c?: string; agent?: string } = {}) {
    void navigateWithBuildUpdate(() =>
      navigate({
      to: "/assistant" as never,
      search: { ...search, ...(mock ? { mock: 1 } : {}) } as never,
      }),
    );
  }

  const mentions = [...(group?.members ?? [])
    .filter((member) => !member.destroyed && !member.unavailable)
    .map((member) => ({
      id: member.id,
      name: member.mention_handle ?? (people.some((p) => personAlias(p) === member.name.toLowerCase() || p.handle === member.name.toLowerCase()) ? member.id : memberMention(member, group?.members ?? [])),
      kind: member.kind,
      display_name: withDisplayName(member, agents.data?.agents).display_name || member.name,
      avatar: member.avatar,
      shared: member.shared,
      owner_name: member.owner_name,
    })), ...people.map((person) => ({ id: person.id, name: person.handle!, display_name: person.display_name, kind: "person" as const }))];

  return (
    <AssistantShell
      title={group?.name ?? translateUi("Group")}
      contentTitle
      sidebar={
        <AssistantEngineSidebar
          conversations={[]}
          activeConversationId={undefined}
          onNewChat={() => goTo()}
          onSelect={(id) => goTo({ c: id })}
          onDelete={(id) => nyxAgentTransport.delete(id)}
        />
      }
    >
      <div className="relative flex h-full min-h-0 flex-col">
        <AssistantErrorNotice message={transcript.error ? translateUi("Could not open this group. {{value1}}", { value1: transcript.error.message }) : requestError?.owner === user?.id ? requestError?.message : undefined} />
        {group || !transcript.error ? (
          <GroupHeader
            group={group}
            agents={agents.data?.agents ?? []}
            recipients={recipientMembers}
            onOpenAgent={setDetailsAgentId}
            onOpenMember={(member) => {
              if (member.destroyed || member.unavailable) setDetailsAgentId(member.id);
              else goTo({ agent: member.id });
            }}
            onOpenSettings={() => setSettingsOpen(true)}
            onOpenTasks={group && !mock && !group.collaboration && group.owner?.type !== "org" ? () => setTasksOpen(true) : undefined}
          />
        ) : null}
        {group ? (
          <>
            <AssistantLinkModalHost>
              <GroupTranscript
                group={group}
                messages={messages}
                pendingActions={transcript.error ? [] : (transcript.data?.pending_actions ?? [])}
                hasOlder={Boolean(transcript.data?.before_seq)}
                onLoadOlder={transcript.loadOlder}
                onOpenAgent={setDetailsAgentId}
                bottomInset={composerHeight}
              />
            </AssistantLinkModalHost>
            {tasksOpen && !mock && !group.collaboration && group.owner?.type !== "org" && (
              <GroupDeadlineTasks key={group.id} group={group}
                eligibleMembers={group.members.filter((member) => !member.shared && !member.destroyed && !member.unavailable && agents.data?.agents.some(
                  (agent) => agent.id === member.id && agent.owner_kind !== "org" && !agent.share_role && (!agent.owner_id || agent.owner_id === user?.id),
                ))}
                onClose={() => setTasksOpen(false)} />
            )}
            {settingsOpen && group.collaboration ? <CollaborationSettings group={group} agents={agents.data?.agents ?? []} onClose={() => setSettingsOpen(false)} onLeft={() => {setSettingsOpen(false); goTo();}} /> : settingsOpen ? (
              <GroupSettingsDialog
                group={group}
                agents={agents.data?.agents ?? []}
                open={settingsOpen}
                onOpenChange={setSettingsOpen}
                onDeleted={() => {
                  setSettingsOpen(false);
                  goTo();
                }}
              />
            ) : null}
          </>
        ) : transcript.error ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
            <Button variant="outline" size="sm" onClick={() => goTo()}>{translateUi("Back to home")}</Button>
          </div>
        ) : (
          <div className="flex flex-1 items-center justify-center text-14 text-text-tertiary">{translateUi("Loading group...")}</div>
        )}
        <AgentDetailsSheet
          agentId={detailsAgentId}
          agents={agents.data?.agents ?? []}
          open={detailsAgentId !== undefined}
          onOpenChange={(open) => {
            if (!open) setDetailsAgentId(undefined);
          }}
          onDeleted={() => setDetailsAgentId(undefined)}
        />
        <div ref={composerRef} className="absolute inset-x-0 bottom-0 z-10">
          {(group?.members ?? []).filter((member) => member.shared && !member.unavailable && member.conversation_id).map((member) => (
            <SharedConsentCards key={member.id} agentId={member.id} conversationId={member.conversation_id!} />
          ))}
          {group?.collaboration ? <CollaborationCards group={group} decisions={transcript.data?.collaboration_decisions ?? []} /> : null}
          {group?.collaboration?.your_request_ids.length ? <div className="mx-auto flex max-w-3xl justify-end px-4"><Button size="sm" onClick={async () => {
            try {for (const request of group.collaboration!.your_request_ids) await collaborationApi.cancel(group.id, request); await transcript.refetch();}
            catch (cause) {reportError(cause,"Could not stop your group work.");}
          }}>{translateUi("Stop my work")}</Button></div> : null}
          <GroupPendingActions
            actions={
              transcript.error ? [] : (transcript.data?.pending_actions ?? [])
            }
            members={group?.members ?? []}
            sending={transcript.post.isPending || deciding}
            onDecide={async (action, decision) => {
              setRequestError(undefined);
              setDeciding(true);
              try {
                if (action.approval_request_id) {
                  await decideApproval.mutateAsync({
                    requestId: action.approval_request_id,
                    approved: decision === "allow",
                  });
                } else if (action.acknowledgement_id) {
                  await nyxAgentTransport.decide(
                    action.conversation_id,
                    action.acknowledgement_id,
                    decision,
                  );
                }
                await transcript.refetch();
              } catch (error) {
                reportError(error, "Could not decide this action.");
              } finally {
                setDeciding(false);
              }
            }}
            onAnswer={async (text) => {
              setRequestError(undefined);
              try {
                await transcript.post.mutateAsync(text);
              } catch (error) {
                reportError(error, "The answer was not delivered.");
              }
            }}
          />
          <UploadComposer
            footerControls={<AccessModeSwitcher disabled={transcript.post.isPending} />}
            key={`${user?.id}:${groupId}`}
            scope={{ kind: "groups", id: groupId }}
            active={false}
            sending={transcript.post.isPending}
            // Collaboration participants may chat even without agent authority.
            disabled={
              Boolean(transcript.error) || !group || Boolean(!group.collaboration && !mentions.length)
            }
            ownerUserId={user?.id ?? null}
            draftKey={`group:${groupId}`}
            placeholder={group?.collaboration ? COLLABORATION_COMPOSER_PLACEHOLDER : groupComposerPlaceholder(group?.name)}
            mentions={mentions}
            onSend={async (text, uploads) => {
              setRequestError(undefined);
              if (!group?.collaboration && recipients.edited && !recipients.ids.length) {
                setRecipientRefused(true);
                const error = new Error("Choose at least one recipient.");
                toast.error(translateErrorMessage(error.message));
                throw error;
              }
              try {
                const members = group?.members ?? [];
                const personMentions = peopleMentions(text, people, members, Boolean(group?.collaboration));
                if (personMentions.ambiguous) throw new Error("More than one group member has that name; choose an exact @handle from the mention picker.");
                const tokens = mentionTokens(personMentions.agentText);
                const ambiguous = tokens.some(({ name }) =>
                  !members.some((member) => member.id.toLowerCase() === name.toLowerCase())
                  && members.filter((member) => member.name.toLowerCase() === name.toLowerCase()).length > 1,
                );
                // Bind the displayed selection (including sticky defaults) to
                // exact IDs. Preserve stale mentions for the server's refusal;
                // never replace an unavailable target with the lead.
                const exactRecipients = mentionedIds(personMentions.agentText, members.map((member) => ({
                  ...member, destroyed: false, unavailable: false,
                })));
                await transcript.post.mutateAsync({
                  text,
                  attachmentIds: uploads?.attachmentIds ?? [],
                  ...(recipients.edited
                    ? { recipientAgentIds: recipients.ids }
                    : !ambiguous
                      ? { recipientAgentIds: exactRecipients.length ? exactRecipients : personMentions.hasPeople ? [] : recipients.ids }
                      : {}),
                });
                setRecipientSelection(NO_RECIPIENT_EDITS);
                setRecipientRefused(false);
                setDraftText("");
              } catch (error) {
                reportError(error, "The message was not delivered.");
                throw error;
              }
            }}
            onContentChange={onComposerContentChange}
            recipients={
              group ? (
                <GroupRecipientChips
                  members={group.members}
                  recipientIds={recipients.ids}
                  onRemove={(id) =>
                    setRecipientSelection((current) => withRemoved(current, id))
                  }
                />
              ) : undefined
            }
            recipientPicker={
              group ? (
                <GroupRecipientPicker
                  group={group}
                  members={group.members}
                  recipientIds={recipients.ids}
                  onAdd={(id) =>
                    setRecipientSelection((current) => withAdded(current, id))
                  }
                />
              ) : undefined
            }
            controls={recipientHint ? (
              <p role="status" className="mb-1.5 type-secondary text-muted-foreground">{recipientHint}</p>
            ) : undefined}
            onStop={async () => undefined}
          />
        </div>
      </div>
    </AssistantShell>
  );
}
