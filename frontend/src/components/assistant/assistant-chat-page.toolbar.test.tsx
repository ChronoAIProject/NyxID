vi.mock("./composer-editor", () => import("./composer-editor.test-support"));
import { appI18n } from "@/i18n";
import { voicePreferences } from "@/test/voice-fixture";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  render,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { NyxAgentAssistantChatPage } from "./assistant-chat-page";
import { useAuthStore } from "@/stores/auth-store";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import type { NyxAgentAccessMode, NyxAgentAcknowledgement } from "@/schemas/assistant-nyxagent";

const state = vi.hoisted(() => ({
  search: {} as Record<string, unknown>,
  streaming: false,
  interruption: undefined as string | undefined,
  destroyed: false,
  orgViewer: false,
  historyError: undefined as string | undefined,
  refreshHistory: vi.fn(async () => undefined),
  mode: "nyxmode" as NyxAgentAccessMode,
  override: null as NyxAgentAccessMode | null,
  staleCard: false,
  approvalDeadline: "2099-01-01T00:00:00Z",
  approvalDestination: undefined as "originating_owner_chat" | undefined,
  approvalOperation: "Update sheet",
  approvalStatus: undefined as "pending" | "approved" | "cancelled" | undefined,
  expiredCard: false,
  liveCards: [] as NyxAgentAcknowledgement[],
  shared: false,
  consentPending: false,
  send: vi.fn(async () => undefined),
  decideAcknowledgement: vi.fn(async (): Promise<void> => undefined),
  agentLoaded: true,
  desktop: true,
  voice: false,
  savedVoice: true,
  voiceMounts: 0,
  voiceEnds: 0,
  workspaceReview: false,
  desktops: vi.fn(() => []),
  capabilities: vi.fn(async () => ({ steer: null })),
  models: vi.fn(() => ({ data: [{ id: "nyxagent/chat", label: "chat", available: true }], isPending: false })),
}));
const agent = {
  id: "11111111-1111-4111-8111-111111111111",
  kind: "nyxbot",
  name: "NyxBot",
  status: "active",
};
const conversation = {
  id: `nyxa-${"1".repeat(32)}`,
  model: "nyxagent/chat",
  agent,
  active_turn: null,
};
function currentConversation() {
  if (state.workspaceReview) return { ...conversation, workspace_review: true, agent: { ...agent, id: "22222222-2222-4222-8222-222222222222", kind: "specialist", name: "haiku-critic" } };
  return state.shared
    ? { ...conversation, agent: { ...agent, kind: "specialist", name: "researcher" } }
    : conversation;
}
const staleCard: NyxAgentAcknowledgement = {
  id: "old-card", kind: "action", status: "pending", summary: "Publish legacy draft", decider: "user", decided_by: null,
  reason: null, service_slug: null, service_name: null, tool_name: "nyxid__draft_agent_skill",
  created_at: "2026-10-14T00:00:00Z", decided_at: null, expires_at: "2099-10-14T00:15:00Z",
};
const approvalMessage = {
  id: "nyxagent-approval:append", role: "system", content: "Append one row",
  status: "complete", timestamp: 1,
};
vi.mock("@tanstack/react-router", async (original) => ({
  ...await original<typeof import("@tanstack/react-router")>(),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (value: unknown) => unknown }) => select({ location: { pathname: "/assistant", search: state.search } }),
}));
vi.mock("@/hooks/use-feature-flag", () => ({
  useFeature: (name: string) => name === "assistant:voice" && state.voice,
}));
vi.mock("@/hooks/use-media-query", () => ({ useMediaQuery: () => state.desktop }));
vi.mock("@/hooks/use-nyxbot-agents", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/hooks/use-nyxbot-agents")>(),
  useNyxBotAgents: () => ({ data: state.agentLoaded ? { agents: [{ ...agent, channels: [], status: state.destroyed ? "destroyed" : "idle", can_use: !state.destroyed, access_mode_override: state.override, ...(state.orgViewer ? { owner_kind: "org", can_maintain: false } : {}), ...(state.shared ? { kind: "specialist", name: "researcher", share_role: "user" } : {}) }] } : undefined }),
  selectedAgentOf: (rows?: unknown[]) => rows?.[0],
  nyxBotOf: (rows?: unknown[]) => rows?.[0],
  useNyxBotSettings: () => ({ data: { access_mode: state.mode, voice: state.savedVoice ? voicePreferences : null } }),
  useUpdateNyxBotSettings: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useNyxAgentModels: state.models,
  useChangeNyxAgentModel: () => ({ isPending: false, mutateAsync: vi.fn() }),
}));
vi.mock("@/hooks/use-nyxbot-groups", () => ({ useNyxBotGroups: () => ({ data: [] }) }));
vi.mock("@/hooks/use-shared-agents", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/hooks/use-shared-agents")>(),
  useSharedConsents: () => ({
    error: null,
    data: { consents: state.consentPending ? [{
      id: "connection-consent", connection_id: "own-connection", catalog_service_id: "report-service",
      connection_name: "Reports", operation: "Read report", conversation_id: conversation.id,
      decision: "pending", expires_at: null, scope: "request",
    }] : [] },
  }),
}));
vi.mock("@/hooks/use-assistant-nyxagent", () => ({ useNyxAgentAssistantChat: () => ({
  conversation: state.search.c ? currentConversation() : undefined,
  session: { conversationId: state.workspaceReview ? conversation.id : undefined, title: "Thread", messages: state.approvalStatus ? [approvalMessage] : state.liveCards.length ? state.liveCards.map((card) => ({ id: `nyxagent-acknowledgement:${card.id}`, role: "system", content: card.summary })) : state.staleCard ? [{ id: `nyxagent-acknowledgement:${staleCard.id}`, role: "system", content: staleCard.summary }]
    : state.search.c ? [{ id: "one", role: "assistant", content: "Hello" }] : [] },
  interruption: state.interruption,
  error: state.historyError,
  isStreaming: state.streaming, waiting: [], acknowledgements: state.liveCards.length ? state.liveCards : state.staleCard ? [{ ...staleCard, status: state.expiredCard ? "expired" : staleCard.status }] : [], approvals: state.approvalStatus ? [{
    id: "append", status: state.approvalStatus, summary: approvalMessage.content, service_name: "Sheets",
    approval_mode: "per_request", expires_at: state.approvalDeadline,
    decision_destination: state.approvalDestination,
    presentation: { operation: state.approvalOperation, target: "A1", raw_request: "PUT /sheet/A1", agent_note: "Please review" },
  }] : [], conversations: [], threadsLoaded: false,
  send: state.send, decideAcknowledgement: state.decideAcknowledgement, stop: vi.fn(), refreshHistory: state.refreshHistory, deleteConversation: vi.fn(),
}) }));
vi.mock("@/lib/assistant/nyxagent-transport", () => ({ nyxAgentTransport: {
  getConversation: (id?: string) => id && state.agentLoaded ? currentConversation() : undefined,
  capabilities: state.capabilities,
} }));
vi.mock("./assistant-shell", () => ({ AssistantShell: ({ children, contentTitle }: { children: ReactNode; contentTitle?: boolean }) => <main data-content-title={Boolean(contentTitle)}>{children}</main> }));
vi.mock("./assistant-engine-sidebar", () => ({ AssistantEngineSidebar: () => null }));
vi.mock("./nyxbot-agent-panels", () => ({
  ThreadPanels: ({ children }: { children: ReactNode }) => <>{children}</>,
  ThreadHeader: ({ controls, title, name, loading, mood }: { controls?: ReactNode; title?: string; name?: string; loading?: boolean; mood?: string }) => <header data-testid="thread-header" data-title={title} data-name={name} data-loading={loading} data-avatar-mood={mood}>{controls}</header>,
  PendingEventsNote: () => null, WaitingNote: () => null, ChannelBadge: () => null,
}));
vi.mock("./nyxbot-agent-details", () => ({ AgentDetailsSheet: () => null }));
vi.mock("./nyxbot-home", () => ({ NyxBotHome: () => <div>Home</div> }));
vi.mock("@/hooks/use-assistant-onboarding", () => ({
  useAssistantOnboarding: () => ({ data: undefined }),
  useHideSuggestions: () => ({ mutate: () => undefined }),
  useShowSuggestions: () => ({ mutate: () => undefined }),
}));
vi.mock("./working-context-panel", () => ({ WorkingContextPanel: () => null }));
vi.mock("@/hooks/use-machines", async (original) => ({
  ...await original<typeof import("@/hooks/use-machines")>(),
  useConversationDesktops: state.desktops,
}));
vi.mock("./machine-desktop-panel", () => ({ ConversationMachineDesktops: () => null, MachinePane: () => null, MachinePaneToggle: () => null }));
vi.mock("./assistant-link-modals", () => ({ AssistantLinkModalHost: ({ children }: { children: ReactNode }) => children }));
afterEach(() => vi.unstubAllGlobals());
beforeEach(() => {
  const track = Object.assign(new EventTarget(), { stop: vi.fn() });
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: {
      getUserMedia: vi
        .fn()
        .mockResolvedValue({
          getTracks: () => [track],
          getAudioTracks: () => [track],
        }),
    },
  });
  state.voice = false;
  state.savedVoice = true;
  state.voiceMounts = 0;
  state.voiceEnds = 0;
  state.workspaceReview = false;
  state.search = {};
  state.streaming = false;
  state.destroyed = false;
  state.orgViewer = false;
  state.historyError = undefined;
  state.refreshHistory.mockClear();
  state.mode = "nyxmode";
  state.override = null;
  state.staleCard = false;
  state.approvalStatus = undefined;
  state.approvalDestination = undefined;
  state.approvalOperation = "Update sheet";
  state.approvalDeadline = "2099-01-01T00:00:00Z";
  state.expiredCard = false;
  state.liveCards = [];
  state.shared = false;
  state.consentPending = false;
  state.send.mockReset();
  state.decideAcknowledgement.mockReset();
  state.interruption = undefined;
  state.agentLoaded = true;
  state.desktop = true;
  useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
});
function mount() {
  return render(<QueryClientProvider client={new QueryClient()}><NyxAgentAssistantChatPage /></QueryClientProvider>);
}

