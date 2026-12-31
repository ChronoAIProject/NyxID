import { appI18n } from "@/i18n";
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { useState, type AnchorHTMLAttributes, type ReactNode } from "react";
import { TooltipProvider } from "@/components/ui/tooltip";
import { SidebarRailContext } from "./sidebar-rail-context";
import { AssistantMobileThreadsContext, AssistantThreadsContext } from "./assistant-threads-context";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { useAssistantPinsStore } from "@/stores/assistant-pins-store";
import { useAuthStore } from "@/stores/auth-store";
import type { Conversation } from "@/types/assistant";
import type { AssistantAgent, AssistantGroup } from "@/schemas/assistant-nyxagent";
import type { User } from "@/types/api";
import { FEATURE_FLAG, userHasFeature, type FeatureFlag } from "@/lib/feature-flags";
import {
  AssistantSidebar,
  type SidebarAgents,
  type SidebarGroups,
} from "./assistant-sidebar";

vi.mock("@/hooks/use-assistant-workspace", () => ({
  useAssistantWorkspaceCounts: () => ({
    data: { artifacts: 0, pendingApprovals: 0 },
  }),
}));

const accountMocks = vi.hoisted(() => ({ navigate: vi.fn(), logout: vi.fn(), nyxagent: false, panel: undefined as string | undefined, open: vi.fn() }));
vi.mock("@/hooks/use-auth", () => ({ useLogout: () => ({ mutateAsync: accountMocks.logout }) }));
vi.mock("@/hooks/use-account-panel", () => ({ useAccountPanel: () => ({ current: { panel: accountMocks.panel }, prepareMenuOpen: (...args: unknown[]) => () => accountMocks.open(...args) }) }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: (flag: FeatureFlag) => {
  const enabled = useAuthStore((state) => userHasFeature(state.user, flag));
  return flag === FEATURE_FLAG.ASSISTANT_WORKSPACE_PREVIEW ? enabled : accountMocks.nyxagent;
} }));
vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => accountMocks.navigate,
  Link: ({
    to,
    search,
    children,
    ...rest
  }: AnchorHTMLAttributes<HTMLAnchorElement> & {
    readonly to?: string;
    readonly search?: Record<string, unknown>;
    readonly children?: ReactNode;
  }) => (
    <a data-to={to} data-search={search ? JSON.stringify(search) : undefined} href={`${to ?? ""}${search ? `?${new URLSearchParams(Object.entries(search).map(([key, value]) => [key, String(value)]))}` : ""}`} {...rest}>
      {children}
    </a>
  ),
}));

const CONVERSATION: Conversation = {
  id: "conv-1",
  title: "Quarterly digest",
  created_at: "2026-07-20T00:00:00.000Z",
  last_message_at: "2026-07-20T00:05:00.000Z",
};

const SECOND_CONVERSATION: Conversation = {
  id: "conv-2",
  title: "Rotate GitHub token",
  created_at: "2026-07-19T00:00:00.000Z",
  last_message_at: "2026-07-19T00:05:00.000Z",
};

it("keeps legacy New chat and previous chats in the rail, opening only on click", async () => {
  const user = userEvent.setup();
  const onNewChat = vi.fn();
  const onSelect = vi.fn();
  render(<TooltipProvider><SidebarRailContext value>
    <AssistantSidebar conversations={[CONVERSATION, SECOND_CONVERSATION]} activeConversationId={CONVERSATION.id} onNewChat={onNewChat} onSelect={onSelect} onDelete={vi.fn()} />
  </SidebarRailContext></TooltipProvider>);
  await user.click(screen.getByRole("button", { name: "New chat" }));
  expect(onNewChat).toHaveBeenCalledOnce();
  const previous = screen.getByRole("button", { name: "Previous chats" });
  await user.hover(previous);
  expect(screen.queryByRole("list", { name: "Previous chats" })).not.toBeInTheDocument();
  await user.click(previous);
  const list = screen.getByRole("list", { name: "Previous chats" });
  expect(within(list).getByRole("button", { name: CONVERSATION.title })).toHaveAttribute("aria-current", "page");
  await user.click(within(list).getByRole("button", { name: SECOND_CONVERSATION.title }));
  expect(onSelect).toHaveBeenCalledWith(SECOND_CONVERSATION.id);
  expect(screen.queryByRole("list", { name: "Previous chats" })).not.toBeInTheDocument();
});

const USER: User = {
  id: "user-1",
  email: "reader@example.com",
  display_name: "Reader",
  avatar_url: null,
  email_verified: true,
  mfa_enabled: false,
  is_admin: false,
  is_active: true,
  created_at: "2026-07-20T00:00:00.000Z",
  capabilities: { billing_available: true },
};

function renderSidebar(
  onDelete: (id: string) => void | Promise<void> = vi.fn(),
  conversations: readonly Conversation[] = [CONVERSATION],
  activeConversationId: string | undefined = CONVERSATION.id,
  notice?: string,
) {
  const onSelect = vi.fn();
  const view = render(
    <TooltipProvider>
      <AssistantSidebar
        conversations={conversations}
        activeConversationId={activeConversationId}
        onNewChat={vi.fn()}
        onSelect={onSelect}
        onDelete={onDelete}
        notice={notice}
      />
    </TooltipProvider>,
  );
  return { ...view, onSelect, onDelete };
}

function seedDraft(ownerUserId: string, text: string) {
  useAssistantDraftStore.setState({
    ownerUserId,
    drafts: {
      [`conv:${CONVERSATION.id}`]: { text, updatedAt: 1 },
    },
  });
}

beforeEach(() => {
  accountMocks.nyxagent = false;
  accountMocks.panel = undefined;
  accountMocks.open.mockReset();
  localStorage.clear();
  useAssistantPinsStore.getState().bindAccount(null);
  useAssistantPinsStore.getState().bindAccount(USER.id);
  useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
  useAuthStore.setState({
    user: USER,
    isAuthenticated: true,
    isLoading: false,
    mfaRequired: false,
    mfaToken: null,
  });
});

afterEach(async () => {
  cleanup();
  vi.restoreAllMocks();
  useAssistantDraftStore.getState().clear();
  useAuthStore.setState({
    user: null,
    isAuthenticated: false,
    isLoading: true,
    mfaRequired: false,
    mfaToken: null,
  });
  localStorage.clear();
  await appI18n.changeLanguage("en");
});

