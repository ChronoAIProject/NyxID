export const ASSISTANT_LAYOUT_ID = "assistantLayout";

export const ASSISTANT_SHELL_ROUTES = [
  "/assistant",
  "/assistant/learn",
  "/assistant/plugins",
  "/assistant/approvals",
  "/assistant/automations",
  "/assistant/machines",
  "/assistant/workspaces",
  "/assistant/workspaces/share",
  "/assistant/workspaces/agent",
  "/assistant/machines/new",
  "/assistant/machines/pair",
] as const;
export type AssistantShellRoute = (typeof ASSISTANT_SHELL_ROUTES)[number];

export function isAssistantShellRoute(path: string): path is AssistantShellRoute {
  return ASSISTANT_SHELL_ROUTES.some((route) => route === path);
}

