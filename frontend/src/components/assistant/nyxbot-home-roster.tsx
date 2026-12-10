import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { MessageSquare, Plus } from "lucide-react";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { AgentStatusDot } from "@/components/assistant/nyxbot-agent-panels";
import type { AgentRosterMood } from "../../../../shared/agent-avatars/activity";
import { AGENT_STATUS_LABEL, agentTitle } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_BOX, ASSISTANT_ROW_PRESS } from "./ui/surfaces";

const NYXBOT_AVATAR = "rounded-full bg-[#F1EDFE] dark:bg-transparent";

export function RosterCard({
  agent,
  mood,
  onChat,
}: {
  readonly agent: AssistantAgent;
  readonly mood: AgentRosterMood;
  readonly onChat: (agent: AssistantAgent) => void;
}) {
  useUiTranslation();
  const nyxbot = agent.kind === "nyxbot";
  const pending = agent.pending_requests.length;
  // NyxBot spans both columns and uses the shared light surface by day.
  const muted = "text-muted-foreground";
  return (
    <li className={cn(ASSISTANT_BOX, "flex min-h-[158px] flex-col gap-2.5 p-4", nyxbot && "sm:col-span-2 dark:border-line dark:bg-[#15131F]")}>
      <div className="flex items-center gap-3">
        <AgentAvatar agent={agent} size="card" mood={mood} className={nyxbot ? NYXBOT_AVATAR : undefined} />
        <div className="min-w-0 flex-1">
          <p className="truncate type-card-title text-foreground">{agentTitle(agent)}</p>
          {/* The mockup's second line: NyxBot's role, or a specialist's @handle. */}
          <p className={cn("truncate type-secondary", muted)}>
            {nyxbot ? translateUi("Your personal agent") : `@${agent.name}`}
          </p>
        </div>
      </div>
      <p className={cn("line-clamp-2 min-h-[38px] type-body", muted)}>
        {agent.description ||
          (nyxbot
            ? translateUi("Full access to your services and account. Delegates to your specialists.")
            : translateUi("No role described yet."))}
      </p>
      <div className="mt-auto flex items-center justify-between gap-3">
        <p className="flex min-w-0 items-center gap-1.5 type-secondary text-muted-foreground">
          <AgentStatusDot status={agent.status} />
          {nyxbot && pending ? (
            <span className="truncate">
              {pending === 1
                ? translateUi("1 request waiting")
                : translateUi("{{count}} requests waiting", { count: pending })}
            </span>
          ) : (
            <span className="truncate">
              {translateUi(AGENT_STATUS_LABEL[agent.status])}
              {pending ? (
                <span className="text-ask">
                  {" "}· {pending} {pending === 1 ? translateUi("request") : translateUi("requests")}
                </span>
              ) : null}
            </span>
          )}
        </p>
        <AssistantButton
          variant="quiet"
          aria-label={translateUi("Chat with {{value1}}", { value1: agentTitle(agent) })}
          disabled={agent.can_use === false}
          onClick={() => onChat(agent)}
        >
          <MessageSquare aria-hidden="true" />{translateUi("Chat")}
        </AssistantButton>
      </div>
    </li>
  );
}

/** The mockup's dashed "Create new agent" card at the end of the roster. */
export function CreateAgentCard({ onNewAgent }: { readonly onNewAgent: () => void }) {
  useUiTranslation();
  return (
    <li className="flex">
      <button
        type="button"
        onClick={onNewAgent}
        className={cn(
          ASSISTANT_ROW_PRESS,
          "assistant-ui flex min-h-[150px] w-full flex-col items-center justify-center gap-2 rounded-[14px] border-[1.5px] border-dashed border-line-strong type-row-title text-muted-foreground transition-[border-color,color,background-color,transform,translate,scale] duration-150 ease-out-strong hover:border-violet hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep",
        )}
      >
        <span aria-hidden="true" className="grid size-9 place-items-center rounded-full bg-tint text-tint-foreground">
          <Plus className="size-4" />
        </span>
        {translateUi("Create new agent")}
      </button>
    </li>
  );
}