describe("AssistantSidebar conversation rows", () => {
  it("keeps inactive drafts and selection when a chat is pinned, including after remount", async () => {
    const user = userEvent.setup();
    seedDraft(USER.id, "An unsent draft");
    const view = renderSidebar(vi.fn(), [SECOND_CONVERSATION, CONVERSATION], SECOND_CONVERSATION.id);
    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    expect(screen.getByText("An unsent draft")).toBeVisible();
    expect(screen.getByRole("button", { name: SECOND_CONVERSATION.title })).toHaveAttribute("aria-current", "page");
    view.unmount();
    renderSidebar(vi.fn(), [SECOND_CONVERSATION, CONVERSATION], SECOND_CONVERSATION.id);
    expect(screen.getByLabelText("Pinned chat")).toBeVisible();
    expect(screen.getByText("An unsent draft")).toBeVisible();
  });

  it("reports a save failure without changing order or navigating", async () => {
    const user = userEvent.setup();
    const { onSelect } = renderSidebar(vi.fn(), [CONVERSATION, SECOND_CONVERSATION]);
    vi.spyOn(localStorage, "setItem").mockImplementation(() => { throw new Error("quota"); });
    await user.click(screen.getByLabelText("Options for Rotate GitHub token"));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Could not save pinned chats");
    expect(screen.queryByLabelText("Pinned chat")).not.toBeInTheDocument();
    expect(onSelect).not.toHaveBeenCalled();
  });

  it.each([true, false])("keeps a pin when deletion is a protected no-op or rejects (no-op: %s)", async (protectedNoop) => {
    const user = userEvent.setup();
    useAssistantPinsStore.getState().toggle(USER.id, CONVERSATION.id);
    renderSidebar(protectedNoop ? vi.fn().mockResolvedValue(undefined) : vi.fn().mockRejectedValue(new Error("offline")));
    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: "Delete" }));
    await user.click(screen.getByRole("button", { name: "Delete" }));
    expect(useAssistantPinsStore.getState().ids).toEqual([CONVERSATION.id]);
    expect(screen.getByRole("button", { name: CONVERSATION.title, hidden: true })).toBeInTheDocument();
  });

  it("hides pins on account change even when the old conversation data is still mounted", () => {
    useAssistantPinsStore.getState().toggle(USER.id, CONVERSATION.id);
    renderSidebar();
    expect(screen.getByLabelText("Pinned chat")).toBeVisible();
    act(() => useAuthStore.getState().setUser({ ...USER, id: "second-user" }));
    expect(screen.queryByLabelText("Pinned chat")).not.toBeInTheDocument();
    expect(useAssistantPinsStore.getState().ids).toEqual([]);
  });

  it("pins multiple chats without selecting them and restores ordinary order on unpin", async () => {
    const user = userEvent.setup();
    const third = { ...SECOND_CONVERSATION, id: "conv-3", title: "Oldest chat" };
    const { onSelect } = renderSidebar(vi.fn(), [CONVERSATION, SECOND_CONVERSATION, third]);
    const rowTitles = () => within(screen.getByRole("navigation", { name: "Agents and conversations" }))
      .getAllByRole("button").filter((button) => !button.getAttribute("aria-label")?.startsWith("Options for"))
      .map((button) => button.getAttribute("aria-label"));
    await user.click(screen.getByLabelText("Options for Oldest chat"));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    await user.click(screen.getByLabelText("Options for Rotate GitHub token"));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    expect(rowTitles()).toEqual([SECOND_CONVERSATION.title, third.title, CONVERSATION.title]);
    expect(screen.getByRole("button", { name: CONVERSATION.title })).toHaveAttribute("aria-current", "page");
    expect(onSelect).not.toHaveBeenCalled();
    expect(screen.getAllByLabelText("Pinned chat")).toHaveLength(2);
    await user.click(screen.getByLabelText("Options for Rotate GitHub token"));
    await user.click(screen.getByRole("menuitem", { name: "Unpin chat" }));
    expect(rowTitles()).toEqual([third.title, CONVERSATION.title, SECOND_CONVERSATION.title]);
    await user.click(screen.getByLabelText("Options for Oldest chat"));
    await user.click(screen.getByRole("menuitem", { name: "Unpin chat" }));
    expect(rowTitles()).toEqual([CONVERSATION.title, SECOND_CONVERSATION.title, third.title]);
  });

  it("surfaces a conversation-list failure without hiding cached rows", () => {
    renderSidebar(
      vi.fn(),
      [CONVERSATION],
      CONVERSATION.id,
      "Could not load chats. Network unavailable",
    );

    expect(
      screen.getByText("Could not load chats. Network unavailable"),
    ).toHaveAttribute("role", "status");
    expect(screen.getByText("Quarterly digest")).toBeVisible();
  });

  it("opens a menu -- not a delete prompt -- and only deletes after confirm", async () => {
    const user = userEvent.setup();
    const onDelete = vi.fn();
    renderSidebar(onDelete);

    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    expect(
      await screen.findByRole("menuitem", { name: /delete/i }),
    ).toBeInTheDocument();
    expect(screen.queryByText("Delete chat?")).not.toBeInTheDocument();
    expect(onDelete).not.toHaveBeenCalled();

    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    expect(await screen.findByText("Delete chat?")).toBeInTheDocument();
    expect(onDelete).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Delete" }));
    expect(onDelete).toHaveBeenCalledTimes(1);
    expect(onDelete).toHaveBeenCalledWith(CONVERSATION.id);
  });

  it("cancel closes the confirm without deleting", async () => {
    const user = userEvent.setup();
    const onDelete = vi.fn();
    renderSidebar(onDelete);

    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    await user.click(screen.getByRole("button", { name: "Cancel" }));

    await waitFor(() => {
      expect(screen.queryByText("Delete chat?")).not.toBeInTheDocument();
    });
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("keeps the confirm open when the delete fails, so it stays retryable", async () => {
    const user = userEvent.setup();
    const onDelete = vi.fn().mockRejectedValue(new Error("offline"));
    renderSidebar(onDelete);

    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    await user.click(screen.getByRole("button", { name: "Delete" }));

    expect(onDelete).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Delete chat?")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Delete" }));
    expect(onDelete).toHaveBeenCalledTimes(2);
  });

  it("does not fire a second delete while the first is in flight", async () => {
    const user = userEvent.setup();
    let settle: () => void = () => undefined;
    const onDelete = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          settle = resolve;
        }),
    );
    renderSidebar(onDelete);

    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    await user.click(screen.getByRole("button", { name: "Delete" }));
    await user.click(screen.getByRole("button", { name: "Delete" }));

    expect(onDelete).toHaveBeenCalledTimes(1);

    settle();
    await waitFor(() => {
      expect(screen.queryByText("Delete chat?")).not.toBeInTheDocument();
    });
  });

  // Dismissal stays available mid-flight, so a request can outlive its own
  // dialog; landing late it must not close the confirmation for a different
  // chat that has been opened since.
  it("a late-landing delete does not close another chat's confirmation", async () => {
    const user = userEvent.setup();
    let settleFirst: () => void = () => undefined;
    const onDelete = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          settleFirst = resolve;
        }),
    );
    renderSidebar(onDelete, [CONVERSATION, SECOND_CONVERSATION]);

    await user.click(screen.getByLabelText("Options for Quarterly digest"));
    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    await user.click(screen.getByRole("button", { name: "Delete" }));
    await user.click(screen.getByRole("button", { name: "Cancel" }));

    await user.click(screen.getByLabelText("Options for Rotate GitHub token"));
    await user.click(screen.getByRole("menuitem", { name: /delete/i }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/Rotate GitHub token/)).toBeInTheDocument();

    settleFirst();
    await waitFor(() => {
      expect(onDelete).toHaveBeenCalledTimes(1);
    });
    expect(within(dialog).getByText("Delete chat?")).toBeInTheDocument();
    expect(within(dialog).getByText(/Rotate GitHub token/)).toBeInTheDocument();
  });

  // A single pending marker would forget chat A the moment B was submitted,
  // letting A's still-hung request be fired a second time.
  it("tracks every in-flight target, not just the most recent one", async () => {
    const user = userEvent.setup();
    const settles = new Map<string, () => void>();
    const onDelete = vi.fn(
      (id: string) =>
        new Promise<void>((resolve) => {
          settles.set(id, resolve);
        }),
    );
    renderSidebar(onDelete, [CONVERSATION, SECOND_CONVERSATION]);

    async function submitDelete(title: string) {
      await user.click(screen.getByLabelText(`Options for ${title}`));
      await user.click(screen.getByRole("menuitem", { name: /delete/i }));
      await user.click(screen.getByRole("button", { name: "Delete" }));
    }

    await submitDelete("Quarterly digest");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await submitDelete("Rotate GitHub token");
    await user.click(screen.getByRole("button", { name: "Cancel" }));

    settles.get(SECOND_CONVERSATION.id)?.();
    await waitFor(() => {
      expect(onDelete).toHaveBeenCalledTimes(2);
    });

    // The first request is still hung; re-confirming it must not fire again.
    await submitDelete("Quarterly digest");
    expect(onDelete).toHaveBeenCalledTimes(2);

    settles.get(CONVERSATION.id)?.();
    await waitFor(() => {
      expect(screen.queryByText("Delete chat?")).not.toBeInTheDocument();
    });
  });

  it("clicking the row body selects the conversation instead of deleting", async () => {
    const user = userEvent.setup();
    const { onSelect, onDelete } = renderSidebar();

    await user.click(screen.getByText("Quarterly digest"));

    expect(onSelect).toHaveBeenCalledWith(CONVERSATION.id);
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("shows an inactive conversation draft when the owner matches", () => {
    seedDraft(USER.id, "Finish the quarterly summary");

    const { container } = renderSidebar(
      undefined,
      [CONVERSATION],
      SECOND_CONVERSATION.id,
    );

    expect(
      screen.getByText("Finish the quarterly summary"),
    ).toBeInTheDocument();
    expect(container.querySelector(".lucide-pencil-line")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Quarterly digest" }),
    ).toHaveAccessibleDescription("Draft: Finish the quarterly summary");
  });

  it("does not show a draft owned by another user", () => {
    seedDraft("previous-user", "Private draft from another account");

    const { container } = renderSidebar(
      undefined,
      [CONVERSATION],
      SECOND_CONVERSATION.id,
    );

    expect(
      screen.queryByText("Private draft from another account"),
    ).not.toBeInTheDocument();
    expect(
      container.querySelector(".lucide-pencil-line"),
    ).not.toBeInTheDocument();
  });

  it("does not show the draft preview on the active conversation", () => {
    seedDraft(USER.id, "Visible in the active composer");

    const { container } = renderSidebar();

    expect(
      screen.queryByText("Visible in the active composer"),
    ).not.toBeInTheDocument();
    expect(
      container.querySelector(".lucide-pencil-line"),
    ).not.toBeInTheDocument();
  });

  it("collapses draft whitespace into a single preview line", () => {
    seedDraft(USER.id, "  First line\n\n second\tline   and final words  ");

    renderSidebar(undefined, [CONVERSATION], SECOND_CONVERSATION.id);

    expect(
      screen.getByText("First line second line and final words"),
    ).toBeInTheDocument();
  });

  it("shows no draft line and still selects when no draft exists", async () => {
    const user = userEvent.setup();
    const { container, onSelect, onDelete } = renderSidebar(
      undefined,
      [CONVERSATION],
      SECOND_CONVERSATION.id,
    );

    expect(
      container.querySelector(".lucide-pencil-line"),
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Quarterly digest" }));

    expect(onSelect).toHaveBeenCalledWith(CONVERSATION.id);
    expect(onDelete).not.toHaveBeenCalled();
  });
});

describe("NyxAgent row controls", () => {
  const row: Conversation = { ...CONVERSATION, id: `nyxa-${"a".repeat(32)}` };
  function nyxSidebar(conversation: Conversation, onRename = vi.fn()) {
    render(
      <TooltipProvider>
        <AssistantSidebar
          conversations={[conversation]}
          activeConversationId={row.id}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={vi.fn()}
          onRename={onRename}
        />
      </TooltipProvider>,
    );
    return onRename;
  }
  it("renames through a dirty-gated validated form", async () => {
    const user = userEvent.setup();
    const rename = nyxSidebar(row);
    await user.click(screen.getByRole("button", { name: `Options for ${row.title}` }));
    await user.click(screen.getByRole("menuitem", { name: "Rename" }));
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    const input = within(screen.getByRole("form", { name: "Rename chat" })).getByRole("textbox");
    await user.clear(input);
    await user.type(input, "New title");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(rename).toHaveBeenCalledExactlyOnceWith(row.id, "New title"));
  });
  it("allows deleting an active turn and explains that it will stop", async () => {
    const user = userEvent.setup();
    const onDelete = vi.fn();
    render(
      <TooltipProvider>
        <AssistantSidebar
          conversations={[{ ...row, active_turn: { turn_id: "running", started_at: row.created_at } }]}
          activeConversationId={row.id}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={onDelete}
        />
      </TooltipProvider>,
    );
    await user.click(screen.getByRole("button", { name: `Options for ${row.title}` }));
    expect(screen.getByRole("menuitem", { name: "Delete" })).not.toHaveAttribute("aria-disabled", "true");
    await user.click(screen.getByRole("menuitem", { name: "Delete" }));
    expect(screen.getByText(/running reply will stop/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Delete" }));
    expect(onDelete).toHaveBeenCalledExactlyOnceWith(row.id);
  });
});

describe("NyxBot agents in the sidebar", () => {
  const at = "2026-09-28T00:00:00.000Z";
  function agent(fields: Partial<AssistantAgent>): AssistantAgent {
    return {
      id: "agent-nyxbot",
      kind: "nyxbot",
      name: "NyxBot",
      description: "",
      display_name: null,
      persona: null,
      specialty: null,
      created_by: "user",
      status: "idle",
      services: [],
      account_read: true,
      guest_access: {},
      pending_requests: [],
      last_reply: null,
      home_conversation_id: null,
      memory_count: 0,
      created_at: at,
      last_active_at: at,
      destroyed_at: null,
      pending_acknowledgements: 0,
      channels: [],
      ...fields,
    };
  }
  const agents = [
    agent({ channels: [{ id: "c1", platform: "telegram", bot_label: "Home", status: "active" }] }),
    agent({
      id: "agent-researcher",
      kind: "specialist",
      name: "researcher",
      status: "running",
      pending_acknowledgements: 2,
    }),
    agent({ id: "agent-mailer", kind: "specialist", name: "mailer", status: "destroyed", destroyed_at: at }),
  ];
  const thread: Conversation = {
    id: `nyxa-${"c".repeat(32)}`,
    title: "Morning briefing",
    created_at: at,
    last_message_at: at,
    channel: { platform: "telegram" },
  };

  function renderAgents(
    model: Partial<SidebarAgents> = {},
    options: { conversations?: readonly Conversation[]; groups?: SidebarGroups; rail?: boolean; mobileDrawer?: boolean; activeConversationId?: string; onRename?: (id: string, title: string) => Promise<void> } = {},
  ) {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
    const handlers = {
      onHome: vi.fn(),
      onSelectAgent: vi.fn(),
      onNewThread: vi.fn(),
      onNewAgent: vi.fn(),
    };
    const onSelect = vi.fn();
    const onDelete = vi.fn();
    // The chat header's slot, where the sidebar puts the "Threads" menu.
    const slot = document.body.appendChild(document.createElement("div"));
    onTestFinished(() => slot.remove());
    render(
      <QueryClientProvider client={queryClient}>
      <TooltipProvider>
        <AssistantThreadsContext value={slot}>
        <AssistantMobileThreadsContext value={options.mobileDrawer ?? Boolean(model.mobileThreadList)}>
        <SidebarRailContext value={options.rail ?? false}>
        <AssistantSidebar
          conversations={options.conversations ?? []}
          groups={options.groups}
          activeConversationId={options.activeConversationId ?? thread.id}
          onNewChat={vi.fn()}
          onSelect={onSelect}
          onDelete={onDelete}
          onRename={options.onRename}
          agents={{
            agents,
            selectedAgentId: "agent-nyxbot",
            threads: [thread],
            ...handlers,
            ...model,
          }}
        />
        </SidebarRailContext>
        </AssistantMobileThreadsContext>
        </AssistantThreadsContext>
      </TooltipProvider>
      </QueryClientProvider>,
    );
    return { ...handlers, onSelect, onDelete, queryClient, slot };
  }
  /** Opens the header's "Threads" menu and returns what is in it. */
  async function openThreads(user: ReturnType<typeof userEvent.setup>, name = /^Threads with NyxBot/) {
    await user.click(screen.getByRole("button", { name }));
    return within(screen.getByRole("dialog", { name: /^Threads with/ }));
  }

  it.each([false, true])("keeps Machines in the workspace navigation when CMA is enabled (rail=%s)", (rail) => {
    accountMocks.nyxagent = true;
    renderAgents({}, { rail });
    expect(screen.getByRole("link", { name: "Machines" })).toHaveAttribute("data-to", "/assistant/machines");
    expect(screen.queryByRole("link", { name: "Sandboxes" })).not.toBeInTheDocument();
  });

  it.each([false, true])(
    "shows translated activity in the sidebar and rail (rail=%s)",
    async (rail) => {
      useAuthStore.setState({
        user: {
          ...USER,
          capabilities: {
            billing_available: true,
            enabled_features: ["assistant:avatars"],
          },
        },
      });
      const researcher = {
        ...agents[1]!,
        pending_acknowledgements: 0,
        activity: [
          { conversation_id: "queued", state: "waiting" as const },
          { conversation_id: "live", state: "drafting" as const },
        ],
      };
      const { queryClient } = renderAgents(
        { agents: [agents[0]!, researcher], selectedAgentId: researcher.id },
        { rail },
      );
      const button = screen.getByRole("button", {
        name: /researcher, specialist, Writing/,
      });
      const badge = button.querySelector('[data-avatar-activity="drafting"]');
      expect(badge).toHaveAttribute("width", "12");
      expect(badge).toHaveAttribute("aria-hidden", "true");
      expect(button.querySelector(".bg-success")).toBeNull();
      if (rail) {
        await userEvent.click(button);
        expect(
          await screen.findByRole("button", { name: "New chat" }),
        ).toBeVisible();
        expect(
          document.body.querySelectorAll('[data-avatar-activity="drafting"]'),
        ).toHaveLength(2);
      }
      queryClient.clear();
    },
  );

  it.each([false, true])(
    "uses the resolved idle state for stale running dots (rail=%s)",
    (rail) => {
      useAuthStore.setState({
        user: {
          ...USER,
          capabilities: {
            billing_available: true,
            enabled_features: ["assistant:avatars"],
          },
        },
      });
      renderAgents({ activityMood: () => "idle" }, { rail });
      const button = screen.getByRole("button", {
        name: "researcher, specialist, Idle, 2 pending requests",
      });
      expect(button.querySelector(".bg-success")).toBeNull();
      expect(button.querySelector("[data-avatar-activity]")).toBeNull();
      expect(Boolean(button.querySelector(".bg-muted-foreground"))).toBe(!rail);
    },
  );

  it.each([
    [1, "1 pending request"],
    [2, "2 pending requests"],
  ])(
    "announces Waiting for approval with a plural-safe request count (%s)",
    (count, phrase) => {
      useAuthStore.setState({
        user: {
          ...USER,
          capabilities: {
            billing_available: true,
            enabled_features: ["assistant:avatars"],
          },
        },
      });
      const researcher = { ...agents[1]!, pending_acknowledgements: count };
      renderAgents({ agents: [researcher], activityMood: () => "approval" });
      expect(
        screen.getByRole("button", {
          name: `researcher, specialist, Waiting for approval, ${phrase}`,
        }),
      ).toBeVisible();
    },
  );

  it.each(["pointer", "keyboard"])("keeps the channel Rename input focused after closing its menu with %s", async (interaction) => {
    const user = userEvent.setup();
    const row: Conversation = {
      ...thread,
      channel: { platform: "telegram", channel_agent_id: "topics", bot_label: "Topics bot", parent_chat_id: "engineering", parent_title: "Engineering group", thread_id: "1" },
    };
    const onRename = vi.fn().mockResolvedValue(undefined);
    const { onSelect } = renderAgents({ threads: [row] }, { onRename });
    await openThreads(user);
    const header = screen.getByRole("button", { name: "Engineering group on Telegram, 1 thread" });
    const options = screen.getByRole("button", { name: `Options for ${row.title}` });
    if (interaction === "keyboard") {
      options.focus();
      await user.keyboard("{Enter}{ArrowDown}{Enter}");
    } else {
      await user.click(options);
      await user.click(screen.getByRole("menuitem", { name: "Rename" }));
    }
    const input = within(screen.getByRole("form", { name: "Rename chat" })).getByRole("textbox");
    await waitFor(() => expect(input).toHaveFocus());
    await user.keyboard("{End} renamed");
    expect(input).toHaveValue(`${row.title} renamed`);
    expect(header).not.toHaveFocus();
    expect(onSelect).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onRename).toHaveBeenCalledExactlyOnceWith(row.id, `${row.title} renamed`));
  });

  it("shows channel source groups in the full mobile thread list, with unique generic titles", async () => {
    const onBackToWorkspace = vi.fn();
    const source = { platform: "lark", channel_agent_id: "lark-bot", bot_label: "NyxBot",
      chat_kind: "group", parent_chat_id: "engineering", parent_title: "Engineering" };
    const first = { ...thread, title: "Thread · 2026-11-02 10:16 UTC", created_at: "2026-11-02T10:16:12Z",
      channel: { ...source, thread_id: "child-1", chat_id: "child-1" } };
    const second = { ...first, id: "nyxa-second", created_at: "2026-11-02T10:16:45Z",
      channel: { ...source, thread_id: "child-2", chat_id: "child-2" } };
    const { onSelect } = renderAgents({ mobileThreadList: true, onBackToWorkspace,
      threads: [first, second, { ...thread, id: "direct", channel: null }] });
    const sourceButton = screen.getByRole("button", { name: "Engineering on Lark, 2 threads" });
    expect(sourceButton).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Lark · Bot: NyxBot")).toBeVisible();
    expect(screen.getByRole("heading", { name: "Personal conversations" })).toBeVisible();
    expect(screen.getByRole("heading", { name: "Connected bot chats" })).toBeVisible();
    expect(screen.queryByText("Channel chat")).not.toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: /^Thread · .*10:16:45/ }));
    expect(onSelect).toHaveBeenCalledWith(second.id);
    await user.click(screen.getByRole("button", { name: "Back to workspace" }));
    expect(onBackToWorkspace).toHaveBeenCalledOnce();
    await user.type(screen.getByRole("searchbox", { name: "Search threads" }), "Engineering");
    expect(screen.queryByRole("button", { name: "Morning briefing" })).not.toBeInTheDocument();
    expect(sourceButton).toHaveAttribute("aria-expanded", "true");
  });

  it("groups read-only guest rows by source even when specialist use is restricted", async () => {
    const source = { platform: "lark", channel_agent_id: "lark-bot", bot_label: "Support bot",
      chat_kind: "group", chat_id: "support", chat_title: "Shared support" };
    const first = { ...thread, id: `org-guest-${"a".repeat(32)}`, title: "Guest conversation",
      read_only: true, channel: source };
    const second = { ...first, id: `org-guest-${"b".repeat(32)}` };
    const { onSelect, onNewThread } = renderAgents({
      selectedAgentId: "agent-researcher",
      agents: agents.map((row) => row.id === "agent-researcher" ? { ...row, owner_kind: "org", can_use: false } : row),
      mobileThreadList: true,
      threads: [first, second, thread],
    });
    expect(screen.getByRole("button", { name: "Shared support on Lark, 2 threads" })).toBeVisible();
    expect(screen.queryByRole("button", { name: /Options for Guest conversation/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Morning briefing" })).not.toBeInTheDocument();
    await userEvent.setup().click(screen.getAllByRole("button", { name: "Guest conversation" })[0]!);
    expect(onSelect).toHaveBeenCalledWith(first.id);
    expect(onNewThread).not.toHaveBeenCalled();
  });

  it("searches every matching source thread beyond the initial five-row limit", async () => {
    const rows = Array.from({ length: 8 }, (_, index) => ({ ...thread, id: `nyxa-source-${index}`, title: `Topic ${index}`,
      channel: { platform: "lark", channel_agent_id: "lark-bot", bot_label: "Office", chat_kind: "group",
        parent_chat_id: "engineering", parent_title: "Engineering", thread_id: `child-${index}` } }));
    renderAgents({ mobileThreadList: true, onBackToWorkspace: vi.fn(), threads: rows });
    await userEvent.setup().type(screen.getByRole("searchbox", { name: "Search threads" }), "Lark");
    expect(screen.getAllByRole("button", { name: /^Topic \d$/ })).toHaveLength(8);
    expect(screen.getByRole("button", { name: "Engineering on Lark, 8 threads" })).toHaveAttribute("aria-expanded", "true");
  });

  it("keeps older unread, working and drafted source rows in the preview", () => {
    const rows = Array.from({ length: 8 }, (_, index) => ({ ...thread, id: `nyxa-preview-${index}`, title: `Discussion ${index}`,
      channel: { platform: "lark", channel_agent_id: "office", bot_label: "Office", parent_chat_id: "engineering",
        parent_title: "Engineering", thread_id: `child-${index}` },
      active_turn: index === 5 ? { turn_id: "running", started_at: at } : null }));
    useAssistantDraftStore.getState().saveDraft(USER.id, `conv:${rows[6]!.id}`, "Finish this discussion");
    renderAgents({ mobileThreadList: true, onBackToWorkspace: vi.fn(), threads: rows,
      unreadThreadIds: new Set([rows[5]!.id]) });
    expect(screen.getByRole("button", { name: "Engineering on Lark, 8 threads, working, unread" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Discussion 5, unread" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Discussion 6" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Discussion 7" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show 1 more" })).toBeVisible();
  });

  it("keeps pin and unpin destinations visible and returns focus to the moved row", async () => {
    const rows = [thread.id, "nyxa-inactive"].map((id, index) => ({ ...thread, id, title: `Discussion ${index}`,
      channel: { platform: "lark", channel_agent_id: "office", bot_label: "Office", parent_chat_id: "engineering",
        parent_title: "Engineering", thread_id: `child-${index}` } }));
    renderAgents({ mobileThreadList: true, onBackToWorkspace: vi.fn(), threads: rows });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Options for Discussion 1" }));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Options for Discussion 1" })).toHaveFocus());
    expect(screen.getByRole("button", { name: "Discussion 1" })).toBeVisible();
    const sourceHeaders = screen.getAllByRole("button", { name: "Engineering on Lark, 1 thread" });
    expect(new Set(sourceHeaders.map((header) => header.getAttribute("data-channel-source"))).size).toBe(2);
    await user.click(sourceHeaders[1]!);
    await user.click(screen.getByRole("button", { name: "Options for Discussion 1" }));
    await user.click(screen.getByRole("menuitem", { name: "Unpin chat" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Options for Discussion 1" })).toHaveFocus());
    expect(screen.getByRole("button", { name: "Discussion 1" })).toBeVisible();
  });

  it("shows every source header even when earlier sources have more than five threads", () => {
    const rows = Array.from({ length: 8 }, (_, index) => ({ ...thread, id: `nyxa-parent-${index}`, title: `Discussion ${index}`,
      channel: { platform: "lark", channel_agent_id: "office", bot_label: "Office", parent_chat_id: `parent-${index}`,
        parent_title: `Team ${index}`, thread_id: `child-${index}` } }));
    renderAgents({ mobileThreadList: true, onBackToWorkspace: vi.fn(), threads: rows });
    expect(screen.getByRole("button", { name: "Team 7 on Lark, 1 thread" })).toBeVisible();
  });

  it("lists pinned topics of two source chats ahead of the ordinary ones", async () => {
    const user = userEvent.setup();
    const rows = ["Engineering", "Support"].flatMap((parent) => Array.from({ length: 7 }, (_, index) => ({
      ...thread, id: `nyxa-${parent}-${index}`, title: `${parent} topic ${index}`,
      channel: { platform: "telegram", channel_agent_id: "topics", bot_label: "Topics bot", parent_chat_id: parent, parent_title: `${parent} group`, thread_id: String(index) },
    })));
    const pinned = rows.filter((_, index) => index % 7 >= 5);
    for (const row of pinned) useAssistantPinsStore.getState().toggle(USER.id, row.id);
    renderAgents({ threads: rows });
    const menu = await openThreads(user);
    const titles = menu.getAllByRole("button", { name: /^Options for / }).map((button) => button.getAttribute("aria-label")!.slice("Options for ".length));
    expect(titles.slice(0, 4).sort()).toEqual(pinned.map((row) => row.title).sort());
    expect(menu.getAllByLabelText("Pinned chat")).toHaveLength(4);
    for (const row of pinned) {
      const source = menu.getByRole("button", { name: row.title }).closest("section")!;
      expect(within(source).getByText(row.channel.parent_title)).toBeVisible();
    }
  });

  it.each([true, false])("sorts rail pins before the eight-chat limit (selected agent: %s)", async (selected) => {
    const user = userEvent.setup();
    const rows = [...Array.from({ length: 9 }, (_, index) => ({ ...thread, id: `nyxa-${index}`, title: `Chat ${index}` })), thread];
    useAssistantPinsStore.getState().toggle(USER.id, thread.id);
    const { queryClient } = renderAgents({
      threads: selected ? rows : [], selectedAgentId: selected ? "agent-nyxbot" : "agent-researcher",
    }, { rail: true });
    queryClient.setQueryData(nyxBotQueryKeys.threads(USER.id, "agent-nyxbot"), rows);
    await user.click(screen.getByRole("button", { name: /^NyxBot/ }));
    const list = within(screen.getByRole("list", { name: "NyxBot chats" }));
    expect(list.getAllByRole("button")).toHaveLength(8);
    expect(list.getAllByRole("button")[0]).toHaveAccessibleName(thread.title);
    expect(list.getByRole("button", { name: thread.title })).toHaveAttribute("aria-current", "page");
    expect(list.getByLabelText("Pinned chat")).toBeVisible();
    expect(rows[0]?.title).toBe("Chat 0");
  });

  it.each([true, false])("keeps rail channel pins in their original scope slots (selected: %s)", async (selected) => {
    const user = userEvent.setup();
    const own = { ...thread, id: "nyxa-own", title: "Own", channel: null };
    const botRows = (bot: string, count: number) => Array.from({ length: count }, (_, index) => ({
      ...thread, id: `nyxa-${bot}-${index}`, title: `${bot} ${index}`,
      channel: { platform: "telegram", channel_agent_id: bot, bot_label: bot },
    }));
    const first = botRows("First", 2);
    const second = botRows("Second", 7);
    const rows = [first[0]!, second[0]!, own, first[1]!, ...second.slice(1)];
    useAssistantPinsStore.getState().toggle(USER.id, second[6]!.id);
    const { queryClient } = renderAgents({ threads: selected ? rows : [], selectedAgentId: selected ? "agent-nyxbot" : "agent-researcher" }, { rail: true });
    queryClient.setQueryData(nyxBotQueryKeys.threads(USER.id, "agent-nyxbot"), rows);
    await user.click(screen.getByRole("button", { name: /^NyxBot/ }));
    const list = within(screen.getByRole("list", { name: "NyxBot chats" }));
    expect(list.getAllByRole("button").map((button) => button.getAttribute("aria-label"))).toEqual([
      "First 0", "Second 6", "Own", "First 1", "Second 0", "Second 1", "Second 2", "Second 3",
    ]);
    act(() => useAssistantPinsStore.getState().toggle(USER.id, second[6]!.id));
    expect(list.getAllByRole("button").map((button) => button.getAttribute("aria-label"))).toEqual(rows.slice(0, 8).map((row) => row.title));
  });

  it.each([null, { seq: 2, status: "completed", text: "Hello", created_at: at }])(
    "shows a newly created idle specialist with last reply %j",
    async (last_reply) => {
      const user = userEvent.setup();
      const { onSelectAgent } = renderAgents({ agents: [agent({}), agent({
        id: "new-specialist", kind: "specialist", name: "restaurant",
        home_conversation_id: `nyxa-${"d".repeat(32)}`, last_reply,
      })] });
      await user.click(screen.getByRole("button", { name: /restaurant.*specialist, Idle/ }));
      expect(onSelectAgent).toHaveBeenCalledWith("new-specialist");
    },
  );

  it("distinguishes a loading roster from an empty roster", () => {
    renderAgents({ agents: [], loading: true });
    expect(screen.getByText("Loading agents...")).toBeInTheDocument();
    expect(screen.queryByText("No agents to show.")).not.toBeInTheDocument();
    cleanup();
    renderAgents({ agents: [] });
    expect(screen.getByText("No agents to show.")).toBeInTheDocument();
  });

  it.each([false, true])("shows a retryable roster failure, including rail=%s", async (rail) => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    renderAgents({ agents: [], loadError: "Could not load agents.", onRetry }, { rail });
    expect(screen.queryByText("No agents to show.")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Retry/ }));
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("retains visible agents when refreshing the roster fails", () => {
    renderAgents({ loadError: "Could not refresh agents.", onRetry: vi.fn() });
    expect(screen.getByRole("alert")).toHaveTextContent("Could not refresh agents.");
    expect(screen.getByRole("button", { name: /researcher.*specialist/ })).toBeInTheDocument();
  });

  it("pins NyxBot first and marks the open agent, with its threads in the chat header", async () => {
    const user = userEvent.setup();
    const { onSelect, onNewThread, slot } = renderAgents();
    const nav = screen.getByRole("navigation");
    const rows = within(nav).getAllByRole("button", { name: /personal agent|, specialist/ });
    expect(rows.map((button) => button.getAttribute("aria-label"))).toEqual([
      "NyxBot — your personal agent",
      "researcher, specialist, Working, 2 pending requests",
    ]);
    expect(rows[0]).toHaveAttribute("aria-current", "page");
    expect(rows[0]).toHaveTextContent("Telegram");
    // No thread nests in the sidebar; the header's menu holds them all.
    expect(within(nav).queryByRole("button", { name: thread.title })).not.toBeInTheDocument();
    const trigger = within(slot).getByRole("button", { name: "Threads with NyxBot" });

    let menu = await openThreads(user);
    await user.click(menu.getByRole("button", { name: thread.title }));
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(thread.id);
    await waitFor(() => expect(trigger).toHaveAttribute("aria-expanded", "false"));

    menu = await openThreads(user);
    await user.click(menu.getByRole("button", { name: "New chat with NyxBot" }));
    expect(onNewThread).toHaveBeenCalledExactlyOnceWith("agent-nyxbot");
    await waitFor(() => expect(trigger).toHaveAttribute("aria-expanded", "false"));
    // Only the chats of earlier engines are listed under "Chats"; none here.
    expect(screen.queryByText("Chats")).not.toBeInTheDocument();
  });

  it("lists every chat in the menu, pinned first, and searches them", async () => {
    const user = userEvent.setup();
    const chats: Conversation[] = Array.from({ length: 12 }, (_, index) => ({
      ...thread, id: `regular-${index}`, title: `Regular chat ${index + 1}`, channel: null,
      last_message_at: new Date(Date.parse(at) - index * 1000).toISOString(),
    }));
    useAssistantPinsStore.getState().toggle(USER.id, chats[9]!.id);
    renderAgents({ threads: chats });
    const menu = await openThreads(user);
    const titles = () => menu.getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.getAttribute("aria-label"));
    const search = menu.getByRole("searchbox", { name: "Search threads" });
    expect(search).toHaveFocus();
    expect(titles()).toEqual([chats[9]!, ...chats.filter((_, index) => index !== 9)].map((chat) => chat.title));
    expect(within(menu.getByRole("region", { name: "Pinned" })).getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(1);
    await user.type(search, "chat 1");
    expect(titles()).toEqual(["Regular chat 10", "Regular chat 1", "Regular chat 11", "Regular chat 12"]);
    await user.click(menu.getByRole("button", { name: "Clear search" }));
    expect(titles()).toHaveLength(12);
  });

  it("opens the agent's details from the menu", async () => {
    const user = userEvent.setup();
    const onAgentDetails = vi.fn();
    renderAgents({ onAgentDetails });
    await user.click((await openThreads(user)).getByRole("button", { name: "Agent details" }));
    expect(onAgentDetails).toHaveBeenCalledExactlyOnceWith("agent-nyxbot");
    expect(screen.queryByRole("dialog", { name: "Threads with NyxBot" })).not.toBeInTheDocument();
  });

  it("confirms a delete from the menu and returns focus to its button", async () => {
    const user = userEvent.setup();
    const { onDelete } = renderAgents();
    const menu = await openThreads(user);
    await user.click(menu.getByRole("button", { name: `Options for ${thread.title}` }));
    await user.click(screen.getByRole("menuitem", { name: "Delete" }));
    const confirm = screen.getByRole("dialog", { name: "Delete chat?" });
    expect(onDelete).not.toHaveBeenCalled();
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));
    expect(onDelete).toHaveBeenCalledExactlyOnceWith(thread.id);
    await waitFor(() => expect(confirm).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("button", { name: "Threads with NyxBot" })).toHaveFocus());
  });

  it("cancels a rename with Escape and leaves the menu open", async () => {
    const user = userEvent.setup();
    renderAgents({ threads: [{ ...thread, channel: null }] }, { onRename: vi.fn() });
    const menu = await openThreads(user);
    await user.click(menu.getByRole("button", { name: `Options for ${thread.title}` }));
    await user.click(screen.getByRole("menuitem", { name: "Rename" }));
    await waitFor(() => expect(within(screen.getByRole("form", { name: "Rename chat" })).getByRole("textbox")).toHaveFocus());
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("form", { name: "Rename chat" })).not.toBeInTheDocument();
    expect(menu.getByRole("button", { name: thread.title })).toBeVisible();
  });

  it("fills the header from the rail too, and never from the mobile drawer", () => {
    const rail = renderAgents({}, { rail: true });
    expect(within(rail.slot).getByRole("button", { name: "Threads with NyxBot" })).toBeInTheDocument();
    cleanup();
    const drawer = renderAgents({ onBackToWorkspace: vi.fn() }, { mobileDrawer: true });
    expect(drawer.slot).toBeEmptyDOMElement();
  });

  it("shows specialist status and pending requests, and selects an agent", async () => {
    const user = userEvent.setup();
    const { onSelectAgent, onNewAgent } = renderAgents();
    const researcher = screen.getByRole("button", {
      name: "researcher, specialist, Working, 2 pending requests",
    });
    expect(researcher).not.toHaveAttribute("aria-current");
    expect(researcher).toHaveTextContent("2");
    await user.click(researcher);
    expect(onSelectAgent).toHaveBeenCalledWith("agent-researcher");
    await user.click(screen.getByRole("button", { name: "Create new agent" }));
    await user.click(screen.getByRole("menuitem", { name: "Personal agent" }));
    expect(onNewAgent).toHaveBeenCalledWith("personal", screen.getByRole("button", { name: "Create new agent" }));
  });

  it("keeps agent buttons and keyboard focus when selection changes", async () => {
    const user = userEvent.setup();
    function SelectableSidebar() {
      const [selectedAgentId, setSelectedAgentId] = useState("agent-nyxbot");
      return <TooltipProvider>
        <AssistantSidebar
          conversations={[]}
          activeConversationId={thread.id}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={vi.fn()}
          agents={{
            agents,
            selectedAgentId,
            threads: [thread],
            onHome: vi.fn(),
            onSelectAgent: setSelectedAgentId,
            onNewThread: vi.fn(),
            onNewAgent: vi.fn(),
          }}
        />
      </TooltipProvider>;
    }
    render(<SelectableSidebar />);
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    const researcher = screen.getByRole("button", { name: /^researcher, specialist/ });
    expect(nyxbot).toHaveAttribute("aria-current", "page");
    researcher.focus();
    await user.keyboard("{Enter}");
    expect(researcher).toHaveFocus();
    expect(researcher).toHaveAttribute("aria-current", "page");
    expect(nyxbot).not.toHaveAttribute("aria-current");
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    nyxbot.focus();
    await user.keyboard("{Enter}");
    expect(nyxbot).toHaveFocus();
    expect(nyxbot).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: /^researcher, specialist/ })).toBe(researcher);
  });

  it("preserves the focused agent and workspace links when leaving Plugins for chat", async () => {
    const user = userEvent.setup();
    function Workspace() {
      const [chat, setChat] = useState(false);
      return <TooltipProvider>
        <AssistantSidebar
          activeView={chat ? "chat" : "plugins"}
          conversations={[]}
          activeConversationId={undefined}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={vi.fn()}
          agents={{
            agents,
            selectedAgentId: chat ? "agent-nyxbot" : undefined,
            threads: [],
            onHome: vi.fn(),
            onSelectAgent: () => setChat(true),
            onNewThread: vi.fn(),
            onNewAgent: vi.fn(),
          }}
        />
      </TooltipProvider>;
    }
    render(<Workspace />);
    const plugins = screen.getByRole("link", { name: "Plugins" });
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    expect(plugins).toHaveAttribute("aria-current", "page");
    nyxbot.focus();
    await user.keyboard("{Enter}");
    expect(nyxbot).toHaveFocus();
    expect(screen.getByRole("link", { name: "Plugins" })).toBe(plugins);
    expect(plugins).not.toHaveAttribute("aria-current");
  });

  it("keeps NyxBot and its avatar mounted when New chat hides the destroyed agents again", async () => {
    const user = userEvent.setup();
    const { onHome } = renderAgents();
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    const avatar = nyxbot.querySelector("img");
    expect(avatar).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Show destroyed (1)" }));
    expect(screen.getByRole("button", { name: "mailer, specialist, Destroyed" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "New chat" }));
    expect(onHome).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: "mailer, specialist, Destroyed" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    expect(avatar).toBeInTheDocument();
  });

  it("keeps destroyed specialists behind a toggle, dimmed", async () => {
    const user = userEvent.setup();
    renderAgents();
    expect(screen.queryByRole("button", { name: /^mailer/ })).not.toBeInTheDocument();
    expect(screen.queryByText("Older destroyed agents not shown.")).not.toBeInTheDocument();
    const toggle = screen.getByRole("button", { name: "Show destroyed (1)" });
    await user.click(toggle);
    const mailer = screen.getByRole("button", { name: "mailer, specialist, Destroyed" });
    expect(mailer.className).toContain("opacity-50");
    expect(screen.getByRole("button", { name: "Hide destroyed" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("explains the bounded archive under the destroyed toggle", async () => {
    const user = userEvent.setup();
    renderAgents({ destroyedTruncated: true });
    expect(screen.getByText("Older destroyed agents not shown.")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Show destroyed (1)" }));
    expect(screen.getByRole("button", { name: "mailer, specialist, Destroyed" })).toBeVisible();
    expect(screen.getByText("Older destroyed agents not shown.")).toBeVisible();
  });

  it.each([["sidebar", {}], ["rail", { rail: true }], ["mobile drawer", { mobileDrawer: true }]])(
    "creates an agent or a crew, for the person or an organization, from one menu in the %s", async (_name, place) => {
      const user = userEvent.setup();
      const onNewGroup = vi.fn();
      const { onNewAgent } = renderAgents(
        { canCreateForOrg: true },
        { ...place, groups: { groups: [], onSelectGroup: vi.fn(), onNewGroup } },
      );
      const names = ["Personal agent", "Personal crew", "Organization agent", "Organization crew"];
      for (const name of names) {
        await user.click(screen.getByRole("button", { name: "Create new agent" }));
        expect(screen.getAllByRole("menuitem").map((item) => item.textContent)).toEqual(names);
        await user.click(screen.getByRole("menuitem", { name }));
      }
      expect(onNewAgent.mock.calls.map(([owner]) => owner)).toEqual(["personal", "org"]);
      expect(onNewGroup.mock.calls.map(([owner]) => owner)).toEqual(["personal", "org"]);
      for (const [, opener] of [...onNewAgent.mock.calls, ...onNewGroup.mock.calls]) {
        expect(opener).toBe(screen.getByRole("button", { name: "Create new agent" }));
      }
    },
  );

  it("reports a pin that could not be saved once, beside the threads", async () => {
    const user = userEvent.setup();
    renderAgents();
    act(() => useAssistantPinsStore.setState({ ownerUserId: useAuthStore.getState().user?.id ?? null, error: "save" }));
    onTestFinished(() => useAssistantPinsStore.setState({ error: null }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    const menu = await openThreads(user, /^Threads with NyxBot$/);
    expect(menu.getByRole("alert")).toHaveTextContent("Could not save pinned chats in this browser.");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("names agents by their display name on one line, the @handle on hover", async () => {
    const user = userEvent.setup();
    renderAgents({
      agents: [
        agent({ display_name: "Nyx" }),
        agent({ id: "agent-writer", kind: "specialist", name: "writer", display_name: "Luna" }),
      ],
    });
    const nyxbot = screen.getByRole("button", { name: "Nyx (@NyxBot) — your personal agent" });
    expect(nyxbot).toHaveTextContent("Nyx");
    expect(nyxbot).not.toHaveTextContent("@NyxBot");
    await user.hover(nyxbot);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("@NyxBot");
    await user.unhover(nyxbot);
    const writer = screen.getByRole("button", { name: "Luna (@writer), specialist, Idle" });
    expect(writer).toHaveTextContent("Luna");
    expect(writer).not.toHaveTextContent("@writer");
    await user.hover(writer);
    await waitFor(() => expect(screen.getByRole("tooltip")).toHaveTextContent("@writer"));
  });

  it("starts new chats with NyxBot and omits the earlier engines' Chats list", () => {
    renderAgents({}, { conversations: [CONVERSATION] });
    expect(screen.getByRole("button", { name: "New chat" })).toBeVisible();
    expect(screen.queryByText("Chats")).not.toBeInTheDocument();
    expect(screen.queryByText("Quarterly digest")).not.toBeInTheDocument();
  });

  it.each([false, true])("offers one New chat, marked current on Home instead of NyxBot (rail=%s)", async (rail) => {
    const user = userEvent.setup();
    const { onHome } = renderAgents({ homeActive: true }, { rail });
    const newChat = screen.getByRole("button", { name: "New chat" });
    expect(newChat).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: /^NyxBot/ })).not.toHaveAttribute("aria-current");
    expect(screen.queryByRole("button", { name: "Home" })).not.toBeInTheDocument();
    await user.click(newChat);
    expect(onHome).toHaveBeenCalledOnce();
  });

  it("lists groups with their members and who is working", async () => {
    const user = userEvent.setup();
    const group = (fields: Partial<AssistantGroup>): AssistantGroup => ({
      id: "nyxg-1",
      name: "Launch crew",
      members: [
        { id: "agent-nyxbot", name: "NyxBot", kind: "nyxbot", destroyed: false, working: false },
        { id: "agent-researcher", name: "researcher", kind: "specialist", destroyed: false, working: true },
      ],
      lead_agent_id: "agent-nyxbot",
      working_agent_ids: ["agent-researcher"],
      message_count: 3,
      last_message_at: at,
      created_at: at,
      ...fields,
    });
    const groups: SidebarGroups = {
      groups: [group({ collaboration: { version: 1, creator_user_id: "owner", membership_revision: 1,
        history_disclosure: "History", can_manage: true, your_request_ids: [], transfer_to_user_id: null,
        guest_access: [], proposals: [], invites: [], unread_count: 4, mention_count: 2 } }), group({ id: "nyxg-2", name: "Quiet", working_agent_ids: [] })],
      selectedGroupId: "nyxg-2",
      onSelectGroup: vi.fn(),
      onNewGroup: vi.fn(),
    };
    renderAgents({}, { groups });
    const crew = screen.getByRole("button", {
      name: "Launch crew, group with NyxBot, researcher, 1 working",
    });
    expect(screen.getByRole("button", { name: "Quiet, group with NyxBot, researcher" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(within(crew).getByLabelText("Unread messages")).toBeVisible();
    expect(within(crew).getByLabelText("2 mentions")).toHaveTextContent("@2");
    expect(screen.getAllByLabelText("Unread messages")).toHaveLength(1);
    await user.click(crew);
    expect(groups.onSelectGroup).toHaveBeenCalledWith("nyxg-1");
    // Crews are created from the one "Create new agent" menu, not a second button.
    expect(screen.queryByRole("button", { name: "New group" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Create new agent" }));
    expect(screen.queryByRole("menuitem", { name: "Organization agent" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Organization crew" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("menuitem", { name: "Personal crew" }));
    expect(groups.onNewGroup).toHaveBeenCalledExactlyOnceWith("personal", screen.getByRole("button", { name: "Create new agent" }));
  });

  it("marks threads, channel chats and crews with unread notifications, leaving collaboration badges alone", async () => {
    const user = userEvent.setup();
    const channelThread: Conversation = {
      id: `nyxa-${"e".repeat(32)}`,
      title: "Family",
      created_at: at,
      last_message_at: at,
      channel: { platform: "telegram", channel_agent_id: "c1", bot_label: "Home", chat_id: "-100", chat_kind: "group", chat_title: "Family" },
    };
    const group = (fields: Partial<AssistantGroup>): AssistantGroup => ({
      id: "nyxg-1",
      name: "Launch crew",
      members: [{ id: "agent-nyxbot", name: "NyxBot", kind: "nyxbot", destroyed: false, working: false }],
      lead_agent_id: "agent-nyxbot",
      working_agent_ids: [],
      message_count: 3,
      last_message_at: at,
      created_at: at,
      ...fields,
    });
    const groups: SidebarGroups = {
      groups: [
        group({}),
        group({ id: "nyxg-2", name: "Quiet" }),
        group({ id: "nyxg-3", name: "Shared", collaboration: { version: 1, creator_user_id: "owner", membership_revision: 1,
          history_disclosure: "History", can_manage: true, your_request_ids: [], transfer_to_user_id: null,
          guest_access: [], proposals: [], invites: [], unread_count: 4, mention_count: 0 } }),
      ],
      onSelectGroup: vi.fn(),
      onNewGroup: vi.fn(),
      unreadGroupIds: new Set(["nyxg-1", "nyxg-3"]),
    };
    renderAgents(
      { threads: [thread, channelThread], unreadThreadIds: new Set([thread.id, channelThread.id]) },
      { groups },
    );
    expect(screen.getByRole("button", { name: "Launch crew, group with NyxBot, unread" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Quiet, group with NyxBot" })).toBeInTheDocument();
    // A collaboration group keeps its own unread badge and gets no second marker.
    const shared = screen.getByRole("button", { name: "Shared, group with NyxBot" });
    expect(within(shared).getByLabelText("Unread messages")).toBeVisible();
    expect(shared.querySelector("[data-unread-marker]")).toBeNull();
    // A thread other than the open one marks the header's button, then its own row and source chat.
    expect(document.querySelectorAll("[data-unread-marker]")).toHaveLength(2);
    const menu = await openThreads(user, /^Threads with NyxBot, unread$/);
    expect(menu.getByRole("button", { name: "Morning briefing, unread" })).toBeInTheDocument();
    expect(menu.getByRole("button", { name: "Family, unread" })).toBeInTheDocument();
    expect(menu.getByRole("button", { name: /^Family on Telegram, 1 thread, unread$/ })).toBeInTheDocument();
  });

  it("shows no unread markers without the notification summary", async () => {
    renderAgents({ threads: [thread] });
    const menu = await openThreads(userEvent.setup(), /^Threads with NyxBot$/);
    expect(menu.getByRole("button", { name: "Morning briefing" })).toBeInTheDocument();
    expect(document.querySelectorAll("[data-unread-marker]")).toHaveLength(0);
  });

  it("hides the crew section when there are no personal or organization crews", () => {
    renderAgents({}, { groups: { groups: [], onSelectGroup: vi.fn(), onNewGroup: vi.fn() } });
    expect(screen.queryByRole("region", { name: "Personal crews" })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /crews$/i })).not.toBeInTheDocument();
    expect(screen.queryByText("Chat with several agents at once")).not.toBeInTheDocument();
  });

  describe("by owner", () => {
    const org = (id: string, owner_id: string, owner_name: string, fields: Partial<AssistantAgent> = {}) =>
      agent({ id, kind: "specialist", name: id, owner_kind: "org", owner_id, owner_name, ...fields });
    const crew = (id: string, owner?: { type: "personal" | "org"; id: string; name: string }) => ({
      id, name: id, owner, members: [{ id: "agent-nyxbot", name: "NyxBot", avatar: null, kind: "nyxbot" as const, destroyed: false, working: false }],
      lead_agent_id: "agent-nyxbot", working_agent_ids: [], last_message_at: null, created_at: at, updated_at: at,
    }) as unknown as SidebarGroups["groups"][number];
    // As the server sends them: newest activity first, owners interleaved, two organizations with one name.
    const mixed = [
      org("zeta-one", "org-z", "Zeta"),
      agent({ id: "writer", kind: "specialist", name: "writer" }),
      org("acme-b", "org-b", "Acme"),
      org("lent", "org-x", "Elsewhere", { share_role: "user" }),
      agents[0]!,
      org("acme-a", "org-a", "Acme"),
      org("zeta-two", "org-z", "Zeta"),
      org("zeta-old", "org-z", "Zeta", { status: "destroyed", destroyed_at: at }),
    ];
    const groups: SidebarGroups = {
      groups: [
        crew("Zeta crew", { type: "org", id: "org-z", name: "Zeta" }),
        crew("My crew", { type: "personal", id: "me", name: "Me" }),
        crew("Acme B crew", { type: "org", id: "org-b", name: "Acme" }),
        crew("Acme A crew", { type: "org", id: "org-a", name: "Acme" }),
      ],
      selectedGroupId: "Zeta crew",
      unreadGroupIds: new Set(["Acme A crew"]),
      onSelectGroup: vi.fn(),
      onNewGroup: vi.fn(),
    };
    /** Every owner section in order, with the agents or crews in it. */
    const sections = (role: "region" | "group") => screen.getAllByRole(role)
      .filter((section) => /(agents|crews|Shared with me)$/.test(section.getAttribute("aria-label") ?? ""))
      .map((section) => [
        section.getAttribute("aria-label"),
        within(section).getAllByRole("button")
          .map((button) => /^(.*?)(?: — your personal agent|, specialist|, group)/.exec(button.getAttribute("aria-label") ?? "")?.[1])
          .filter(Boolean),
      ]);
    const expected = [
      ["Personal agents", ["NyxBot", "writer"]],
      ["Acme agents", ["acme-a"]],
      ["Acme agents", ["acme-b"]],
      ["Zeta agents", ["zeta-one", "zeta-two"]],
      ["Shared with me", ["lent"]],
      ["Personal crews", ["My crew"]],
      ["Acme crews", ["Acme A crew"]],
      ["Acme crews", ["Acme B crew"]],
      ["Zeta crews", ["Zeta crew"]],
    ];

    it.each([false, true])("separates personal, organization and shared rows (rail=%s)", (rail) => {
      renderAgents({ agents: mixed, selectedAgentId: "agent-nyxbot" }, { groups, rail });
      expect(sections(rail ? "group" : "region")).toEqual(expected);
      const selected = screen.getByRole("button", { name: /^Zeta crew, group/ });
      expect(selected).toHaveAttribute("aria-current", "page");
      const unread = screen.getByRole("button", { name: /^Acme A crew, group.*unread/ });
      expect(unread.querySelector("[data-unread-marker]")).not.toBeNull();
    });

    it("opens the right agent and shows destroyed agents under their owner", async () => {
      const { onSelectAgent } = renderAgents({ agents: mixed }, { groups });
      const zeta = within(screen.getByRole("region", { name: "Zeta agents" }));
      await userEvent.click(zeta.getByRole("button", { name: /^zeta-two, specialist/ }));
      expect(onSelectAgent).toHaveBeenCalledWith("zeta-two");
      expect(zeta.queryByRole("button", { name: /^zeta-old, specialist/ })).not.toBeInTheDocument();
      await userEvent.click(screen.getByRole("button", { name: /destroyed/i }));
      expect(zeta.getByRole("button", { name: /^zeta-old, specialist/ })).toBeVisible();
    });

    it.each([
      ["loading", { agents: [], loading: true }],
      ["empty", { agents: [] }],
      ["organization agents only", { agents: [org("acme-a", "org-a", "Acme")] }],
    ])("keeps the create menu under Personal agents (%s)", (_state, model) => {
      renderAgents({ ...model, selectedAgentId: undefined, threads: [] } as Partial<SidebarAgents>);
      const personal = within(screen.getByRole("region", { name: "Personal agents" }));
      expect(personal.getByRole("button", { name: "Create new agent" })).toBeVisible();
    });
  });

  it("offers no new thread for a destroyed agent", () => {
    renderAgents({ selectedAgentId: "agent-mailer", threads: [] });
    // Destroyed agents are hidden until shown, so nothing is expanded.
    expect(screen.queryByRole("button", { name: /New chat with/ })).not.toBeInTheDocument();
  });
});


describe("AssistantSidebar account menu", () => {
  it("opens from the user row and exposes the shared account destinations", async () => {
    renderSidebar();
    const trigger = screen.getByRole("button", { name: "Account menu" });
    expect(trigger).toHaveAttribute("data-keep-drawer-open", "");
    await userEvent.click(trigger);
    const menu = screen.getByRole("menu");
    expect(within(menu).queryByText("Reader")).not.toBeInTheDocument();
    expect(within(menu).getByText("reader@example.com")).toBeVisible();
    expect(
      within(menu).getByRole("menuitem", { name: "Settings" }),
    ).not.toHaveAttribute("href");
    for (const tab of ["billing", "usage"]) {
      const item = within(menu).getByRole("menuitem", {
        name: tab === "billing" ? "Billing" : "Usage",
      });
      expect(item).not.toHaveAttribute("href");
      expect(item).not.toHaveAttribute("search");
    }
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual([
      "Settings", "Billing", "Usage", "Open Studio", "Log out",
    ]);
    expect(
      within(menu).getByRole("menuitem", { name: "Open Studio" }),
    ).toHaveAttribute("data-to", "/dashboard");
    expect(
      within(menu).queryByRole("menuitem", { name: "NyxBot settings" }),
    ).not.toBeInTheDocument();
    await userEvent.click(within(menu).getByRole("menuitem", { name: "Log out" }));
    expect(accountMocks.logout).toHaveBeenCalledOnce();
    expect(accountMocks.navigate).toHaveBeenCalledWith({ to: "/login" });
  });

  it.each([false, undefined])(
    "hides billing and usage when capability is %s",
    async (billing_available) => {
      useAuthStore.setState({
        user: { ...USER, capabilities: { billing_available } },
      });
      renderSidebar();
      await userEvent.click(
        screen.getByRole("button", { name: "Account menu" }),
      );
      expect(
        screen.queryByRole("menuitem", { name: "Billing" }),
      ).not.toBeInTheDocument();
      expect(
        screen.queryByRole("menuitem", { name: "Usage" }),
      ).not.toBeInTheDocument();
    },
  );

  it.each(["settings", "billing", "nyxbot"] as const)(
    "marks the user row active in %s",
    (activeView) => {
      accountMocks.panel = activeView;
      render(
        <TooltipProvider>
          <AssistantSidebar
            conversations={[]}
            activeConversationId={undefined}
            activeView="chat"
            onNewChat={vi.fn()}
            onSelect={vi.fn()}
            onDelete={vi.fn()}
          />
        </TooltipProvider>,
      );
      expect(screen.getByRole("button", { name: "Account menu" })).toHaveClass(
        "bg-overlay-strong",
      );
    },
  );
});


it.each([['discord', 'Discord'], ['slack', 'Slack'], ['whatsapp', 'WhatsApp'], ['lark', 'Lark'], ['feishu', 'Feishu'], ['x', 'X']] as const)(
  'opens the saved %s personal conversation using its actual platform label', async (platform, name) => {
    const user = userEvent.setup();
    const saved: Conversation = { ...CONVERSATION, title: 'Saved native conversation', platform_thread: {
      platform, manager_id: 'profile-id', binding_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', binding_generation: 1,
    }};
    const { onSelect } = renderSidebar(vi.fn(), [saved], saved.id);
    const row = screen.getByRole('button', { name: 'Saved native conversation' });
    expect(row).toHaveTextContent(name);
    expect(row).not.toHaveTextContent('Telegram');
    await user.click(row);
    expect(onSelect).toHaveBeenCalledWith(saved.id);
  },
);


describe("restricted workspace previews", () => {
  it("hides both previews without a server capability, even with Calvin email and local hints", () => {
    useAuthStore.setState({ user: { ...USER, email: "calvin.tan@aelf.io" } });
    localStorage.setItem("assistant:workspace-preview", "true");
    renderSidebar();
    expect(screen.queryByText("Artifacts")).not.toBeInTheDocument();
    expect(screen.queryByText("Activity")).not.toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Approvals" })).toBeInTheDocument();
  });

  it("shows existing disabled previews only when the server resolves the flag", () => {
    useAuthStore.setState({ user: { ...USER, capabilities: {
      enabled_features: [FEATURE_FLAG.ASSISTANT_WORKSPACE_PREVIEW],
    } } });
    renderSidebar();
    expect(screen.getByText("Artifacts").closest('[aria-disabled="true"]')).toBeInTheDocument();
    expect(screen.getByText("Activity").closest('[aria-disabled="true"]')).toBeInTheDocument();
  });
});
