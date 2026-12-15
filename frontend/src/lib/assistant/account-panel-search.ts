import { accountSettingsSections } from "@/lib/account-settings-sections";
import { parseNyxBotSettingsSection } from "./nyxbot-settings-sections";
import { billingSearchSchema } from "@/schemas/billing";
import { notificationFilter } from "@/schemas/assistant-notifications";

export { ASSISTANT_SHELL_ROUTES, isAssistantShellRoute, type AssistantShellRoute } from "./shell-routes";
/** `notifications` opens the feed sheet; its `panelTab` is the filter chip (all is implicit). */
export type AccountPanel = "settings" | "billing" | "nyxbot" | "notifications";
export interface AccountPanelSearch {
  panel?: AccountPanel;
  panelTab?: string;
  panelSection?: string;
  panelPeriod?: ReturnType<typeof billingSearchSchema.parse>["period"];
  panelUsageGroup?: ReturnType<typeof billingSearchSchema.parse>["usageGroup"];
  panelService?: string;
  panelServices?: string[];
  panelAction?: "topup";
  panelOwnerId?: string;
}
export type AccountPanelParams = Omit<AccountPanelSearch, "panel">;
export const ACCOUNT_PANEL_KEYS = [
  "panel", "panelTab", "panelSection", "panelPeriod", "panelUsageGroup", "panelService", "panelServices", "panelAction", "panelOwnerId",
] as const;

export const validateSettingsSearch = (search: Record<string, unknown>): { tab?: string } => ({
  ...(typeof search.tab === "string" ? { tab: search.tab } : {}),
});

export function billingPanelSearch(search: AccountPanelSearch) {
  return billingSearchSchema.parse({
    tab: search.panelTab,
    section: search.panelSection,
    period: search.panelPeriod,
    usageGroup: search.panelUsageGroup,
    service: search.panelService,
    services: search.panelServices,
    action: search.panelAction,
    ownerId: search.panelOwnerId,
  });
}

export function parseAccountPanelSearch(search: Record<string, unknown>): AccountPanelSearch {
  if (search.panel === "settings") {
    const section = accountSettingsSections.normalize(search.panelTab);
    return { panel: "settings", ...(section ? { panelTab: section } : {}) };
  }
  if (search.panel === "nyxbot") {
    const section = parseNyxBotSettingsSection(search.panelTab);
    return { panel: "nyxbot", ...(section ? { panelTab: section } : {}) };
  }
  if (search.panel === "notifications") {
    const filter = notificationFilter(search.panelTab);
    return { panel: "notifications", ...(filter && filter !== "all" ? { panelTab: filter } : {}) };
  }
  if (search.panel !== "billing") return {};
  const billing = billingSearchSchema.parse({
    tab: search.panelTab, section: search.panelSection, period: search.panelPeriod, usageGroup: search.panelUsageGroup,
    service: search.panelService, services: search.panelServices, action: search.panelAction, ownerId: search.panelOwnerId,
  });
  return {
    panel: "billing",
    ...(billing.ownerId !== undefined ? { panelOwnerId: billing.ownerId } : {}),
    ...(billing.section !== undefined ? { panelSection: billing.section } : {}),
    ...(billing.tab !== undefined ? { panelTab: billing.tab } : {}),
    ...(billing.period !== undefined ? { panelPeriod: billing.period } : {}),
    ...(billing.usageGroup !== undefined ? { panelUsageGroup: billing.usageGroup } : {}),
    ...(billing.service !== undefined ? { panelService: billing.service } : {}),
    ...(billing.services !== undefined ? { panelServices: billing.services } : {}),
    ...(billing.action !== undefined ? { panelAction: billing.action } : {}),
  };
}

export function withoutAccountPanel(search: Record<string, unknown>) {
  const next = { ...search };
  for (const key of ACCOUNT_PANEL_KEYS) delete next[key];
  return next;
}

export function withAccountPanelSearch<T extends object>(parse: (search: Record<string, unknown>) => T) {
  return (search: Record<string, unknown>): T & AccountPanelSearch & { mock?: 1 } => ({
    ...parse(search),
    ...(search.mock === 1 || search.mock === "1" ? { mock: 1 as const } : {}),
    ...parseAccountPanelSearch(search),
  });
}
