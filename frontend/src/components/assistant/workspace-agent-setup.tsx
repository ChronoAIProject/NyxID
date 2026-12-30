import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Agent } from "@/schemas/assistant_workspaces";

function effortLabel(value: string) {
  switch (value) {
    case "low": return t("Low");
    case "medium": return t("Medium");
    case "high": return t("High");
    case "xhigh": return t("Extra high");
    case "max": return t("Maximum");
    default: return value;
  }
}

function permissionLabel(value: NonNullable<Agent["runs_with"]>["permission"]) {
  switch (value) {
    case "ask": return t("Ask every time");
    case "auto": return t("Auto");
    case "full_access": return t("Full access");
    case "read_only": return t("Read only");
  }
}

export function AgentSetup({ setup, name }: { setup: Agent["runs_with"]; name?: string }) {
  if (!setup) return null;
  const parts = [
    setup.default_model ? t("Default model") : setup.model,
    setup.effort && effortLabel(setup.effort),
    permissionLabel(setup.permission),
  ].filter(Boolean);
  if (!parts.length) return null;
  const text = name ? [name, ...parts].join(" · ") : parts.join(" · ");
  return <bdi className="block min-w-0 truncate type-secondary text-text-tertiary" title={text}>{text}</bdi>;
}
