import { SquarePen } from "lucide-react";
import { AgentAvatar, type AvatarAgent } from "@/components/assistant/nyxbot-agent-avatar";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { AssistantButton } from "./ui/button";

/**
 * A chat with no messages yet (DESIGN.md "Chat heading"): who it talks to,
 * what that agent can do, and a button that goes to the message box. Without
 * `onWrite` nobody can write here, so it only says there are no messages.
 */
export function NewChatEmptyState({ agent, name, onWrite }: {
  readonly agent?: AvatarAgent;
  readonly name: string;
  readonly onWrite?: () => void;
}) {
  useUiTranslation();
  return (
    <div data-new-chat-empty="" className="flex max-w-[46ch] flex-col items-center gap-2 text-center">
      {agent ? <AgentAvatar agent={agent} size="lg" /> : null}
      <h2 className="mt-2 type-assistant-section text-foreground [overflow-wrap:anywhere]">
        {onWrite ? translateUi("New chat with {{value1}}", { value1: name }) : translateUi("No messages yet")}
      </h2>
      {onWrite ? (
        <>
          <p className="type-body text-muted-foreground">
            {agent?.kind === "specialist"
              ? translateUi("Talk to {{value1}} directly. It handles your request itself, remembers across its threads, and tells you if it needs access you have not granted.", { value1: name })
              : translateUi("Ask a question or describe a task. NyxBot can use your connected services, set up new ones and check approvals.")}
          </p>
          <AssistantButton className="mt-2" onClick={onWrite}>
            <SquarePen aria-hidden="true" />{translateUi("Write a message")}
          </AssistantButton>
        </>
      ) : null}
    </div>
  );
}
