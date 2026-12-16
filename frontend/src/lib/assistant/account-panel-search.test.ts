import { describe, expect, it } from "vitest";
import { billingSearchSchema } from "@/schemas/billing";
import { billingPanelSearch, parseAccountPanelSearch, withAccountPanelSearch, withoutAccountPanel } from "./account-panel-search";
import { parseAssistantSearch } from "./search";

describe("account panel search", () => {
  it.each([undefined, null, "invalid", ["billing"], 1])("ignores invalid panel %s", (panel) => {
    expect(parseAccountPanelSearch({ panel, panelTab: "security" })).toEqual({});
  });
  it("uses shared settings validation and drops unknown sections", () => {
    expect(parseAccountPanelSearch({ panel: "settings", panelTab: "security", tab: "logins" })).toEqual({ panel: "settings", panelTab: "security" });
    expect(parseAccountPanelSearch({ panel: "settings", panelTab: "invalid" })).toEqual({ panel: "settings" });
    expect(parseAccountPanelSearch({ panel: "settings", panelTab: ["security"] })).toEqual({ panel: "settings" });
  });
  it("delegates every billing field to its schema exactly", () => {
    const billing = { ownerId: "22222222-2222-4222-8222-222222222222", tab: "usage", period: "7d", service: " legacy ", services: [" a ", "a", "b", null, ""], action: "topup" };
    const panel = parseAccountPanelSearch({ panel: "billing", panelOwnerId: billing.ownerId, panelTab: billing.tab, panelPeriod: billing.period, panelService: billing.service, panelServices: billing.services, panelAction: billing.action });
    expect(billingPanelSearch(panel)).toEqual(billingSearchSchema.parse(billing));
    expect(parseAccountPanelSearch({ panel: "billing", panelTab: "security", panelPeriod: "bad", panelAction: "bad", panelServices: "a" })).toEqual({ panel: "billing" });
  });
  it.each(["service", "operation", "model", "agent", "layer", "metric"])("round-trips %s for both Billing routes", (usageGroup) => {
    const panel = parseAccountPanelSearch({ panel: "billing", panelUsageGroup: usageGroup });
    expect(panel.panelUsageGroup).toBe(usageGroup);
    expect(billingPanelSearch(panel)).toEqual(billingSearchSchema.parse({ usageGroup }));
  });
  it.each([undefined, "unknown", "", ["model"], 1])("drops invalid Usage grouping %j", (usageGroup) => {
    expect(billingSearchSchema.parse({ usageGroup }).usageGroup).toBeUndefined();
    expect(parseAccountPanelSearch({ panel: "billing", panelUsageGroup: usageGroup })).toEqual({ panel: "billing" });
  });
  it("preserves route-owned keys and mock through composition and removal", () => {
    const search = { panelOwnerId: "22222222-2222-4222-8222-222222222222", tab: "logins", machine: "n", mock: "1", panel: "billing", panelTab: "usage", panelPeriod: "7d", panelServices: ["a"], panelAction: "topup" };
    const parsed = withAccountPanelSearch((raw) => ({ tab: raw.tab, machine: raw.machine }))(search);
    expect(parsed).toMatchObject({ tab: "logins", machine: "n", mock: 1, panel: "billing", panelTab: "usage" });
    expect(withoutAccountPanel({ ...parsed })).toEqual({ tab: "logins", machine: "n", mock: 1 });
    expect(parseAssistantSearch({ c: "chat", draft: true, agent: "agent", g: "group", mock: 1, panel: "nyxbot" })).toEqual({ c: "chat", draft: true, agent: "agent", g: "group", mock: 1, panel: "nyxbot" });
  });
});

it.each([undefined, null, "", "tasks/", "/tasks", "unknown", "TASKS", ["tasks"], 1, "permissions%2Fspecialists"])("drops malformed or unknown NyxBot section %j", (panelTab) => {
  expect(parseAccountPanelSearch({ panel: "nyxbot", panelTab })).toEqual({ panel: "nyxbot" });
});

it("preserves every typed NyxBot section and ignores unnamespaced tabs", async () => {
  const { NYXBOT_SETTINGS_SECTIONS } = await import("./nyxbot-settings-sections");
  for (const panelTab of NYXBOT_SETTINGS_SECTIONS) {
    expect(parseAccountPanelSearch({ panel: "nyxbot", panelTab, tab: "security" })).toEqual({ panel: "nyxbot", panelTab });
  }
});

it("keeps a surviving ancestor for a removed or unknown NyxBot descendant", () => {
  for (const panelTab of ["tasks/extra", "tasks/specialists", "tasks/groups"])
    expect(parseAccountPanelSearch({ panel: "nyxbot", panelTab })).toEqual({ panel: "nyxbot", panelTab: "tasks" });
});

it("preserves organization limits and normalizes its unknown descendants", () => {
  for (const panelTab of ["tasks/organizations", "tasks/organizations/extra"]) {
    expect(parseAccountPanelSearch({ panel: "nyxbot", panelTab })).toEqual({ panel: "nyxbot", panelTab: "tasks/organizations" });
  }
});
