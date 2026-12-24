import { Link } from "@tanstack/react-router";
import { useFeature } from "@/hooks/use-feature-flag";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { Button } from "@/components/ui/button";

export function UnavailableChat() {
  const { t } = useUiTranslation();
  const nyxAgent = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const direct = useFeature(FEATURE_FLAG.DIRECT_CHAT_ENGINE);
  return (
    <main className="flex h-full flex-col items-center justify-center gap-4">
      <h1 className="type-assistant-section">{t("Chat unavailable here")}</h1>
      <Button asChild>
        {nyxAgent || direct ? (
          <Link to="/assistant" search={{ draft: true }} replace>{t("New chat")}</Link>
        ) : (
          <Link to="/">{t("Go to homepage")}</Link>
        )}
      </Button>
    </main>
  );
}
