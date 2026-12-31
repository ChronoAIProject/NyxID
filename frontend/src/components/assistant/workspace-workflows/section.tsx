import { translateUi as t } from "@/i18n/use-ui-translation";
import { retryable, workflowMessage, type Section } from "@/hooks/use-workflows";
import { AssistantButton as Button } from "../ui/button";

export function SectionState({ section, label }: { section: Section; label: string }) {
  if (!section) return null;
  return section.loading ? <p role="status">{label} · {t("Loading…")}</p> :
    <p role="alert">{label} · {workflowMessage(section.error)}{" "}
      {retryable(section.error) && <Button variant="quiet" onClick={section.retry}>{t("Retry")}</Button>}
    </p>;
}
