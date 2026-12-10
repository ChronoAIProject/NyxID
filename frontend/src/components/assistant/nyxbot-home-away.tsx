import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { ArrowRight } from "lucide-react";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { AgentStatusDot } from "@/components/assistant/nyxbot-agent-panels";
import { AWAY_PREVIEW, awayItems, type AwayItem } from "@/lib/assistant/nyxbot-away";
import { AGENT_STATUS_LABEL, agentTitle } from "@/lib/assistant/nyxbot-labels";
import { cn, formatRelativeTime } from "@/lib/utils";
import type { AssistantAgent, AssistantAgentRequest } from "@/schemas/assistant-nyxagent";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_BOX, ASSISTANT_LIST } from "./ui/surfaces";
import { MoreButton, Quiet } from "./nyxbot-home-section";

/** "14 min left", "2 h left", or "Expired" for a decision's deadline. */
function timeLeft(expiresAt: string, now: number): string {
  const ms = new Date(expiresAt).getTime() - now;
  if (Number.isNaN(ms)) return "";
  if (ms <= 0) return translateUi("Expired");
  const minutes = Math.ceil(ms / 60_000);
  if (minutes < 60) return translateUi("{{count}} min left", { count: minutes });
  const hours = Math.round(minutes / 60);
  if (hours < 48) return translateUi("{{count}} h left", { count: hours });
  return translateUi("{{count}} days left", { count: Math.round(hours / 24) });
}

/** "Needs a decision": one box per request, with the time left in amber. */
export function DecisionList({
  items,
  onOpenConversation,
}: {
  readonly items: readonly Extract<AwayItem, { kind: "request" }>[];
  readonly onOpenConversation: (conversationId: string) => void;
}) {
  useUiTranslation();
  const [now] = useState(() => Date.now());
  return (
    <ul aria-label={translateUi("Requests that need a decision")} className="flex flex-col gap-2">
      {items.map(({ key, agent, request }) => (
        <DecisionRow key={key} agent={agent} request={request} now={now} onOpen={onOpenConversation} />
      ))}
    </ul>
  );
}

function DecisionRow({
  agent,
  request,
  now,
  onOpen,
}: {
  readonly agent: AssistantAgent;
  readonly request: AssistantAgentRequest;
  readonly now: number;
  readonly onOpen: (conversationId: string) => void;
}) {
  useUiTranslation();
  const left = timeLeft(request.expires_at, now);
  return (
    <li className={cn(ASSISTANT_BOX, "relative flex items-center gap-3.5 overflow-hidden px-4 py-3.5")}>
      <AgentAvatar agent={agent} size="lg" />
      <div className="min-w-0 flex-1">
        <p className="truncate type-card-title text-foreground">{request.summary}</p>
        <p className="truncate type-body text-muted-foreground">
          {agentTitle(agent)}
          {request.service_slug ? <> · {request.service_slug}</> : null}
          {left ? (
            <>
              {" · "}
              <span className="whitespace-nowrap type-row-title text-ask">
                <span aria-hidden="true" className="mr-1.5 mb-0.5 inline-block h-1.5 w-1.5 rounded-full bg-ask-dot align-middle" />
                {left}
              </span>
            </>
          ) : null}
        </p>
      </div>
      <AssistantButton
        size="sm"
        aria-label={translateUi("Review {{value1}}'s request: {{value2}}", { value1: agentTitle(agent), value2: request.summary })}
        onClick={() => onOpen(request.conversation_id)}
      >
        {translateUi("Review")}
        <ArrowRight aria-hidden="true" />
      </AssistantButton>
    </li>
  );
}

/**
 * "While you were away": each specialist's latest reply or current work.
 * By default it also lists requests; Home shows those under "Needs a
 * decision" instead and passes `requests={false}`.
 */
export function AwayList({
  agents,
  onOpenAgent,
  onOpenConversation,
  requests = true,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly onOpenAgent: (agent: AssistantAgent) => void;
  readonly onOpenConversation: (conversationId: string) => void;
  readonly requests?: boolean;
}) {
  useUiTranslation();
  const items = awayItems(agents).filter((item) => requests || item.kind !== "request");
  const [shown, setShown] = useState(AWAY_PREVIEW);
  if (!items.length) {
    return (
      <Quiet>{translateUi("All caught up. Replies and requests from your specialists show up here.")}</Quiet>
    );
  }
  return (
    <div className={ASSISTANT_LIST}>
      <ul className="[&>*+*]:border-t [&>*+*]:border-line">
        {items.slice(0, shown).map((item) => (
          <li key={item.key} className="flex items-center gap-3 px-4 py-[13px]">
            <AgentAvatar agent={item.agent} size="lg" />
            <div className="min-w-0 flex-1">
              <p className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                <span className="type-assistant-row-title text-foreground">{agentTitle(item.agent)}</span>
                {item.kind === "request" ? (
                  <span className="rounded-full bg-ask-soft px-2 type-badge text-ask">{translateUi("Needs a decision")}</span>
                ) : (
                  <span className="flex items-center gap-1.5 type-secondary text-muted-foreground">
                    <AgentStatusDot status={item.agent.status} />
                    {translateUi(AGENT_STATUS_LABEL[item.agent.status])}
                    <span aria-hidden="true">·</span>
                    {formatRelativeTime(item.at)}
                  </span>
                )}
              </p>
              <p className="line-clamp-2 type-body text-muted-foreground">
                {item.kind === "request" ? item.request.summary : item.text}
              </p>
            </div>
            {item.kind === "request" ? (
              <AssistantButton
                size="sm"
                aria-label={translateUi("Review {{value1}}'s request: {{value2}}", { value1: agentTitle(item.agent), value2: item.request.summary })}
                onClick={() => onOpenConversation(item.request.conversation_id)}
              >{translateUi("Review")}</AssistantButton>
            ) : (
              <AssistantButton
                variant="text"
                aria-label={translateUi("Open {{value1}}", { value1: agentTitle(item.agent) })}
                onClick={() => onOpenAgent(item.agent)}
              >{translateUi("Open")}</AssistantButton>
            )}
          </li>
        ))}
      </ul>
      {items.length > AWAY_PREVIEW ? (
        <MoreButton onClick={() => setShown(shown < items.length ? shown + AWAY_PREVIEW : AWAY_PREVIEW)}>
          {shown < items.length ? translateUi("and {{value1}} more", { value1: items.length - shown }) : translateUi("Show less")}
        </MoreButton>
      ) : null}
    </div>
  );
}
