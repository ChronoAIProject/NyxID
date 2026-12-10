import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render as renderView, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { toast } from "sonner";
import { AddRouteDialog, ChannelBotDetailPage } from "./channel-bot-detail";

function render(element: React.ReactElement) {
  const client = new QueryClient();
  client.setQueryData(["channel-guest-setup", "bot", false], { available: false, enabled: false, bot_revision: 0 });
  return renderView(element, {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
}

const { refetch, apiKeys, queryState, create, verify, botFixture, health } = vi.hoisted(() => ({
  health: vi.fn(),
  refetch: vi.fn(),
  apiKeys: vi.fn(),
  queryState: { error: null as Error | null, routes: [] as Record<string, unknown>[], keys: [] as Record<string, unknown>[] },
  create: vi.fn(),
  verify: vi.fn(),
  botFixture: { platform: "lark", owner: "org-1", status: "active", role: "member", canManage: undefined as boolean | undefined },
}));
vi.mock("@/hooks/use-api-keys", () => ({
  useApiKeys: (scope: unknown) => {
    apiKeys(scope);
    return { data: queryState.keys, isLoading: false, error: queryState.error, refetch };
  },
}));
vi.mock("@/hooks/use-channel-conversations", () => ({
  useChannelConversation: (id: string) => ({ data: queryState.routes.find((route) => route.id === id) }),
  useUpdateChannelConversation: () => ({ mutate: vi.fn() }),
  useChannelConversations: () => ({ data: queryState.routes }),
  useDeleteChannelConversation: () => ({ mutateAsync: vi.fn() }),
  useCreateChannelConversation: () => ({ mutate: create, isPending: false }),
}));
vi.mock("@/components/layout/dashboard-layout", () => ({
  useBreadcrumbLabel: vi.fn(),
}));

beforeEach(() => {
  vi.clearAllMocks();
  queryState.error = null;
  queryState.routes = [];
  queryState.keys = [];
  Object.assign(botFixture, { platform: "lark", owner: "org-1", status: "active", role: "member", canManage: undefined });
  verify.mockReset().mockReturnValue({ mutateAsync: vi.fn() });
  health.mockReturnValue({ data: {
    platform: botFixture.platform, recommended_action: "verify",
    recommended_action_text: "Check the destination of this group’s route in Conversation Routes.",
    can_write: false,
    diagnostics: {
      last_inbound_outcome: { code: "telegram_group_route_outside_source", at: "2026-11-27T07:42:56Z" },
    },
  } });
});

it("loads the bot owner's keys and disables submission with no eligible keys", () => {
  render(
    <AddRouteDialog
      open
      onOpenChange={vi.fn()}
      botId="bot"
      ownerOrgId="org-1"
      ownerLabel="ChronoAI"
      isTelegramManager={false}
    />,
  );
  expect(apiKeys).toHaveBeenCalledWith({ orgId: "org-1" });
  expect(screen.getByRole("button", { name: "Add Route" })).toBeDisabled();
  expect(screen.getByText(/No agent keys exist/)).toBeInTheDocument();
  expect(create).not.toHaveBeenCalled();
});

it("matches same-name Add Route options to the key selected in guest access", async () => {
  const user = userEvent.setup();
  Object.assign(botFixture, { platform: "telegram", role: "admin" });
  const firstId = "2a4efb19-b237-4269-8d85-143678c3e319";
  const selectedId = "2a4efb19-b522-4f04-9be3-d40bab7891d4";
  queryState.keys = [firstId, selectedId].map((id) => ({
    id, key_prefix: "nyxid_ag", name: "Shared agent", platform: "generic",
    is_active: true, callback_url: "https://agent.example/callback",
  }));
  queryState.routes = [{
    id: "route", platform_conversation_id: "123", platform_conversation_type: "private",
    is_active: true, agent_api_key_id: selectedId,
  }];
  render(<ChannelBotDetailPage />);
  expect(screen.getByRole("cell", { name: `Shared agent · ${selectedId}` })).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Add Route" }));
  await user.click(screen.getByRole("combobox", { name: "Agent (API Key)" }));
  expect(screen.getByRole("option", { name: `Shared agent · ${firstId} (generic)` })).toBeEnabled();
  await user.click(screen.getByRole("option", { name: `Shared agent · ${selectedId} (generic)` }));
  expect(screen.getByRole("combobox", { name: "Agent (API Key)" })).toHaveTextContent(selectedId);
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  await user.click(screen.getByRole("button", { name: "Actions" }));
  await user.click(screen.getByRole("menuitem", { name: "Route guest access" }));
  expect(screen.getByRole("combobox", { name: "Agent key" })).toHaveTextContent(selectedId);
});

it("has a working retry control when key loading fails", () => {
  queryState.error = new Error("offline");
  render(
    <AddRouteDialog
      open
      onOpenChange={vi.fn()}
      botId="bot"
      ownerOrgId="org-1"
      ownerLabel="ChronoAI"
      isTelegramManager={false}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(refetch).toHaveBeenCalledOnce();
  expect(screen.getByRole("button", { name: "Add Route" })).toBeDisabled();
});

vi.mock("@/hooks/use-runtime-config", () => ({
  useRuntimeConfig: () => ({ data: { api_base_url: "https://nyx.example" } }),
}));
vi.mock("@/hooks/use-channel-platforms", () => ({
  useChannelPlatformViews: () => ({
    getPlatform: (id: string) => ({ label: id === "discord" ? "Discord" : "Slack", webhookDocs: null, activities: [], fields: [] }),
  }),
}));

it("explains Gateway activation and optional Discord interactions without generic webhook directions", async () => {
  const { WebhookSetupChecklist } = await import("./channel-bot-detail");
  render(<WebhookSetupChecklist bot={{ id: "bot", platform: "discord", status: "pending_webhook" } as import("@/types/channels").ChannelBotDetail} />);
  expect(screen.getByText("Finish Discord setup")).toBeInTheDocument();
  expect(screen.getByText(/Ordinary chat arrives through the Gateway connection/)).toHaveTextContent("first authenticated message activates the bot");
  expect(screen.getByText("Interactions Endpoint URL (optional)")).toBeInTheDocument();
  expect(screen.getByText(/For slash commands\/components, paste this into Discord Developer Portal/)).toBeInTheDocument();
  expect(screen.queryByText(/Event Subscriptions \/ webhook settings/)).not.toBeInTheDocument();
  expect(screen.queryByText("Finish webhook setup")).not.toBeInTheDocument();
});

it("keeps the existing webhook setup instructions for other platforms", async () => {
  const { WebhookSetupChecklist } = await import("./channel-bot-detail");
  render(<WebhookSetupChecklist bot={{ id: "bot", platform: "slack", status: "pending_webhook" } as import("@/types/channels").ChannelBotDetail} />);
  expect(screen.getByText("Finish webhook setup")).toBeInTheDocument();
  expect(screen.getByText(/Slack's Event Subscriptions \/ webhook settings/)).toBeInTheDocument();
});

it("distinguishes Lark's callback challenge from activation and uninspected scopes", async () => {
  const { WebhookSetupChecklist } = await import("./channel-bot-detail");
  render(<WebhookSetupChecklist bot={{ id: "bot", platform: "lark", status: "pending_webhook", permission_setup_url: "https://example.com/permissions" } as import("@/types/channels").ChannelBotDetail} />);
  expect(screen.getByText("Finish Lark / Feishu setup")).toBeVisible();
  expect(screen.getByText(/The URL challenge checks callback reachability only/)).toHaveTextContent("does not activate the bot or verify a member");
  expect(screen.getByText(/Not inspected by NyxID/)).toBeVisible();
});


it("does not call legacy app credentials missing after a successful check", async () => {
  const { WebhookSetupChecklist } = await import("./channel-bot-detail");
  render(<WebhookSetupChecklist bot={{ id: "bot", platform: "lark", status: "pending_webhook", app_secret_configured: false, last_verification: { status: "verified" } } as import("@/types/channels").ChannelBotDetail} />);
  expect(screen.getByText("App credentials verified. Callback and member verification are separate.")).toBeVisible();
  expect(screen.queryByText(/If credentials are missing/)).not.toBeInTheDocument();
});


vi.mock("@tanstack/react-router", () => ({
  useParams: () => ({ botId: "org-bot" }),
  useNavigate: () => vi.fn(),
  Link: ({ children }: { children: ReactNode }) => <>{children}</>,
}));
vi.mock("@/hooks/use-orgs", () => ({
  useOrgs: () => ({ data: [{ id: "org-1", display_name: "Team", your_role: botFixture.role }] }),
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (state: { user: { id: string } }) => unknown) => select({ user: { id: "member" } }),
}));
vi.mock("@/hooks/use-channel-bots", () => ({
  useChannelBot: () => ({ data: {
    id: "org-bot", user_id: botFixture.owner, platform: botFixture.platform, label: "Team helper",
    created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
    can_manage: botFixture.canManage, status: botFixture.status, platform_bot_username: "team_helper", conversations_count: 7,
    setup_instructions: ["Existing admin setup details"],
  }, isLoading: false }),
  useChannelBotHealth: (id: string) => health(id),
  useResubscribeChannelBot: () => ({}),
  useDeleteChannelBot: () => ({ mutateAsync: vi.fn() }),
  useVerifyChannelBot: () => verify(),
  useUpdateChannelBot: () => ({ mutateAsync: vi.fn() }),
}));
vi.mock("@/hooks/use-channel-activities", () => ({
  useChannelActivities: () => ({ data: undefined }),
}));


it("uses membership for read-only settings with main's detail response and no can_write field", () => {
  render(<ChannelBotDetailPage />);
  expect(screen.getByText("An organization admin can change these settings.")).toBeVisible();
  expect(screen.queryByRole("region", { name: "Channel health" })).not.toBeInTheDocument();
  expect(apiKeys).toHaveBeenCalledWith({ orgId: "org-1", enabled: false });
  expect(screen.queryByRole("button", { name: /Delete Bot|Add Route|Verify/i })).not.toBeInTheDocument();
});

vi.mock("@/components/shared/ownership-transfer-card", () => ({ OwnershipTransferCard: () => null }));

it.each([
  ["pending_webhook", "credentials", "Credentials verified. Bot status: Pending Webhook."],
  ["active", "credentials", "Credentials verified. Bot status: Active."],
  ["active", undefined, "Check complete. See bot details for the current status."],
] as const)("reports the Discord verification result for %s with scope %s", async (status, scope, message) => {
  Object.assign(botFixture, { platform: "discord", owner: "member", status: "pending_webhook" });
  const result = { id: "org-bot", verification_scope: scope, status, webhook_registered: !scope };
  const mutateAsync = vi.fn().mockResolvedValue(result);
  verify.mockReturnValue({ mutateAsync, isSuccess: true, variables: result.id, data: result });
  const success = vi.spyOn(toast, "success");
  render(<ChannelBotDetailPage />);
  fireEvent.click(screen.getByRole("button", { name: "Verify Bot" }));
  await waitFor(() => expect(success).toHaveBeenCalledWith(message));
  expect(screen.getByText(message)).toBeVisible();
});


it.each(["telegram", "telegram-new"])("shows connection health to the personal owner for %s", (platform) => {
  Object.assign(botFixture, { platform, owner: "member" });
  render(<ChannelBotDetailPage />);
  expect(health).toHaveBeenCalledWith("org-bot");
  expect(screen.getByText("Needs attention")).toBeVisible();
  expect(screen.getByText("Last inbound outcome")).toBeVisible();
  expect(screen.getByText(/telegram_group_route_outside_source at/)).toBeVisible();
  expect(screen.getByText("Check the destination of this group’s route in Conversation Routes.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Verify Bot" })).toBeVisible();
});

it("shows an org admin the route warning in both route layouts before inbound traffic", () => {
  Object.assign(botFixture, { platform: "telegram", role: "admin" });
  queryState.routes = [{
    id: "group-route", platform_conversation_id: "-100200", platform_conversation_type: "group",
    is_active: true, agent_api_key_id: "gateway-key", route_warning: "telegram_group_route_outside_source",
  }];
  health.mockReturnValue({ data: { platform: "telegram", can_write: true,
    recommended_action: "none", recommended_action_text: "Webhook registered.", diagnostics: {} } });
  render(<ChannelBotDetailPage />);
  expect(screen.getAllByText("Outside the connected NyxBot source")).toHaveLength(2);
  expect(screen.getByRole("region", { name: "Channel health" })).toBeVisible();
  expect(screen.queryByText("Last inbound outcome")).toBeNull();
});

vi.mock("@/components/channels/meta-customer-setup", () => ({ MetaCustomerSetup: () => null }));

it.each(["messenger", "instagram"])("guides manual %s credential repair according to the delivery hold", (platform) => {
  Object.assign(botFixture, { platform, owner: "member", status: "suspended" });
  const page = render(<ChannelBotDetailPage />);
  expect(screen.getByText(/nyxid channel-bot delivery org-bot --resume/)).toBeVisible();
  botFixture.status = "pending_webhook";
  page.rerender(<ChannelBotDetailPage />);
  expect(screen.queryByText(/nyxid channel-bot delivery org-bot --resume/)).toBeNull();
  expect(screen.getByText(/Run Verify Bot to check the saved credentials/)).toBeVisible();
});

it("uses the server read-only projection before organization metadata arrives", () => {
  Object.assign(botFixture, { role: "admin", canManage: false });
  render(<ChannelBotDetailPage />);
  expect(screen.getByText("An organization admin can change these settings.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Verify Bot" })).toBeNull();
  expect(screen.queryByText("Existing admin setup details")).toBeNull();
});
