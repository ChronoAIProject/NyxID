import { AssistantShell } from "./assistant-shell";
import { AssistantEngineSidebar } from "./assistant-engine-sidebar";
import { Link, useNavigate } from "@tanstack/react-router";
import { useFeature } from "@/hooks/use-feature-flag";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { Button } from "@/components/ui/button";

export function UnavailableChat() {
  const { t } = useUiTranslation();
  const nyxAgent = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const direct = useFeature(FEATURE_FLAG.DIRECT_CHAT_ENGINE);
  const navigate = useNavigate();
  const enabled = nyxAgent || direct;
  const title = t("Chat unavailable here");
  return (
    <AssistantShell
      title={title}
      contentTitle
      sidebar={
        <AssistantEngineSidebar
          conversations={[]}
          activeConversationId={undefined}
          onNewChat={enabled ? () => void navigate({ to: "/assistant", search: { draft: true } }) : undefined}
          onSelect={(c) => void navigate({ to: "/assistant", search: { c } })}
          onDelete={async () => undefined}
        />
      }
    >
      <div className="flex h-full flex-col items-center justify-center gap-4">
        <h1 className="type-assistant-section">{title}</h1>
        <Button asChild>
          {enabled ? (
            <Link to="/assistant" search={{ draft: true }} replace>{t("New chat")}</Link>
          ) : (
            <Link to="/dashboard">{t("Open Studio")}</Link>
          )}
        </Button>
      </div>
    </AssistantShell>
  );
}
