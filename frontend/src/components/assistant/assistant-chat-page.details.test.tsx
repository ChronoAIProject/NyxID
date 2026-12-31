import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { NyxAgentAssistantChatPage } from "./assistant-chat-page";
import type {
  AvatarConfig,
  AvatarMood,
} from "@/lib/assistant/agent-avatar-model";
import type { AssistantOnboarding } from "@/schemas/assistant-onboarding";
import { HOME_DRAFT_KEY, useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { answerHomeRequest, requestHomeFocus, requestNewChat } from "@/lib/assistant/composer-focus";

/**
 * The agent details sheet is URL-driven when a server link opens it
 * (`AssistantPage::AgentDetails` -> `/assistant?agent=<id>&details=grants`):
 * reload reopens it, Back closes it, and the linked agent is named exactly
 * even when it is not in the owner's agent list.
 */
const state = vi.hoisted(() => ({
  composer: vi.fn(),
  composerMounted: vi.fn(),
  agentsLoading: false,
  requests: {} as { writeRequest?: number; clearRequest?: number; focusOnArrival?: boolean },
  send: vi.fn(),
  stop: vi.fn(),
  search: {} as Record<string, unknown>,
  onboarding: undefined as AssistantOnboarding | undefined,
  saveOnboarding: vi.fn(),
  navigations: [] as { search: unknown; replace?: boolean }[],
  sheet: [] as { agentId?: string; tab?: string; open: boolean }[],
  threads: [] as { id: string }[],
  threadsLoaded: false,
  threadAgent: undefined as { id: string } | undefined,
  avatar: undefined as AvatarConfig | null | undefined,
  snapshot: undefined as
    | {
        agent: {
          id: string;
          name: string;
          kind: string;
          avatar?: AvatarConfig | null;
          destroyed?: boolean;
        };
      }
    | undefined,
  conversation: undefined as
    | {
        id: string;
        active_turn: { stop_requested: boolean; activities: never[] };
      }
    | undefined,
}));
const specialist = { id: "agent-researcher", kind: "specialist", name: "researcher", status: "idle", can_use: true,
  channels: [{ id: "bot-1", platform: "slack", bot_label: "Research desk", status: "active" }] };
const nyxbot = { id: "agent-nyxbot", kind: "nyxbot", name: "NyxBot", status: "idle", can_use: true,
  channels: [{ id: "bot-2", platform: "telegram-new", bot_label: "Dannick's bot", status: "active" }, { id: "bot-3", platform: "discord", bot_label: "Old bot", status: "revoked" }] };
const firstRun: AssistantOnboarding = {
  show_intro: true,
  suggestions_hidden: false,
  intro_version: 1,
  profile: null,
  topics: [{ id: "research", label: "Research & news", icon: "search", work_styles: ["solo", "team"] }],
  work_styles: [{ id: "team", label: "My team", icon: "users" }],
  recommendations: [],
};
const channels = { panel: "nyxbot", panelTab: "channels" };
vi.mock("@tanstack/react-router", async (original) => ({
  ...await original<typeof import("@tanstack/react-router")>(),
  useNavigate: () => (options: { search: unknown; replace?: boolean }) => {
    const search = typeof options.search === "function"
      ? (options.search as (previous: Record<string, unknown>) => unknown)(state.search)
      : options.search;
    state.navigations.push({ search, replace: options.replace });
    return Promise.resolve();
  },
  useRouterState: ({ select }: { select: (value: unknown) => unknown }) =>
    select({ location: { pathname: "/assistant", search: state.search } }),
}));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => false }));
vi.mock("@/hooks/use-nyxbot-agents", async (original) => ({
  ...await original<typeof import("@/hooks/use-nyxbot-agents")>(),
  useNyxBotAgents: () => (state.agentsLoading ? { data: undefined } : { data: { agents: [{...nyxbot, avatar:state.avatar}, specialist] } }),
  useNyxBotSettings: () => ({ data: { access_mode: "nyxmode" } }),
  useUpdateNyxBotSettings: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useNyxAgentModels: () => ({ data: [], isPending: false }),
  useChangeNyxAgentModel: () => ({ isPending: false, mutateAsync: vi.fn() }),
}));
vi.mock("@/hooks/use-nyxbot-groups", () => ({
  useNyxBotGroups: () => ({ data: [] }),
}));
vi.mock("@/hooks/use-assistant-nyxagent", () => ({
  useNyxAgentAssistantChat: () => ({
    conversation: state.conversation,
    session: { title: "Thread", messages: [] },
    isStreaming: false,
    waiting: [],
    acknowledgements: [],
    approvals: [],
    conversations: state.threads,
    threadsLoaded: state.threadsLoaded,
    send: state.send,
    stop: state.stop,
    refreshHistory: vi.fn(),
    deleteConversation: vi.fn(),
  }),
}));
vi.mock("@/lib/assistant/nyxagent-transport", () => ({
  nyxAgentTransport: {
    getConversation: () => state.snapshot ?? (state.threadAgent ? { agent: state.threadAgent } : undefined),
    forgetAgent: vi.fn(),
    capabilities: () => Promise.resolve({ steer: null }),
  },
}));
vi.mock("./assistant-shell", () => ({
  AssistantShell: ({ children }: { children: ReactNode }) => (
    <main>{children}</main>
  ),
}));
vi.mock("./assistant-engine-sidebar", () => ({
  AssistantEngineSidebar: () => null,
}));
vi.mock("./nyxbot-agent-panels", () => ({
  ThreadPanels: ({ children }: { children: ReactNode }) => <>{children}</>,
  ThreadHeader: ({
    avatar,
    mood,
  }: {
    avatar?: AvatarConfig | null;
    mood?: AvatarMood;
  }) => (
    <header
      data-testid="thread-header"
      data-avatar={JSON.stringify(avatar)}
      data-mood={mood}
    />
  ),
  PendingEventsNote: () => null,
  WaitingNote: () => null,
  ChannelBadge: () => null,
}));
vi.mock("./nyxbot-agent-details", () => ({
  AgentDetailsSheet: (props: { agentId?: string; tab?: string; open: boolean; onOpenChange: (open: boolean) => void }) => {
    state.sheet.push({ agentId: props.agentId, tab: props.tab, open: props.open });
    return props.open ? (
      <div role="dialog" aria-label="Agent details">
        <button onClick={() => props.onOpenChange(false)}>Close sheet</button>
      </div>
    ) : null;
  },
}));
vi.mock("./nyxbot-home", () => ({
  NyxBotHome: ({ composerSlot }: { composerSlot?: (element: HTMLDivElement | null) => void }) => (
    <div data-chat-transcript=""><div ref={composerSlot} data-testid="home-composer" /></div>
  ),
}));
vi.mock("./onboarding/live-replay", () => ({ LiveReplay: () => null }));
vi.mock("@/hooks/use-assistant-onboarding", () => ({
  useAssistantOnboarding: () => ({ data: state.onboarding }),
  useSaveOnboarding: () => ({ mutateAsync: state.saveOnboarding }),
  useHideSuggestions: () => ({ mutate: () => undefined }),
  useShowSuggestions: () => ({ mutate: () => undefined }),
}));
vi.mock("./working-context-panel", () => ({ WorkingContextPanel: () => null }));
vi.mock("./machine-desktop-panel", () => ({ ConversationMachineDesktops: () => null, MachinePane: () => null, MachinePaneToggle: () => null }));
vi.mock("./chat-message", async () => ({ ReplyAvatarContext: (await import("react")).createContext(null), ChatMessageList: ({ emptyDescription }: { emptyDescription?: string }) => (
  <p data-testid="empty-description">{emptyDescription}</p>
) }));
vi.mock("./assistant-link-modals", () => ({ AssistantLinkModalHost: ({ children }: { children: ReactNode }) => children }));
vi.mock("./nyxagent-composer", async () => {
  const { useEffect } = await import("react");
  return {
  NyxAgentComposer: ({ draftKey, writeRequest, clearRequest, focusOnArrival }: { draftKey: string } & typeof state.requests) => {
    state.composer(draftKey);
    state.requests = { writeRequest, clearRequest, focusOnArrival };
    useEffect(() => state.composerMounted(), []);
    return <form aria-label="Composer" />;
  },
  };
});

