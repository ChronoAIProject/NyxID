import { useId } from "react";
import { Plus, SlidersHorizontal, X } from "lucide-react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { agentTitle, groupAgentUnavailableReason } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import type { AssistantAgent, AssistantGroup, AssistantGroupMember } from "@/schemas/assistant-nyxagent";

/** The crew's lead agent ("Lead" tag beside its name). */
export function LeadTag() {
  useUiTranslation();
  return (
    <span className="shrink-0 rounded-full bg-lilac-soft px-[7px] py-px type-badge text-violet-deep">
      {translateUi("Lead")}
    </span>
  );
}

/** Overlapping member faces; decorative, the names are shown or announced elsewhere. */
export function CrewFaces({
  members,
  size,
  className,
}: {
  readonly members: readonly AssistantGroupMember[];
  readonly size: "sm" | "md";
  readonly className?: string;
}) {
  useUiTranslation();
  return (
    <span aria-hidden="true" className={cn("flex shrink-0", className)}>
      {members.slice(0, 4).map((member) => (
        <AgentAvatar
          key={member.id}
          agent={member}
          size={size}
          className={cn(
            "rounded-full ring-2 ring-slab [&:not(:first-child)]:-ml-[9px]",
            size === "md" && "h-7 w-7",
          )}
        />
      ))}
    </span>
  );
}

/** One line under a member's name: its description, or why it cannot reply. */
function memberLine(member: AssistantGroupMember, agents: readonly AssistantAgent[]): string | undefined {
  if (member.destroyed) return translateUi("Destroyed");
  if (member.unavailable) return groupAgentUnavailableReason(member);
  const description = agents.find((agent) => agent.id === member.id)?.description?.trim();
  if (description) return description;
  if (member.shared) {
    return member.owner_name
      ? translateUi("Shared agent · {{owner}}", { owner: member.owner_name })
      : translateUi("Shared agent");
  }
  return undefined;
}

/**
 * The crew's side panel (DESIGN.md "Crew page"): the
 * crew's name and faces, then its members with the lead marked. A member opens
 * its own chat; one that cannot chat opens its details instead. A crew has a
 * single conversation, so there is no list of crew threads.
 */
export function CrewPanel({
  group,
  agents,
  onOpenMember,
  onOpenSettings,
  onClose,
}: {
  readonly group: AssistantGroup;
  readonly agents: readonly AssistantAgent[];
  readonly onOpenMember: (member: AssistantGroupMember) => void;
  readonly onOpenSettings: () => void;
  readonly onClose: () => void;
}) {
  useUiTranslation();
  const headingId = useId();
  const agentCount = group.members.length;
  const peopleCount = group.collaboration ? (group.participants ?? []).length : 0;
  const counts = [
    agentCount === 1 ? translateUi("1 agent") : translateUi("{{count}} agents", { count: agentCount }),
    peopleCount ? (peopleCount === 1 ? translateUi("1 person") : translateUi("{{count}} people", { count: peopleCount })) : null,
  ].filter(Boolean).join(" · ");
  const iconButton =
    "assistant-ui flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-muted-foreground transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay hover:text-foreground active:scale-[0.97] focus-visible:outline-2 focus-visible:outline-violet-deep";
  return (
    <div
      data-crew-panel=""
      className="assistant-thread-panel flex h-full min-h-0 flex-col"
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented) {
          event.preventDefault();
          onClose();
        }
      }}
    >
      <header className="flex shrink-0 items-center gap-2.5 pb-3 pl-4 pr-3.5 pt-4">
        <CrewFaces members={group.members} size="md" />
        <div className="min-w-0 flex-1">
          {/* Not a heading: the chat beside it already names the crew. */}
          <p className="truncate type-card-title text-foreground">{group.name}</p>
          <p className="truncate text-12 text-faint">{counts}</p>
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <button type="button" onClick={onOpenSettings} aria-label={translateUi("Group settings")}
            title={translateUi("Group settings")} className={iconButton}>
            <SlidersHorizontal aria-hidden="true" className="h-4 w-4" />
          </button>
          <button type="button" onClick={onClose} aria-label={translateUi("Close")}
            title={translateUi("Close")} className={iconButton}>
            <X aria-hidden="true" className="h-4 w-4" />
          </button>
        </div>
      </header>
      <div className="flex shrink-0 items-center justify-between gap-2 px-4 pb-2 pt-1">
        <h2 id={headingId} className="type-secondary text-muted-foreground">{translateUi("In this crew")}</h2>
        {/* Agents join and leave in the crew's settings. */}
        <button type="button" onClick={onOpenSettings}
          className="assistant-thread-new assistant-ui -mr-[9px] flex h-7 items-center gap-1.5 rounded-lg px-[9px] type-secondary-emphasis transition-[background-color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97]">
          <Plus aria-hidden="true" className="h-3.5 w-3.5" />{translateUi("Add agent")}
        </button>
      </div>
      <ul aria-labelledby={headingId} data-scroll-fade=""
        className="assistant-scrollbar grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)] content-start gap-0.5 overflow-y-auto overscroll-contain px-1.5 pb-4">
        {group.members.map((member) => {
          const title = agentTitle(member);
          const line = memberLine(member, agents);
          const canChat = !member.destroyed && !member.unavailable;
          return (
            <li key={member.id}>
              <button
                type="button"
                onClick={() => onOpenMember(member)}
                aria-label={canChat
                  ? translateUi("Chat with {{value1}}", { value1: title })
                  : translateUi("{{value1}} — agent details", { value1: title })}
                className="assistant-ui flex w-full items-center gap-2.5 rounded-[10px] px-2.5 py-2 text-left transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.985] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
              >
                <AgentAvatar agent={member} size="md" className={cn(!canChat && "opacity-50")} />
                <span className="min-w-0 flex-1">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <span className={cn("truncate type-row-title", canChat ? "text-foreground" : "text-muted-foreground")}>{title}</span>
                    {member.id === group.lead_agent_id ? <LeadTag /> : null}
                  </span>
                  {line ? <span className="block truncate type-secondary text-muted-foreground">{line}</span> : null}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
