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
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useState, type AnchorHTMLAttributes, type ReactNode } from "react";
import { TooltipProvider } from "@/components/ui/tooltip";
import { SidebarRailContext } from "./sidebar-rail-context";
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
    options: { conversations?: readonly Conversation[]; groups?: SidebarGroups; rail?: boolean; activeConversationId?: string; onRename?: (id: string, title: string) => Promise<void> } = {},
  ) {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
    const handlers = {
      onHome: vi.fn(),
      onSelectAgent: vi.fn(),
      onNewThread: vi.fn(),
      onNewAgent: vi.fn(),
    };
    const onSelect = vi.fn();
    render(
      <QueryClientProvider client={queryClient}>
      <TooltipProvider>
        <SidebarRailContext value={options.rail ?? false}>
        <AssistantSidebar
          conversations={options.conversations ?? []}
          groups={options.groups}
          activeConversationId={options.activeConversationId ?? thread.id}
          onNewChat={vi.fn()}
          onSelect={onSelect}
          onDelete={vi.fn()}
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
      </TooltipProvider>
      </QueryClientProvider>,
    );
    return { ...handlers, onSelect, queryClient };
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
    const header = screen.getByRole("button", { name: "Topics bot on Telegram, 1 chat" });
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

  it("keeps multiple pinned topics across two parent chats ahead of ordinary siblings", async () => {
    const user = userEvent.setup();
    const rows = ["Engineering", "Support"].flatMap((parent) => Array.from({ length: 4 }, (_, index) => ({
      ...thread, id: `nyxa-${parent}-${index}`, title: `${parent} topic ${index}`,
      channel: { platform: "telegram", channel_agent_id: "topics", bot_label: "Topics bot", parent_chat_id: parent, parent_title: `${parent} group`, thread_id: String(index) },
    })));
    for (const row of rows.filter((_, index) => index % 4 >= 2)) {
      useAssistantPinsStore.getState().toggle(USER.id, row.id);
    }
    renderAgents({ threads: rows });
    const header = screen.getByRole("button", { name: "Topics bot on Telegram, 8 chats" });
    await user.click(header);
    const group = within(header.parentElement!);
    const orderedTitles = () => group.getAllByRole("button")
      .map((button) => button.getAttribute("aria-label"))
      .filter((label) => label?.startsWith("Options for "));
    const pins = ["Engineering topic 2", "Engineering topic 3", "Support topic 2", "Support topic 3"];
    expect(orderedTitles()).toEqual([...pins, "Engineering topic 0"].map((title) => `Options for ${title}`));
    expect(group.getAllByLabelText("Pinned chat")).toHaveLength(4);
    for (const title of pins) {
      const parentGroup = group.getByRole("button", { name: title }).closest(".border-l")!.parentElement!;
      expect(within(parentGroup).getByText(`${title.split(" ")[0]} group`)).toBeVisible();
    }
    await user.click(group.getByRole("button", { name: "Show 3 more" }));
    expect(orderedTitles()).toEqual([...pins, "Engineering topic 0", "Engineering topic 1", "Support topic 0", "Support topic 1"]
      .map((title) => `Options for ${title}`));
  });

  it("keeps channel pins inside their bot without changing bot order, counts or expansion", async () => {
    const user = userEvent.setup();
    const own = { ...thread, id: "nyxa-own", title: "Ordinary chat", channel: null };
    const botChats = (bot: string) => Array.from({ length: 7 }, (_, index) => ({
      ...thread, id: `nyxa-${bot}-${index}`, title: `${bot} chat ${index}`,
      channel: { platform: "telegram", channel_agent_id: bot, bot_label: bot },
    }));
    const first = botChats("First bot");
    const second = botChats("Second bot");
    useAssistantPinsStore.getState().toggle(USER.id, "nyxa-other-agent");
    const { onSelect } = renderAgents({ threads: [own, ...first, ...second] });
    const firstHeader = screen.getByRole("button", { name: "First bot on Telegram, 7 chats" });
    const secondHeader = screen.getByRole("button", { name: "Second bot on Telegram, 7 chats" });
    await user.click(secondHeader);
    await user.click(screen.getByRole("button", { name: "Show 2 more" }));
    for (const index of [6, 5]) {
      await user.click(screen.getByRole("button", { name: `Options for Second bot chat ${index}` }));
      await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
      await waitFor(() => expect(screen.getByRole("button", { name: `Options for Second bot chat ${index}` })).toHaveFocus());
    }
    expect(firstHeader).toHaveAttribute("aria-expanded", "false");
    expect(secondHeader).toHaveAttribute("aria-expanded", "true");
    const list = screen.getByRole("group", { name: "Threads with NyxBot" });
    const buttons = within(list).getAllByRole("button").filter((button) => !button.getAttribute("aria-label")?.startsWith("Options for"));
    expect(buttons.slice(0, 5).map((button) => button.getAttribute("aria-label"))).toEqual([
      "Ordinary chat", "First bot on Telegram, 7 chats", "Second bot on Telegram, 7 chats", "Second bot chat 5", "Second bot chat 6",
    ]);
    expect(within(secondHeader.parentElement!).getAllByLabelText("Pinned chat")).toHaveLength(2);
    expect(onSelect).not.toHaveBeenCalled();
    expect(useAssistantPinsStore.getState().ids).toContain("nyxa-other-agent");
    await user.click(screen.getByRole("button", { name: "Options for Second bot chat 5" }));
    await user.click(screen.getByRole("menuitem", { name: "Unpin chat" }));
    expect(within(secondHeader.parentElement!).getAllByRole("button")[1]).toHaveAccessibleName("Second bot chat 6");
    await user.click(secondHeader);
    await user.click(secondHeader);
    expect(screen.getByRole("button", { name: "Second bot chat 6" })).toBeVisible();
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

  it("applies saved pins before Show more while keeping parent chat context", async () => {
    const user = userEvent.setup();
    const rows = Array.from({ length: 7 }, (_, index) => ({
      ...thread, id: `nyxa-topic-${index}`, title: `Topic ${index}`,
      channel: { platform: "telegram", channel_agent_id: "topics", bot_label: "Topics bot", parent_chat_id: "parent", parent_title: "Engineering group", thread_id: String(index) },
    }));
    useAssistantPinsStore.getState().toggle(USER.id, rows[6]!.id);
    renderAgents({ threads: rows });
    const header = screen.getByRole("button", { name: "Topics bot on Telegram, 7 chats" });
    await user.click(header);
    expect(screen.getAllByText("Engineering group")).toHaveLength(2);
    for (const label of screen.getAllByText("Engineering group")) expect(label).toBeVisible();
    const group = within(header.parentElement!);
    expect(group.getAllByRole("button")[1]).toHaveAccessibleName("Topic 6");
    expect(group.queryByRole("button", { name: "Topic 4" })).not.toBeInTheDocument();
    expect(group.getByRole("button", { name: "Show 2 more" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Options for Topic 6" }));
    await user.click(screen.getByRole("menuitem", { name: "Unpin chat" }));
    expect(group.queryByRole("button", { name: "Topic 6" })).not.toBeInTheDocument();
    expect(group.getAllByRole("button")[1]).toHaveAccessibleName("Topic 0");
    await waitFor(() => expect(header).toHaveFocus());
    expect(screen.getByText("Engineering group")).toBeVisible();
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

  it("pins NyxBot first and nests the selected agent's threads under it", async () => {
    const user = userEvent.setup();
    const { onSelect, onNewThread } = renderAgents();
    const nav = screen.getByRole("navigation");
    // Agent rows are the expandable buttons without a menu (channel bots'
    // chat sections excepted); NyxBot is pinned first.
    const agentRows = within(nav)
      .getAllByRole("button")
      .filter(
        (button) =>
          button.hasAttribute("aria-expanded") &&
          !button.hasAttribute("aria-haspopup") &&
          !/ on Telegram, /.test(button.getAttribute("aria-label") ?? ""),
      );
    expect(agentRows.map((button) => button.getAttribute("aria-label"))).toEqual([
      "NyxBot — your personal agent",
      "researcher, specialist, Working, 2 pending requests",
    ]);
    const nyxbot = within(nav).getByRole("button", { name: "NyxBot — your personal agent" });
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
    expect(nyxbot).toHaveTextContent("Telegram");
    const threads = within(nav).getByRole("group", { name: "Threads with NyxBot" });
    // The channel thread sits in its bot's section, open since it is the
    // open thread.
    expect(
      within(threads).getByRole("button", { name: "Telegram bot on Telegram, 1 chat" }),
    ).toHaveAttribute("aria-expanded", "true");
    const row = within(threads).getByRole("button", { name: "Morning briefing" });
    await user.click(row);
    expect(onSelect).toHaveBeenCalledWith(thread.id);
    await user.click(within(threads).getByRole("button", { name: "New chat with NyxBot" }));
    expect(onNewThread).toHaveBeenCalledWith("agent-nyxbot");
    // Only the chats of earlier engines are listed under "Chats"; none here.
    expect(screen.queryByText("Chats")).not.toBeInTheDocument();
  });

  function regularThreads(count = 8): Conversation[] {
    return Array.from({ length: count }, (_, index) => ({
      ...thread,
      id: `regular-${index}`,
      title: `Regular chat ${index + 1}`,
      last_message_at: new Date(Date.parse(at) - index * 1000).toISOString(),
      channel: null,
    }));
  }

  it("shows the five newest regular chats and keeps New chat available", async () => {
    const chats = regularThreads();
    const { onNewThread } = renderAgents({ threads: chats });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(group).getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.textContent))
      .toEqual(chats.slice(0, 5).map((chat) => chat.title));
    expect(within(group).getByRole("button", { name: "Show 3 more" })).toHaveAttribute("aria-expanded", "false");
    await userEvent.setup().click(within(group).getByRole("button", { name: "New chat with NyxBot" }));
    expect(onNewThread).toHaveBeenCalledWith("agent-nyxbot");
  });

  it("keeps every pinned regular chat visible while collapsed, including beyond the first five", () => {
    const chats = regularThreads(10);
    for (const chat of chats.slice(4)) {
      useAssistantPinsStore.getState().toggle(USER.id, chat.id);
    }
    renderAgents({ threads: chats });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(group).getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.getAttribute("aria-label")))
      .toEqual(chats.slice(4).map((chat) => chat.title));
    expect(within(group).getAllByLabelText("Pinned chat")).toHaveLength(6);
    expect(within(group).getByRole("button", { name: "Show 4 more" })).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps an unread regular chat beyond the first five visible while collapsed", () => {
    const chats = regularThreads();
    renderAgents({ threads: chats, unreadThreadIds: new Set([chats[7]!.id]) });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(group).getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.getAttribute("aria-label")))
      .toEqual([...chats.slice(0, 5).map((chat) => chat.title), "Regular chat 8, unread"]);
    expect(within(group).getByRole("button", { name: "Regular chat 8, unread" }).querySelector("[data-unread-marker]"))
      .toBeInTheDocument();
    expect(within(group).getByRole("button", { name: "Show 2 more" })).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps pinned regular chats first in their original order when expanded", async () => {
    const chats = regularThreads();
    useAssistantPinsStore.getState().toggle(USER.id, chats[7]!.id);
    useAssistantPinsStore.getState().toggle(USER.id, chats[5]!.id);
    renderAgents({ threads: chats });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    const visibleTitles = () => within(group).getAllByRole("button", { name: /^Regular chat/ })
      .map((row) => row.getAttribute("aria-label"));
    expect(visibleTitles()).toEqual([chats[5]!, chats[7]!, ...chats.slice(0, 3)].map((chat) => chat.title));
    await userEvent.setup().click(within(group).getByRole("button", { name: "Show 3 more" }));
    expect(visibleTitles()).toEqual([chats[5]!, chats[7]!, ...chats.filter((_, index) => index !== 5 && index !== 7)]
      .map((chat) => chat.title));
    expect(within(group).getByRole("button", { name: "Show fewer" })).toHaveAttribute("aria-expanded", "true");
  });

  it("keeps the open chat beyond the first five in its original position", () => {
    const chats = regularThreads();
    renderAgents({ threads: chats }, { activeConversationId: chats[7]!.id });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(group).getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.textContent))
      .toEqual([...chats.slice(0, 5), chats[7]!].map((chat) => chat.title));
    expect(within(group).getByRole("button", { name: "Regular chat 8" })).toBeVisible();
    expect(within(group).getByRole("button", { name: "Show 2 more" })).toBeVisible();
  });

  it("keeps running and owner-drafted chats visible without changing their order", () => {
    const chats = regularThreads(10);
    chats[6] = { ...chats[6]!, active_turn: { turn_id: "running", started_at: at } };
    useAssistantDraftStore.setState({ ownerUserId: USER.id, drafts: {
      [`conv:${chats[8]!.id}`]: { text: "Unsent owner draft", updatedAt: 1 },
      [`conv:${chats[9]!.id}`]: { text: " \n ", updatedAt: 1 },
    } });
    renderAgents({ threads: chats });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(group).getAllByRole("button", { name: /^Regular chat/ }).map((row) => row.getAttribute("aria-label")))
      .toEqual([...chats.slice(0, 5), chats[6]!, chats[8]!].map((chat) => chat.title));
    expect(within(group).getByText("Unsent owner draft")).toBeVisible();
    expect(within(group).getByRole("button", { name: "Show 3 more" })).toBeVisible();
  });

  it("does not retain chats for a previous owner's drafts", () => {
    const chats = regularThreads(6);
    useAssistantDraftStore.setState({ ownerUserId: "previous-user", drafts: {
      [`conv:${chats[5]!.id}`]: { text: "Private old draft", updatedAt: 1 },
    } });
    renderAgents({ threads: chats });
    expect(screen.queryByRole("button", { name: "Regular chat 6" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show 1 more" })).toBeVisible();
  });

  it("updates retained chats when an owner draft is saved or cleared", () => {
    const chats = regularThreads(6);
    renderAgents({ threads: chats });
    expect(screen.queryByRole("button", { name: "Regular chat 6" })).not.toBeInTheDocument();
    act(() => useAssistantDraftStore.getState().saveDraft(USER.id, `conv:${chats[5]!.id}`, "New draft"));
    expect(screen.getByRole("button", { name: "Regular chat 6" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Show 1 more" })).not.toBeInTheDocument();
    act(() => useAssistantDraftStore.getState().clearDraft(USER.id, `conv:${chats[5]!.id}`));
    expect(screen.queryByRole("button", { name: "Regular chat 6" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show 1 more" })).toBeVisible();
  });

  it("keeps the same visible rows when an existing draft gains more text", () => {
    const chats = regularThreads();
    useAssistantDraftStore.getState().saveDraft(USER.id, `conv:${chats[6]!.id}`, "Draft");
    renderAgents({ threads: chats });
    const group = screen.getByRole("group", { name: "Threads with NyxBot" });
    const visibleTitles = [...chats.slice(0, 5), chats[6]!].map((chat) => chat.title);
    const visibleRows = () => within(group).getAllByRole("button", { name: /^Regular chat/ })
      .map((row) => row.getAttribute("aria-label"));
    expect(visibleRows()).toEqual(visibleTitles);
    expect(within(group).getByRole("button", { name: "Show 2 more" })).toHaveAttribute("aria-expanded", "false");

    act(() => useAssistantDraftStore.getState().saveDraft(USER.id, `conv:${chats[6]!.id}`, "Draft with more text"));

    expect(visibleRows()).toEqual(visibleTitles);
    expect(within(group).getByText("Draft with more text")).toBeVisible();
    expect(within(group).getByRole("button", { name: "Show 2 more" })).toHaveAttribute("aria-expanded", "false");
  });

  it.each([
    ["en", "Show 1 more", "Show fewer"],
    ["zh-CN", "再显示 1 个", "收起"],
    ["zh-TW", "再顯示 1 個", "收合"],
  ])("translates the whole regular-chat toggle phrase in %s", async (language, more, fewer) => {
    await appI18n.changeLanguage(language);
    renderAgents({ threads: regularThreads(6) });
    const toggle = await screen.findByRole("button", { name: more });
    await userEvent.setup().click(toggle);
    expect(toggle).toHaveAccessibleName(fewer);
  });

  it("keeps channel chats at their own limit when regular chats expand", async () => {
    const user = userEvent.setup();
    const channels = Array.from({ length: 7 }, (_, index) => ({
      ...thread, id: `channel-${index}`, title: `Channel chat ${index + 1}`,
      channel: { platform: "telegram" as const, channel_agent_id: "c1", bot_label: "Support bot" },
    }));
    renderAgents({ threads: [...regularThreads(6), ...channels] });
    await user.click(screen.getByRole("button", { name: "Support bot on Telegram, 7 chats" }));
    expect(screen.getAllByRole("button", { name: /^Channel chat/ })).toHaveLength(5);
    await user.click(screen.getByRole("button", { name: "Show 1 more" }));
    expect(screen.getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(6);
    expect(screen.getAllByRole("button", { name: /^Channel chat/ })).toHaveLength(5);
    await user.click(screen.getByRole("button", { name: "Show 2 more" }));
    await user.click(screen.getByRole("button", { name: "Show fewer" }));
    expect(screen.getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(5);
    expect(screen.getAllByRole("button", { name: /^Channel chat/ })).toHaveLength(7);
  });

  it("expands and collapses regular chats on the same focused toggle", async () => {
    const user = userEvent.setup();
    const chats = regularThreads();
    renderAgents({ threads: chats });
    const toggle = screen.getByRole("button", { name: "Show 3 more" });
    expect(toggle).toHaveAttribute("data-keep-drawer-open", "");
    const list = document.getElementById(toggle.getAttribute("aria-controls")!);
    expect(list).toBeInTheDocument();
    expect(within(list!).getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(5);
    toggle.focus();
    await user.keyboard("{Enter}");
    expect(toggle).toHaveAccessibleName("Show fewer");
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveFocus();
    expect(within(list!).getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(8);
    await user.keyboard(" ");
    expect(toggle).toHaveAccessibleName("Show 3 more");
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle).toHaveFocus();
    expect(within(list!).getAllByRole("button", { name: /^Regular chat/ })).toHaveLength(5);
  });

  it.each([0, 5])("has no regular-chat toggle when all %i chats fit", (count) => {
    renderAgents({ threads: regularThreads(count) });
    expect(screen.queryByRole("button", { name: /^Show \d+ more$|^Show fewer$/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "New chat with NyxBot" })).toBeVisible();
  });

  it("groups a bot's chats in a collapsed section with more on request", async () => {
    const user = userEvent.setup();
    const own: Conversation = { ...thread, id: `nyxa-${"a".repeat(32)}`, title: "Plans", channel: null };
    const chats: Conversation[] = Array.from({ length: 7 }, (_, index) => ({
      ...thread,
      id: `nyxa-${String(index).repeat(32)}`,
      title: `Chat ${String(index)}`,
      channel: {
        platform: "telegram",
        channel_agent_id: "c1",
        bot_label: "Support bot",
        chat_kind: index === 0 ? "group" : "private",
      },
    }));
    const renderWith = (active: string) =>
      render(
        <TooltipProvider>
          <AssistantSidebar
            conversations={[]}
            activeConversationId={active}
            onNewChat={vi.fn()}
            onSelect={vi.fn()}
            onDelete={vi.fn()}
            agents={{
              agents,
              selectedAgentId: "agent-nyxbot",
              threads: [own, ...chats],
              onHome: vi.fn(),
              onSelectAgent: vi.fn(),
              onNewThread: vi.fn(),
              onNewAgent: vi.fn(),
            }}
          />
        </TooltipProvider>,
      );
    const { unmount } = renderWith(own.id);
    const threads = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(within(threads).getByRole("button", { name: "Plans" })).toBeInTheDocument();
    const section = within(threads).getByRole("button", {
      name: "Support bot on Telegram, 7 chats",
    });
    expect(section).toHaveAttribute("aria-expanded", "false");
    expect(within(threads).queryByRole("button", { name: "Chat 0" })).not.toBeInTheDocument();
    await user.click(section);
    expect(section).toHaveAttribute("aria-expanded", "true");
    expect(within(threads).getByRole("button", { name: "Chat 4" })).toBeInTheDocument();
    expect(within(threads).queryByRole("button", { name: "Chat 5" })).not.toBeInTheDocument();
    await user.click(within(threads).getByRole("button", { name: "Show 2 more" }));
    expect(within(threads).getByRole("button", { name: "Chat 6" })).toBeInTheDocument();
    unmount();
    // The open chat's section starts open and shows it even past the first
    // page; closed, it opens again for another of its chats.
    const view = renderWith(chats[6]!.id);
    const reopened = screen.getByRole("group", { name: "Threads with NyxBot" });
    expect(
      within(reopened).getByRole("button", { name: "Support bot on Telegram, 7 chats" }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(within(reopened).getByRole("button", { name: "Chat 6" })).toBeInTheDocument();
    expect(within(reopened).queryByRole("button", { name: "Chat 5" })).not.toBeInTheDocument();
    const header = within(reopened).getByRole("button", {
      name: "Support bot on Telegram, 7 chats",
    });
    await user.click(header);
    expect(header).toHaveAttribute("aria-expanded", "false");
    view.rerender(
      <TooltipProvider>
        <AssistantSidebar
          conversations={[]}
          activeConversationId={chats[1]!.id}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={vi.fn()}
          agents={{
            agents,
            selectedAgentId: "agent-nyxbot",
            threads: [own, ...chats],
            onHome: vi.fn(),
            onSelectAgent: vi.fn(),
            onNewThread: vi.fn(),
            onNewAgent: vi.fn(),
          }}
        />
      </TooltipProvider>,
    );
    expect(header).toHaveAttribute("aria-expanded", "true");
  });

  it("shows specialist status and pending requests, and selects an agent", async () => {
    const user = userEvent.setup();
    const { onSelectAgent, onNewAgent } = renderAgents();
    const researcher = screen.getByRole("button", {
      name: "researcher, specialist, Working, 2 pending requests",
    });
    expect(researcher).toHaveAttribute("aria-expanded", "false");
    expect(researcher).toHaveTextContent("2");
    await user.click(researcher);
    expect(onSelectAgent).toHaveBeenCalledWith("agent-researcher");
    await user.click(screen.getByRole("button", { name: "Create new agent" }));
    await user.click(screen.getByRole("menuitem", { name: "Personal agent" }));
    expect(onNewAgent).toHaveBeenCalledWith("personal", screen.getByRole("button", { name: "Create new agent" }));
  });

  it("folds the open agent in place and pins it while unfolded", async () => {
    const user = userEvent.setup();
    const { onSelectAgent } = renderAgents();
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
    expect(nyxbot).toHaveAttribute("data-keep-drawer-open", "");
    expect(nyxbot.parentElement).toHaveAttribute("data-sticky-agent", "");
    await user.click(nyxbot);
    expect(onSelectAgent).not.toHaveBeenCalled();
    expect(nyxbot).toHaveAttribute("aria-expanded", "false");
    expect(nyxbot.parentElement).not.toHaveAttribute("data-sticky-agent");
    expect(screen.queryByRole("group", { name: "Threads with NyxBot" })).not.toBeInTheDocument();
    await user.click(nyxbot);
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("group", { name: "Threads with NyxBot" })).toBeInTheDocument();
  });

  it("keeps agent buttons and keyboard focus when selection changes, reopening folded threads on return", async () => {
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
    await user.click(nyxbot);
    expect(nyxbot).toHaveAttribute("aria-expanded", "false");
    researcher.focus();
    await user.keyboard("{Enter}");
    expect(researcher).toHaveFocus();
    expect(researcher).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    nyxbot.focus();
    await user.keyboard("{Enter}");
    expect(nyxbot).toHaveFocus();
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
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

  it("unfolds the selected agent on the home, where no thread is open", async () => {
    const user = userEvent.setup();
    render(
      <TooltipProvider>
        <AssistantSidebar
          conversations={[]}
          activeConversationId={undefined}
          onNewChat={vi.fn()}
          onSelect={vi.fn()}
          onDelete={vi.fn()}
          agents={{
            agents,
            selectedAgentId: "agent-nyxbot",
            threads: [thread],
            onHome: vi.fn(),
            onSelectAgent: vi.fn(),
            onNewThread: vi.fn(),
            onNewAgent: vi.fn(),
          }}
        />
      </TooltipProvider>,
    );
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
    await user.click(nyxbot);
    expect(nyxbot).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps NyxBot and its avatar mounted when Home resets thread disclosure", async () => {
    const user = userEvent.setup();
    const onHome = vi.fn();
    const rows = Array.from({ length: 7 }, (_, index) => ({
      ...thread, id: `nyxa-home-${index}`, title: `Home thread ${index}`, channel: null,
    }));
    renderAgents({ threads: rows, onHome });
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    const avatar = nyxbot.querySelector("img");
    expect(avatar).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Show destroyed (1)" }));
    expect(screen.getByRole("button", { name: "mailer, specialist, Destroyed" })).toBeVisible();
    await user.click(nyxbot);
    expect(nyxbot).toHaveAttribute("aria-expanded", "false");
    await user.click(screen.getByRole("button", { name: "Home" }));
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    expect(nyxbot).toHaveAttribute("aria-expanded", "true");
    expect(avatar).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "mailer, specialist, Destroyed" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Show 2 more" }));
    expect(screen.getByRole("button", { name: "Home thread 6" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Home" }));
    expect(screen.queryByRole("button", { name: "Home thread 6" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show 2 more" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Home" }));
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    expect(avatar).toBeInTheDocument();
    expect(onHome).toHaveBeenCalledTimes(3);
  });

  it("resets channel thread disclosure on Home without replacing the agent", async () => {
    const user = userEvent.setup();
    const chats = Array.from({ length: 6 }, (_, index) => ({
      ...thread, id: `nyxa-home-channel-${index}`, title: `Channel thread ${index}`,
      channel: { platform: "telegram", channel_agent_id: "home-channel", bot_label: "Home bot" },
    }));
    renderAgents({ threads: chats, onHome: vi.fn() });
    const nyxbot = screen.getByRole("button", { name: "NyxBot — your personal agent" });
    await user.click(screen.getByRole("button", { name: "Home bot on Telegram, 6 chats" }));
    await user.click(screen.getByRole("button", { name: "Show 1 more" }));
    expect(screen.getByRole("button", { name: "Channel thread 5" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Home" }));
    expect(screen.getByRole("button", { name: "NyxBot — your personal agent" })).toBe(nyxbot);
    expect(screen.getByRole("button", { name: "Home bot on Telegram, 6 chats" })).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: "Channel thread 5" })).not.toBeInTheDocument();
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

  it("offers organization agents in the create menu when allowed", async () => {
    const user = userEvent.setup();
    const { onNewAgent } = renderAgents({ canCreateOrgAgent: true });
    await user.click(screen.getByRole("button", { name: "Create new agent" }));
    await user.click(screen.getByRole("menuitem", { name: "Organization agent" }));
    expect(onNewAgent).toHaveBeenCalledWith("org", screen.getByRole("button", { name: "Create new agent" }));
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

  it("offers Home, marked current on the NyxBot home", async () => {
    const user = userEvent.setup();
    const onHome = vi.fn();
    renderAgents({ homeActive: true, onHome });
    const home = screen.getByRole("button", { name: "Home" });
    expect(home).toHaveAttribute("aria-current", "page");
    await user.click(home);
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
    await user.click(screen.getByRole("button", { name: "Options for Morning briefing" }));
    await user.click(screen.getByRole("menuitem", { name: "Pin chat" }));
    expect(screen.getByLabelText("Pinned chat")).toBeVisible();
    expect(groups.onSelectGroup).not.toHaveBeenCalled();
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
    await user.click(screen.getByRole("menuitem", { name: "Crew" }));
    expect(groups.onNewGroup).toHaveBeenCalledOnce();
  });

  it("marks threads, channel chats and crews with unread notifications, leaving collaboration badges alone", () => {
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
    // The open thread keeps its name but says it is unread; its channel chat section does too.
    expect(screen.getByRole("button", { name: "Morning briefing, unread" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Home on Telegram, 1 chat, unread$/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Launch crew, group with NyxBot, unread" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Quiet, group with NyxBot" })).toBeInTheDocument();
    // A collaboration group keeps its own unread badge and gets no second marker.
    const shared = screen.getByRole("button", { name: "Shared, group with NyxBot" });
    expect(within(shared).getByLabelText("Unread messages")).toBeVisible();
    expect(shared.querySelector("[data-unread-marker]")).toBeNull();
    expect(document.querySelectorAll("[data-unread-marker]")).toHaveLength(3);
  });

  it("shows no unread markers without the notification summary", () => {
    renderAgents({ threads: [thread] });
    expect(screen.getByRole("button", { name: "Morning briefing" })).toBeInTheDocument();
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
