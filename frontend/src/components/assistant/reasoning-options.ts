import { translateUi } from "@/i18n/use-ui-translation";
import type { NyxAgentModel } from "@/schemas/assistant-nyxagent";

export function effortLabel(effort: string) {
  switch (effort) {
    case "none": return translateUi("None");
    case "low": return translateUi("Low");
    case "medium": return translateUi("Medium");
    case "high": return translateUi("High");
    case "xhigh": return translateUi("Extra high");
    case "max": return translateUi("Max");
    default: return effort;
  }
}

export function reasoningOptions(model?: NyxAgentModel, saved?: string | null) {
  const efforts = model?.supported_reasoning_efforts;
  const fallback = model?.default_reasoning_effort;
  if (!model?.id.startsWith("nyxagent/") || !fallback || !efforts?.includes(fallback)) return;
  const choice = saved && efforts.includes(saved) ? saved : null;
  return {
    choice,
    summary: effortLabel(choice ?? fallback),
    readOnly: efforts.length === 1 || !model.available,
    options: [
      { value: null, label: translateUi("Use model default") },
      ...efforts.map(value => ({
        value,
        label: value === fallback
          ? translateUi("{{effort}} (default)", { effort: effortLabel(value) })
          : effortLabel(value),
      })),
    ],
  };
}
