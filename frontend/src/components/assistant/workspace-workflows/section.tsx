import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Section } from "@/hooks/use-workflows";
import { AssistantButton as Button } from "../ui/button";

export function SectionState({ section, label }: { section: Section; label: string }) {
  if (!section) return null;
  return section.loading ? <p role="status">{label} · {t("Loading…")}</p> :
    <p role="alert">{label} · {section.unavailable ? t("Workflows are not available here.") : t("Couldn’t load workflows.")}{" "}
      <Button variant="quiet" onClick={section.retry}>{t("Retry")}</Button>
    </p>;
}