beforeEach(() => {
  specialist.can_use = true; state.threadAgent = undefined;
  state.agentsLoading = false;
  state.avatar = undefined;
  state.snapshot = undefined;
  state.conversation = undefined;
  state.search = {};
  state.onboarding = undefined;
  state.saveOnboarding.mockReset();
  state.navigations = [];
  state.sheet = [];
  state.threads = [];
  state.threadsLoaded = false;
  useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
});
afterEach(() => { cleanup(); answerHomeRequest(); });

function mount() {
  const client = new QueryClient();
  const page = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(page());
  return () => view.rerender(page());
}
function lastSheet() {
  return state.sheet[state.sheet.length - 1];
}

it("keeps the composer stable across transcript updates and switches its draft with the thread", () => {
  state.search = { c: "one" };
  const rerender = mount();
  expect(state.composer).toHaveBeenLastCalledWith("conv:one");
  state.composer.mockClear();
  rerender();
  expect(state.composer).not.toHaveBeenCalled();
  state.search = { c: "two" };
  rerender();
  expect(state.composer).toHaveBeenLastCalledWith("conv:two");
});

it("names the open agent's own connected channels in its empty chat, and follows the agent", () => {
  const named = () => screen.queryAllByRole("list", { name: "Connected channels" }).flatMap((list) => [...list.children].map((item) => item.textContent));
  state.search = { agent: nyxbot.id };
  const rerender = mount();
  expect(named()).toEqual(["Telegram"]);
  expect(screen.queryByText(/Dannick's bot|Old bot/)).toBeNull();
  state.search = { agent: specialist.id };
  rerender();
  expect(named()).toEqual(["Slack"]);
  state.agentsLoading = true;
  rerender();
  expect(named()).toEqual([]);
});

it("does not take focus when Home loads, and New chat clears and focuses it on every press", () => {
  mount();
  expect(screen.getByTestId("home-composer")).toContainElement(screen.getByRole("form", { name: "Composer" }));
  expect(state.composer).toHaveBeenLastCalledWith(HOME_DRAFT_KEY);
  expect(state.requests).toEqual({ writeRequest: 0, clearRequest: 0, focusOnArrival: false });
  act(requestNewChat);
  expect(state.requests).toMatchObject({ writeRequest: 1, clearRequest: 1 });
  act(requestNewChat);
  expect(state.requests).toMatchObject({ writeRequest: 2, clearRequest: 2 });
});

it("keeps Home's composer, with its text and caret, when the agents arrive after New chat", () => {
  state.agentsLoading = true;
  const rerender = mount();
  act(requestNewChat);
  expect(state.requests).toMatchObject({ writeRequest: 1, clearRequest: 1 });
  state.composerMounted.mockClear();
  state.agentsLoading = false;
  rerender();
  expect(state.composerMounted).not.toHaveBeenCalled();
  expect(state.composer).toHaveBeenLastCalledWith(HOME_DRAFT_KEY);
  // A specialist still starts with a composer of its own.
  state.search = { agent: specialist.id };
  rerender();
  expect(state.composerMounted).toHaveBeenCalledOnce();
  expect(state.composer).toHaveBeenLastCalledWith(`screen:nyxagent:agent:${specialist.id}`);
});

it("focuses Home from the logo and keeps what was typed", () => {
  mount();
  act(requestHomeFocus);
  expect(state.requests).toMatchObject({ writeRequest: 1, clearRequest: 0 });
});

it("holds New chat until Home is on screen, then answers it once", () => {
  state.search = { c: "one" };
  const rerender = mount();
  act(requestNewChat);
  // The thread behind keeps its composer as it was.
  expect(state.requests).toMatchObject({ writeRequest: 0, clearRequest: 0 });
  // The logo does not turn a New chat back into a plain visit.
  act(requestHomeFocus);
  state.search = {};
  rerender();
  expect(state.requests).toMatchObject({ writeRequest: 1, clearRequest: 1 });
  rerender();
  expect(state.requests).toMatchObject({ writeRequest: 1, clearRequest: 1 });
});

it("cancels only Home's saved draft when New chat is pressed on another page", () => {
  const drafts = { [HOME_DRAFT_KEY]: "Home", "screen:nyxagent:agent:agent-researcher": "Specialist", "group:nyxg-1": "Crew", "conv:one": "Thread" };
  const store = useAssistantDraftStore.getState();
  for (const [key, text] of Object.entries(drafts)) store.saveDraft("owner", key, text);
  requestHomeFocus();
  for (const [key, text] of Object.entries(drafts)) expect(store.getDraft(key)).toBe(text);
  requestNewChat();
  for (const [key, text] of Object.entries(drafts)) expect(store.getDraft(key)).toBe(key === HOME_DRAFT_KEY ? "" : text);
});

it("defers first-run Welcome until the requested account panel is closed", () => {
  state.onboarding = firstRun;
  state.search = channels;
  const rerender = mount();
  expect(screen.queryByRole("button", { name: "Skip for now" })).not.toBeInTheDocument();

  state.search = {};
  rerender();
  expect(screen.getByRole("button", { name: "Skip for now" })).toBeVisible();

  state.search = channels;
  rerender();
  expect(screen.queryByRole("button", { name: "Skip for now" })).not.toBeInTheDocument();
});

it("restores the interests step and unsaved picks after a temporary panel visit", async () => {
  const user = userEvent.setup();
  state.onboarding = firstRun;
  state.search = channels;
  const rerender = mount();

  state.search = {};
  rerender();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("radio", { name: "My team" }));
  await user.click(screen.getByRole("checkbox", { name: "Research & news" }));

  state.search = channels;
  rerender();
  expect(screen.queryByRole("heading", { name: "Let's set NyxBot up for you" })).not.toBeInTheDocument();

  state.search = {};
  rerender();
  expect(screen.getByRole("heading", { name: "Let's set NyxBot up for you" })).toBeVisible();
  expect(screen.getByRole("radio", { name: "My team", checked: true })).toBeVisible();
  expect(screen.getByRole("checkbox", { name: "Research & news", checked: true })).toBeVisible();
  expect(state.saveOnboarding).not.toHaveBeenCalled();
});

it("does not reopen an intro whose completion save settles during a panel visit", async () => {
  const user = userEvent.setup();
  const completed: AssistantOnboarding = {
    ...firstRun,
    show_intro: false,
    profile: { outcome: "completed", topics: [], work_style: null, intro_version: 1, updated_at: "2026-12-09T00:00:00Z" },
  };
  let finishSave!: (value: AssistantOnboarding) => void;
  state.saveOnboarding.mockReturnValue(new Promise<AssistantOnboarding>((resolve) => { finishSave = resolve; }));
  state.onboarding = firstRun;
  state.search = channels;
  const rerender = mount();

  state.search = {};
  rerender();
  await user.click(screen.getByRole("button", { name: "Let's get started" }));
  await user.click(screen.getByRole("button", { name: /Step 5 of 5: First steps/ }));
  expect(screen.getByRole("heading", { name: "Pick your first step" })).toBeVisible();

  state.search = channels;
  rerender();
  expect(screen.queryByRole("heading", { name: "Pick your first step" })).not.toBeInTheDocument();
  finishSave(completed);
  state.onboarding = completed;
  rerender();

  state.search = {};
  rerender();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(state.saveOnboarding).toHaveBeenCalledExactlyOnceWith({ outcome: "completed", topics: [], work_style: null });
});

it.each([{}, { panel: "unknown", panelTab: "channels" }])("shows first-run Welcome on Home for %j", (search) => {
  state.onboarding = firstRun;
  state.search = search;
  mount();
  expect(screen.getByRole("button", { name: "Skip for now" })).toBeVisible();
});

it("opens an agent's Channels tab without first-run Welcome", () => {
  state.onboarding = firstRun;
  state.search = { agent: specialist.id, details: "channels" };
  mount();
  expect(lastSheet()).toEqual({ agentId: specialist.id, tab: "channels", open: true });
  expect(screen.queryByRole("button", { name: "Skip for now" })).not.toBeInTheDocument();
});

it("opens the sheet from the URL on the linked agent and section, and closes it by dropping the section", async () => {
  state.search = { agent: specialist.id, details: "grants" };
  mount();
  expect(screen.getByRole("dialog", { name: "Agent details" })).toBeVisible();
  expect(lastSheet()).toEqual({ agentId: specialist.id, tab: "grants", open: true });
  screen.getByRole("button", { name: "Close sheet" }).click();
  await waitFor(() => expect(state.navigations.length).toBeGreaterThan(0));
  // Closing navigates (push) without `details`; `agent` stays so the thread view is unchanged.
  const close = state.navigations.at(-1);
  expect(close?.replace).not.toBe(true);
  expect(close?.search).toEqual({ c: undefined, agent: specialist.id, draft: undefined });
});

it("names the linked agent exactly even when it is not in the agent list", () => {
  state.search = { agent: "agent-not-mine", details: "skills" };
  mount();
  expect(lastSheet()).toEqual({ agentId: "agent-not-mine", tab: "skills", open: true });
});

it("keeps the sheet open across the latest-thread redirect a bare agent link performs", async () => {
  state.search = { agent: specialist.id, details: "grants" };
  state.threads = [{ id: "nyxa-latest" }];
  state.threadsLoaded = true;
  mount();
  await waitFor(() => expect(state.navigations.some((n) => n.replace)).toBe(true));
  const redirect = state.navigations.find((n) => n.replace);
  expect(redirect?.search).toEqual({ c: "nyxa-latest", agent: specialist.id, details: "grants" });
});

it.each([
  { details: "grants", machine: "target-machine" },
  { details: "channels", connection: "11111111-1111-4111-8111-111111111111" },
])("keeps the nested target of a fresh $details link when adopting the latest thread", async (target) => {
  state.search = { agent: specialist.id, ...target };
  state.threads = [{ id: "nyxa-latest" }];
  state.threadsLoaded = true;
  mount();
  await waitFor(() => expect(state.navigations.some((navigation) => navigation.replace)).toBe(true));
  expect(state.navigations.find((navigation) => navigation.replace)?.search).toEqual({
    c: "nyxa-latest", agent: specialist.id, ...target,
  });
});

it("stays closed without a section param and stays local when opened from the header", () => {
  state.search = { agent: specialist.id };
  mount();
  expect(screen.queryByRole("dialog", { name: "Agent details" })).not.toBeInTheDocument();
  expect(lastSheet()).toEqual({ agentId: undefined, tab: undefined, open: false });
});

it("tells the owner a direct specialist chat is handled by that specialist, never handed to NyxBot", () => {
  state.search = { draft: true, agent: specialist.id };
  mount();
  const empty = screen.getByTestId("empty-description");
  expect(empty).toHaveTextContent(
    "Talk to researcher directly. It handles your request itself, remembers across its threads, and tells you if it needs access you have not granted.",
  );
  expect(empty).not.toHaveTextContent(/NyxBot/);
});

it("closes a cached thread on use revocation and keeps the live specialist profile reachable", async () => {
  state.search = { c: "private-thread" };
  state.threadAgent = specialist;
  const client = new QueryClient();
  const page = () => <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view = render(page());
  expect(screen.getByRole("form", { name: "Composer" })).toBeVisible();
  specialist.can_use = false;
  view.rerender(page());
  expect(screen.queryByRole("form", { name: "Composer" })).not.toBeInTheDocument();
  expect(screen.getByText("Chat access is restricted.")).toBeVisible();
  expect(state.navigations.at(-1)).toMatchObject({ replace: true, search: { agent: specialist.id, details: "overview" } });
});

it("applies the latest saved avatar and explicit resets to an already-open chat", () => {
  const oldAvatar:AvatarConfig={template:"face-v1",choices:{head:"wide",eyes:"wink",palette:"core-mint"}};
  const nextAvatar:AvatarConfig={...oldAvatar,choices:{...oldAvatar.choices,head:"round",palette:"core-violet"}};
  const threadId=`nyxa-${"a".repeat(32)}`;
  state.search={c:threadId};
  state.threads=[{id:threadId}];
  state.threadsLoaded=true;
  state.snapshot={agent:{...nyxbot,avatar:oldAvatar}};
  state.avatar=nextAvatar;
  const client=new QueryClient();
  const page=()=> <QueryClientProvider client={client}><NyxAgentAssistantChatPage /></QueryClientProvider>;
  const view=render(page());
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-avatar",JSON.stringify(nextAvatar));
  state.avatar=null;
  view.rerender(page());
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-avatar","null");
});
it("retains the conversation appearance when that agent is absent from the roster", () => {
  const avatar:AvatarConfig={template:"face-v1",choices:{head:"wide",eyes:"wink",palette:"core-mint"}};
  const threadId=`nyxa-${"b".repeat(32)}`;
  state.search={c:threadId};
  state.threads=[{id:threadId}];state.threadsLoaded=true;
  state.snapshot={agent:{id:"unlisted",name:"Guest agent",kind:"specialist",avatar}};
  mount();
  expect(screen.getByTestId("thread-header")).toHaveAttribute("data-avatar",JSON.stringify(avatar));
});

it("keeps the stopping mood in a destroyed agent's open chat", () => {
  const threadId = `nyxa-${"a".repeat(32)}`;
  state.search = { c: threadId };
  state.threads = [{ id: threadId }];
  state.threadsLoaded = true;
  state.snapshot = { agent: { ...specialist, destroyed: true } };
  state.conversation = {
    id: threadId,
    active_turn: { stop_requested: true, activities: [] },
  };
  mount();
  expect(screen.getByTestId("thread-header")).toHaveAttribute(
    "data-mood",
    "stopping",
  );
});