it("a late transcript decision cannot take focus after navigation", async () => {
  state.search = { c: conversation.id };
  state.liveCards = [{ ...staleCard, decider: "orchestrator" }];
  let resolve!: () => void;
  state.decideAcknowledgement.mockImplementation(() => new Promise<void>((done) => { resolve = done; }));
  const client = new QueryClient();
  const thread = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(thread());
  fireEvent.click(screen.getByRole("button", { name: "Allow" }));
  expect(state.decideAcknowledgement).toHaveBeenCalledOnce();
  state.search = { c: `nyxa-${"2".repeat(32)}` };
  state.liveCards = [];
  view.rerender(thread());
  const reading = document.createElement("button");
  document.body.append(reading);
  reading.focus();
  try {
    await act(async () => { resolve(); });
    expect(reading).toHaveFocus();
  } finally {
    reading.remove();
  }
});

it("reflects a connection-consent decision in the avatar without an acknowledgement or proxy approval", () => {
  state.search = { c: conversation.id };
  state.shared = true;
  state.consentPending = true;
  const client = new QueryClient();
  const view = render(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.getByRole("region", { name: "Needs your decision" })).toBeVisible();
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-avatar-mood", "approval");
  state.consentPending = false;
  view.rerender(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.queryByRole("region", { name: "Needs your decision" })).not.toBeInTheDocument();
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-avatar-mood", "idle");
});
it("updates the same approval row when history reports a decision mid-turn", () => {
  state.search = { c: conversation.id };
  state.streaming = true;
  state.approvalStatus = "pending";
  const client = new QueryClient();
  const thread = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(thread());
  expect(screen.getByRole("button", { name: "Approve" })).toBeEnabled();
  state.approvalDeadline = "2000-01-01T00:00:00Z";
  view.rerender(thread());
  expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
  expect(screen.getByText("Request expired")).toBeVisible();
  state.approvalStatus = "approved";
  view.rerender(thread());
  expect(screen.getByText("Approved")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
});


it("pins only live human requests once and leaves expiry and orchestrator decisions in history", () => {
  state.search = { c: conversation.id };
  state.mode = "ask_every_time";
  state.liveCards = [
    { ...staleCard, id: "live", summary: "Create a document" },
    { ...staleCard, id: "expired", summary: "Earlier request", expires_at: "2020-01-01T00:00:00Z" },
    { ...staleCard, id: "routed", summary: "NyxBot's decision", decider: "orchestrator" },
  ];
  mount();
  const stack = screen.getByRole("region", { name: "Needs your decision" });
  expect(within(stack).getByRole("button", { name: "Allow" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Review decision: Create a document" })).toBeVisible();
  expect(screen.getByText("Earlier request", { exact: false })).toBeVisible();
  expect(screen.getByRole("button", { name: "Ask for a new confirmation" })).toBeVisible();
  // The other Allow is the user's existing optional override of NyxBot.
  expect(screen.getAllByRole("button", { name: "Allow" })).toHaveLength(2);
});

it("keeps organization confirmation in the stack when Full access retires ordinary requests", () => {
  state.search = { c: conversation.id };
  state.mode = "autopilot";
  state.liveCards = [
    { ...staleCard, id: "ordinary", summary: "Ordinary write" },
    { ...staleCard, id: "organization", summary: "Use the organization connection", confirmation: { risk: "change", reason: "org_connection" } },
  ];
  mount();
  const stack = screen.getByRole("region", { name: "Needs your decision" });
  expect(within(stack).getByText("Confirm: Use the organization connection")).toBeVisible();
  expect(screen.getAllByRole("button", { name: "Allow" })).toHaveLength(1);
});

it("keeps organization maintenance requests hidden from members who cannot maintain the agent", () => {
  state.search = { c: conversation.id };
  state.mode = "ask_every_time";
  state.orgViewer = true;
  state.liveCards = [
    { ...staleCard, id: "action", summary: "Create a document" },
    { ...staleCard, id: "account", kind: "account", summary: "Change account access" },
    { ...staleCard, id: "service", kind: "service", summary: "Change service access" },
  ];
  mount();
  expect(screen.getByRole("region", { name: "Needs your decision" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Review decision: Create a document" })).toBeVisible();
  expect(screen.queryByRole("button", { name: /Review decision: Change/ })).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Allow" })).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Review full request" })).not.toBeInTheDocument();
});
it("translates the waiting line and its Review label using the same card as the stack", async () => {
  state.search = { c: conversation.id };
  state.liveCards = [{ ...staleCard, tool_name: "nyxid__grant_subagent",
    summary: "Give haiku-critic more access",
    confirmation: { reason: "access_mode", risk: "sensitive", presentation: {
      identifiers: ["agent-id"], lines: [{ template: "Give {{name}} more access", name: "haiku-critic", detail: "" }],
    } },
  }];
  await appI18n.changeLanguage("zh-CN");
  try {
    mount();
    expect(screen.getByTitle("授予 haiku-critic 更多权限")).toBeVisible();
    expect(screen.getByRole("button", { name: /授予 haiku-critic 更多权限/ })).toBeVisible();
  } finally {
    await act(() => appI18n.changeLanguage("en"));
  }
});

it("renders a workspace review without the loading agent or machine composer", () => {
  state.search = { c: conversation.id };
  state.workspaceReview = true;
  state.desktops.mockClear();
  state.capabilities.mockClear();
  state.models.mockClear();
  state.liveCards = [staleCard];
  state.agentLoaded = false;
  mount();
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-name", "haiku-critic");
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-loading", "false");
  expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
  expect(state.desktops).toHaveBeenCalledWith("", false);
  expect(state.capabilities).not.toHaveBeenCalled();
  expect(state.models).not.toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: /machine|desktop|voice/i })).not.toBeInTheDocument();
});
it.each([
  { search: { draft: true }, desktop: true },
  { search: { c: conversation.id }, desktop: true },
  { search: { draft: true }, desktop: false },
  { search: { c: conversation.id }, desktop: false },
])("keeps one title owner before and after thread identity resolves: %j", ({ search, desktop }) => {
  state.search = search;
  state.desktop = desktop;
  state.agentLoaded = false;
  const view = mount();
  expect(screen.getByRole("main")).toHaveAttribute("data-content-title", String(desktop));
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-loading", "true");
  if (desktop) expect(screen.getByTestId("thread-header")).toHaveAttribute("data-title", "Thread");
  else expect(screen.getByTestId("thread-header")).not.toHaveAttribute("data-title");
  state.streaming = true;
  view.rerender(<QueryClientProvider client={new QueryClient()}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.getByRole("main")).toHaveAttribute("data-content-title", String(desktop));
  expect(screen.getByTestId("thread-header")).toBeInTheDocument();
  state.agentLoaded = true;
  view.rerender(<QueryClientProvider client={new QueryClient()}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.getByRole("main")).toHaveAttribute("data-content-title", String(desktop));
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-loading", "false");
  expect(screen.getAllByTestId("thread-header")).toHaveLength(1);
});
it.each([{}, { draft: true }, { draft: true, agent: agent.id }])("puts combined settings in the home/draft composer %j", (search) => {
  state.search = search; const view = mount();
  const controls = view.container.querySelector("[data-composer-footer]") as HTMLElement;
  expect(within(controls).getByRole("button", { name: "Thinking and permissions: Auto" })).toBeEnabled();
  expect(screen.queryByRole("combobox", { name: "Model" })).not.toBeInTheDocument();
  expect(view.container.querySelector("header [role=combobox]")).toBeNull();
});
it("puts combined settings inside the real thread composer and removes selectors from the header", () => {
  state.search = { c: conversation.id }; const view = mount();
  const controls = view.container.querySelector("[data-composer-footer]") as HTMLElement;
  expect(within(controls).getByRole("button", { name: "Thinking and permissions: Auto" })).toBeEnabled();
  expect(within(screen.getByTestId("thread-header")).queryByRole("combobox")).not.toBeInTheDocument();
});
it("disables settings for a destroyed agent", () => {
  state.search = { c: conversation.id }; state.destroyed = true; mount();
  expect(screen.getByRole("button", { name: "Thinking and permissions: Auto" })).toBeDisabled();
});
it("keeps settings readable but prevents changes during a turn", async () => {
  state.search = { c: conversation.id }; state.streaming = true; mount();
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Thinking and permissions: Auto" }));
  expect(screen.getByRole("menuitemcheckbox", { name: "Thinking mode" })).toHaveAttribute("aria-disabled", "true");
  const permissions = screen.getByRole("menuitem", { name: /Permissions/ });
  permissions.focus();
  await user.keyboard("{ArrowRight}");
  for (const option of await screen.findAllByRole("menuitemradio")) {
    expect(option).toHaveAttribute("aria-disabled", "true");
  }
});
it.each([
  ["autopilot", null, false], ["nyxmode", "autopilot", false],
  ["autopilot", "nyxmode", true], ["autopilot", "ask_every_time", true],
] as const)("renders historical owner asks according to workspace %s and agent override %s", (mode, override, asks) => {
  state.search = { c: conversation.id }; state.staleCard = true; state.mode = mode; state.override = override;
  mount();
  if (asks) expect(screen.getByRole("button", { name: "Allow" })).toBeVisible();
  else {
    expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
    expect(screen.getByText("No longer needed · Full access · Publish legacy draft")).toBeVisible();
  }
});

vi.mock("./lazy-voice-panel", async () => {
  const { useEffect } = await import("react");
  return {
    LazyVoicePanel: ({
      threadId,
      panelId,
      onViewChange,
      onClose,
      settingsOnly,
    }: {
      threadId: string;
      panelId: string;
      onViewChange?: (view: unknown) => void;
      settingsOnly?: boolean;
      onClose: () => void;
    }) => {
      useEffect(() => {
        if (settingsOnly) return;
        state.voiceMounts++;
        return () => { state.voiceEnds++; };
      }, [settingsOnly]);
      useEffect(() => {
        onViewChange?.({
          threadId,
          panelId,
          actorId: useAuthStore.getState().user?.id,
          active: true,
          snapshot: null,
          activity: { input: 0.2, output: 0, bands: [], playbackMs: 0 },
        });
      }, [threadId, panelId, onViewChange]);
      if (settingsOnly) return <section aria-label="Mock voice settings"><button onClick={onClose}>Close settings fixture</button></section>;
      return (
        <section aria-label="Mock voice session">
          <button onClick={onClose}>Close voice fixture</button>
        </section>
      );
    },
  };
});
it("parent keeps one mounted call on repeated opens and clears media across close/navigation/account/flag", async () => {
  const actor = (id: string) =>
    ({ id }) as NonNullable<ReturnType<typeof useAuthStore.getState>["user"]>;
  useAuthStore.setState({ user: actor("actor-one") });
  state.voice = true;
  state.search = { c: conversation.id };
  const tree = (
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>
  );
  const { rerender } = render(tree);
  const open = () =>
    fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  open();
  await waitFor(() => expect(state.voiceMounts).toBe(1));
  expect(screen.getByLabelText("Mock voice session").closest(".composer-audio-surface")).not.toBeNull();
  open();
  open();
  await act(async () => {});
  expect(state.voiceMounts).toBe(1);
  expect(state.voiceEnds).toBe(0);
  expect(
    screen.getByRole("button", { name: "Close voice fixture" }),
  ).toHaveFocus();
  state.streaming = true;
  rerender(
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>,
  );
  expect(
    screen.getByRole("button", { name: "Open voice call" }),
  ).toHaveAttribute("aria-pressed", "true");
  open();
  expect(state.voiceEnds).toBe(0);
  fireEvent.click(screen.getByRole("button", { name: "Close voice fixture" }));
  expect(state.voiceEnds).toBe(1);
  state.streaming = false;
  rerender(
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>,
  );
  expect(
    screen.getByRole("button", { name: "Open voice call" }),
  ).toHaveAttribute("aria-pressed", "false");
  open();
  await waitFor(() => expect(state.voiceMounts).toBe(2));
  state.search = { c: "other-thread" };
  rerender(
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>,
  );
  expect(state.voiceEnds).toBe(2);
  state.search = { c: conversation.id };
  rerender(
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>,
  );
  expect(screen.queryByLabelText("Mock voice session")).not.toBeInTheDocument();
  open();
  await waitFor(() => expect(state.voiceMounts).toBe(3));
  act(() => useAuthStore.setState({ user: actor("actor-two") }));
  expect(state.voiceEnds).toBe(3);
  expect(screen.queryByLabelText("Mock voice session")).not.toBeInTheDocument();
  open();
  await waitFor(() => expect(state.voiceMounts).toBe(4));
  state.voice = false;
  rerender(
    <QueryClientProvider client={new QueryClient()}>
      <NyxAgentAssistantChatPage />
    </QueryClientProvider>,
  );
  expect(state.voiceEnds).toBe(4);
});

it("first voice use opens account settings without capture or a call", async () => {
  state.voice = true;
  state.savedVoice = false;
  useAuthStore.setState({ user: { id: "first-voice-owner" } as NonNullable<ReturnType<typeof useAuthStore.getState>["user"]> });
  render(<QueryClientProvider client={new QueryClient()}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  expect(await screen.findByLabelText("Mock voice settings")).toBeInTheDocument();
  expect(navigator.mediaDevices.getUserMedia).not.toHaveBeenCalled();
  expect(state.voiceMounts).toBe(0);
});


it("2072 expired card requests a fresh owner turn without deciding or replaying the old action", async () => {
  state.search = { c: conversation.id };
  state.mode = "ask_every_time";
  state.staleCard = true;
  state.expiredCard = true;
  mount();
  expect(screen.getByRole("status")).toHaveTextContent("Expired");
  expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Ask for a new confirmation" }));
  await waitFor(() => expect(state.send).toHaveBeenCalledExactlyOnceWith(
    "Please request a new confirmation for expired request old-card. Recheck the current state and permissions first; do not reuse the expired confirmation.",
  ));
});

it("retracts the admitted send alert when history reconciles, without a sticky request error (#2316)", async () => {
  state.search = { c: conversation.id };
  const message = "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.";
  state.send.mockImplementationOnce(async () => {
    state.interruption = message;
    throw Object.assign(new Error(message), { admitted: true });
  });
  const client = new QueryClient();
  const view = render(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Publish the skill" } });
  fireEvent.click(screen.getByRole("button", { name: "Send message" }));
  await waitFor(() => expect(state.send).toHaveBeenCalledOnce());
  await waitFor(() => expect(screen.getByRole("textbox")).toHaveValue(""));
  view.rerender(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  state.interruption = undefined;
  view.rerender(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("retains a genuine rejected-send error after a refresh (#2316)", async () => {
  state.search = { c: conversation.id };
  state.send.mockRejectedValueOnce(new Error("Service is unavailable. Try again shortly."));
  mount();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Question" } });
  fireEvent.click(screen.getByRole("button", { name: "Send message" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Service is unavailable");
  expect(screen.getByRole("textbox")).toHaveValue("Question");
});

it("2345 history error offers refresh without making an authorized composer read-only", async () => {
  state.search = { c: conversation.id };
  state.historyError = "Conversation history could not be loaded. Please try again.";
  mount();
  expect(screen.getByRole("alert")).toHaveTextContent(state.historyError);
  expect(screen.getByRole("alert")).not.toHaveTextContent("invalid_value");
  fireEvent.click(screen.getByRole("button", { name: "Refresh history" }));
  expect(state.refreshHistory).toHaveBeenCalledOnce();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Continue" } });
  fireEvent.click(screen.getByRole("button", { name: "Send message" }));
  await waitFor(() => expect(state.send).toHaveBeenCalledOnce());
});

it("2345 history error does not override server read-only permission", () => {
  state.search = { c: conversation.id };
  state.historyError = "Conversation history could not be loaded. Please try again.";
  state.destroyed = true;
  mount();
  expect(screen.getByRole("textbox")).toBeDisabled();
});

it("2345 a running turn keeps its working state and history errors do not lock the settled composer", () => {
  state.search = { c: conversation.id };
  state.historyError = "Conversation history could not be loaded. Please try again.";
  state.streaming = true;
  const client = new QueryClient();
  const view = render(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  expect(screen.getByRole("textbox")).toHaveAttribute("placeholder", "Assistant is working...");
  expect(screen.getByRole("textbox")).not.toHaveAttribute("placeholder", "This conversation is read-only.");
  state.streaming = false;
  view.rerender(<QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>);
  const composer = screen.getByRole("textbox");
  expect(composer).not.toBeDisabled();
  fireEvent.change(composer, { target: { value: "Next question" } });
  expect(composer).toHaveValue("Next question");
  expect(state.send).not.toHaveBeenCalled();
});


it("expires an open pending approval on its deadline without a history reload", async () => {
  state.search = { c: conversation.id };
  state.approvalStatus = "pending";
  state.approvalDeadline = new Date(Date.now() + 500).toISOString();
  mount();
  expect(screen.getByRole("region", { name: "Needs your decision" })).toBeVisible();
  await waitFor(() => expect(screen.getByText("Request expired")).toBeVisible());
  expect(screen.queryByRole("region", { name: "Needs your decision" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Approve/ })).not.toBeInTheDocument();
  expect(state.refreshHistory).not.toHaveBeenCalled();
});

it("renders a cancelled proxy approval as a terminal receipt", () => {
  state.search = { c: conversation.id };
  state.approvalStatus = "cancelled";
  mount();
  expect(screen.getByText("Request cancelled")).toBeVisible();
  expect(screen.queryByRole("region", { name: "Needs your decision" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Approve/ })).not.toBeInTheDocument();
});

it("refreshes a mounted transcript when only owner-chat presentation changes", () => {
  state.search = { c: conversation.id };
  state.approvalStatus = "pending";
  state.approvalDestination = "originating_owner_chat";
  const client = new QueryClient();
  const thread = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(thread());
  expect(screen.getByText(/Sheets.*Update sheet.*A1/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Approve|Deny|Request again/ })).toBeNull();
  state.approvalOperation = "Update ledger values";
  view.rerender(thread());
  expect(screen.getByText(/Sheets.*Update ledger values.*A1/)).toBeVisible();
  expect(screen.queryByText(/Sheets.*Update sheet.*A1/)).toBeNull();
});

it("settles an owner-chat deadline locally and then accepts authoritative history", () => {
  state.search = { c: conversation.id };
  state.approvalStatus = "pending";
  state.approvalDestination = "originating_owner_chat";
  const client = new QueryClient();
  const thread = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(thread());
  expect(screen.getByText("Decide in the original owner chat")).toBeVisible();
  expect(screen.queryByRole("button", { name: /Approve|Deny|Request again/ })).toBeNull();
  state.approvalDeadline = "2000-01-01T00:00:00Z";
  view.rerender(thread());
  expect(screen.getByText("Request expired")).toBeVisible();
  expect(screen.queryByText("Decide in the original owner chat")).toBeNull();
  state.approvalStatus = "approved";
  view.rerender(thread());
  expect(screen.getByText("Approved")).toBeVisible();
  expect(screen.queryByRole("button", { name: /Approve|Deny|Request again/ })).toBeNull();
});
