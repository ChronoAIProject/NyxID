import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { toast } from "sonner";
import type { ReactNode } from "react";
import type { ApprovalRequestItem } from "@/types/approvals";
import { ApprovalsView } from "./approvals-view";
import { useAuthStore } from "@/stores/auth-store";
import { FEATURE_FLAG } from "@/lib/feature-flags";

const { mockGet, mockPost } = vi.hoisted(() => ({
  mockGet: vi.fn(),
  mockPost: vi.fn(),
}));

vi.mock("@/lib/api-client", () => ({
  ApiError: class MockApiError extends Error {},
  api: { get: mockGet, post: mockPost },
}));

vi.mock("@/hooks/use-nyxagent-live-status", () => ({
  useNyxAgentLiveConnected: () => true,
}));

// The Rules tab links to notification settings; the page is rendered without a router here.
vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children: ReactNode; to: string }) => <a href={to}>{children}</a>,
}));

function request(
  overrides: Partial<ApprovalRequestItem> = {},
): ApprovalRequestItem {
  return {
    id: "req-pending",
    service_name: "Lark Bot",
    service_slug: "lark-bot",
    requester_type: "api_key",
    requester_label: "coding-agent",
    operation_summary: "POST /messages",
    action_description: "Post the drafted summary to #payments-oncall",
    approval_mode: "per_request",
    status: "pending",
    created_at: new Date(Date.now() - 60_000).toISOString(),
    expires_at: new Date(Date.now() + 14 * 60_000).toISOString(),
    decided_at: null,
    decision_channel: null,
    ...overrides,
  };
}

const PENDING = request();
const DECIDED: ApprovalRequestItem[] = [
  request({
    id: "req-approved",
    status: "approved",
    service_name: "GitHub",
    service_slug: "github",
    action_description: "Rotate the deploy key",
    decided_at: new Date(Date.now() - 30 * 60_000).toISOString(),
    decision_channel: "web",
  }),
  request({
    id: "req-denied",
    status: "rejected",
    action_description: "Share the weekly report by email",
    decided_at: new Date(Date.now() - 60 * 60_000).toISOString(),
    decision_channel: "push",
  }),
  request({
    id: "req-expired",
    status: "expired",
    action_description: "Share the weekly report to Lark",
    expires_at: new Date(Date.now() - 90 * 60_000).toISOString(),
  }),
];

function listResponse(requests: readonly ApprovalRequestItem[]) {
  return { requests, total: requests.length, page: 1, per_page: 50 };
}

function mockApi({ pending }: { readonly pending: ApprovalRequestItem[] }) {
  mockGet.mockImplementation((url: string) => {
    if (url.startsWith("/notifications/settings")) {
      return Promise.resolve({ grant_expiry_days: 7 });
    }
    if (url.includes("status=pending")) {
      return Promise.resolve(listResponse(pending));
    }
    return Promise.resolve(listResponse([...pending, ...DECIDED]));
  });
}

function createWrapper() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };
}

describe("ApprovalsView", () => {
  afterEach(() => useAuthStore.setState({ user: null }));
  beforeEach(() => {
    vi.clearAllMocks();
    mockPost.mockResolvedValue({
      id: "req-pending",
      status: "approved",
      decided_at: new Date().toISOString(),
    });
  });

  function enableChat() {
    useAuthStore.getState().setUser({
      id: "owner", email: "owner@example.com", display_name: "Owner", avatar_url: null,
      email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
      created_at: "2026-11-06T00:00:00Z",
      capabilities: { enabled_features: [FEATURE_FLAG.NYXAGENT_ENGINE] },
    });
    const id = "bbf73412-4dc0-4d18-b0b2-92719f3428a2";
    return {
      id, title: "Create a scheduled automation", agent: "NyxBot", status: "pending",
      created_at: PENDING.created_at, expires_at: PENDING.expires_at, decided_at: null,
      review_path: `/assistant?c=nyxa-${"a".repeat(32)}&card=${id}`,
    };
  }

  it("uses the stored readable action on Approvals and retains the exact review link", async () => {
    const card = { ...enableChat(), lines: [
      { template: "Give {{name}} more access", name: "haiku-critic", detail: "" },
      { template: "Service · {{name}}", name: "GitHub", detail: "" },
    ] };
    mockGet.mockImplementation(async (url: string) => {
      if (url.startsWith("/assistant/nyxagent/action-cards?")) {
        return { cards: url.endsWith("=pending") ? [card] : [], next_cursor: null };
      }
      if (url.startsWith("/approvals/service-configs")) return { configs: [] };
      if (url.startsWith("/notifications/settings")) return { grant_expiry_days: 7 };
      return listResponse([]);
    });
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(await screen.findByRole("heading", { name: /Give haiku-critic more access/ })).toHaveTextContent("Service · GitHub");
    expect(screen.getByRole("link", { name: "Open in chat" })).toHaveAttribute("href", card.review_path);
  });

  it("refreshes live lists on expiry without polling them while idle", async () => {
    vi.useFakeTimers();
    try {
      const deadline = Date.now() + 60_000;
      const card = { ...enableChat(), expires_at: new Date(deadline).toISOString() };
      const loads: string[] = [];
      mockGet.mockImplementation(async (url: string) => {
        if (url.startsWith("/assistant/nyxagent/action-cards?")) {
          const pending = url.endsWith("=pending");
          loads.push(pending ? "pending" : "history");
          const expired = Date.now() >= deadline;
          return {
            cards: pending === expired ? [] : [{ ...card, status: expired ? "expired" : "pending" }],
            next_cursor: null,
          };
        }
        if (url.startsWith("/notifications/settings")) return { grant_expiry_days: 7 };
        return listResponse([]);
      });
      render(<ApprovalsView />, { wrapper: createWrapper() });
      await act(() => vi.advanceTimersByTimeAsync(10));
      expect(screen.getByRole("heading", { name: card.title })).toBeVisible();
      await act(() => vi.advanceTimersByTimeAsync(40_000));
      expect(loads).toEqual(["pending", "history"]);
      await act(() => vi.advanceTimersByTimeAsync(21_000));
      expect(loads).toEqual(["pending", "history", "pending", "history"]);
      expect(screen.getByText("Nothing waiting on you")).toBeVisible();
    } finally {
      vi.useRealTimers();
    }
    await userEvent.setup().click(screen.getByRole("tab", { name: "History" }));
    expect(screen.getByText("Expired")).toBeVisible();
  });

  it("opens pending and denied actions in their source chats without offering a second decision", async () => {
    const card = enableChat();
    const denied = {
      ...card, id: "8b93240a-3cc5-48d9-a3c1-b6cd9883eff7", status: "denied",
      decided_at: new Date().toISOString(), review_path: `/assistant?c=nyxg-${"b".repeat(32)}`,
    };
    mockGet.mockImplementation(async (url: string) => {
      if (url.startsWith("/assistant/nyxagent/action-cards?status=pending")) {
        return { cards: [card], next_cursor: null };
      }
      if (url.startsWith("/assistant/nyxagent/action-cards?status=history")) {
        return url.includes("cursor=page2") ? { cards: [denied], next_cursor: null } : { cards: [], next_cursor: "page2" };
      }
      if (url.startsWith("/approvals/service-configs")) return { configs: [] };
      if (url.startsWith("/notifications/settings")) return { grant_expiry_days: 7 };
      return listResponse([]);
    });
    const user = userEvent.setup();
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(await screen.findByRole("tab", { name: "Waiting (1)" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("heading", { name: card.title })).toBeVisible();
    expect(screen.getByRole("link", { name: "Open in chat" })).toHaveAttribute("href", card.review_path);
    expect(screen.queryByRole("button", { name: /allow|approve|deny/i })).toBeNull();
    await user.click(screen.getByRole("tab", { name: "History" }));
    expect(screen.queryByText("No decisions yet")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Show more chat actions" }));
    const row = await screen.findByRole("listitem");
    expect(row).toHaveTextContent(card.title);
    expect(row).toHaveTextContent("NyxBot");
    expect(row).toHaveTextContent("Denied");
    expect(within(row).getByRole("link", { name: "Open in chat" })).toHaveAttribute("href", denied.review_path);
    expect(mockPost).not.toHaveBeenCalled();
  });

  it("lists pending approvals from the real listing with their service", async () => {
    mockApi({ pending: [PENDING] });
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(await screen.findByRole("tab", { name: /Waiting \(1\)/ })).toBeInTheDocument();
    expect(screen.getByText("Lark Bot")).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Post the drafted summary to #payments-oncall" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /^approve$/i }),
    ).toBeInTheDocument();
    expect(mockGet).toHaveBeenCalledWith(
      "/approvals/requests?page=1&per_page=50&status=pending",
    );
  });

  it("renders decided requests in History and keeps pending ones out", async () => {
    mockApi({ pending: [PENDING] });
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(await screen.findByText("History")).toBeInTheDocument();
    await userEvent.setup().click(screen.getByRole("tab", { name: "History" }));
    expect(await screen.findAllByText("Approved")).toHaveLength(1);
    expect(screen.getAllByText("Denied")).toHaveLength(1);
    expect(screen.getAllByText("Expired")).toHaveLength(1);
    expect(screen.getByText(/Nothing was sent\./)).toBeVisible();
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    const rows = screen.getByRole("tabpanel").querySelectorAll('li');
    expect(rows).toHaveLength(3);
    for (const row of rows) expect(within(row as HTMLElement).getByText(/^(Approved|Denied|Expired)$/)).toBeVisible();
    expect(screen.getByText("Approved")).toHaveClass("text-done");
    expect(screen.getByText("Denied")).toHaveClass("text-stop");
    // NyxID "push" decisions surface as the mobile channel.
    expect(screen.getByText(/Mobile/)).toBeInTheDocument();
    // The pending request stays in the Waiting section only.
    expect(
      screen.queryByText("Post the drafted summary to #payments-oncall"),
    ).not.toBeInTheDocument();
  });

  it("decides a pending approval through the real endpoint", async () => {
    mockApi({ pending: [PENDING] });
    const user = userEvent.setup();
    render(<ApprovalsView />, { wrapper: createWrapper() });
    await user.click(
      await screen.findByRole("button", { name: /^approve$/i }),
    );
    await waitFor(() => {
      expect(mockPost).toHaveBeenCalledWith(
        "/approvals/requests/req-pending/decide",
        { approved: true },
      );
    });
  });

  it("lands on Rules when nothing is pending and nothing is set up", async () => {
    mockGet.mockImplementation((url: string) => {
      if (url.startsWith("/notifications/settings")) {
        return Promise.resolve({
          grant_expiry_days: 7,
          approval_timeout_secs: 300,
          approval_required: true,
          global_approval_mode: "writes_only",
          telegram_connected: false,
          telegram_enabled: false,
          push_enabled: false,
          push_device_count: 0,
        });
      }
      if (url.startsWith("/approvals/service-configs")) return Promise.resolve({ configs: [] });
      if (url.startsWith("/user-services")) return Promise.resolve({ services: [] });
      return Promise.resolve(listResponse([]));
    });
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(await screen.findByText("No protections yet")).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "Rules" })).toHaveAttribute("aria-selected", "true");
    await userEvent.setup().click(screen.getByRole("tab", { name: /Waiting/ }));
    expect(await screen.findByText("Nothing waiting on you")).toBeInTheDocument();
  });

  it("shows the empty state when nothing is pending", async () => {
    mockApi({ pending: [] });
    render(<ApprovalsView />, { wrapper: createWrapper() });
    expect(
      await screen.findByText("Nothing waiting on you"),
    ).toBeInTheDocument();
  });

  // A row missing a sort key used to throw out of `Array.sort`, and with no
  // router error component that unmounted the whole app — sidebar included —
  // so the page read as "every button is dead" rather than "one row is odd".
  it("still renders when a row is missing its sort timestamps", async () => {
    // Order matters: `Array.sort` only throws when the undated row lands on the
    // left of the comparison, so the undated row must not be first.
    const undated = request({
      id: "req-undated",
      action_description: "Post without an expiry",
      expires_at: undefined as unknown as string,
    });
    const undecided = request({
      id: "req-undecided",
      status: "approved",
      action_description: "Decided at an unknown time",
      created_at: undefined as unknown as string,
      decided_at: null,
    });
    mockGet.mockImplementation((url: string) => {
      if (url.startsWith("/notifications/settings")) {
        return Promise.resolve({ grant_expiry_days: 7 });
      }
      if (url.includes("status=pending")) {
        return Promise.resolve(listResponse([PENDING, undated]));
      }
      return Promise.resolve(listResponse([DECIDED[0]!, undecided]));
    });

    render(<ApprovalsView />, { wrapper: createWrapper() });

    expect(await screen.findByRole("tab", { name: /Waiting \(2\)/ })).toBeInTheDocument();
    expect(screen.getByText("Post without an expiry")).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Post the drafted summary to #payments-oncall" }),
    ).toBeInTheDocument();
    await userEvent.setup().click(screen.getByRole("tab", { name: "History" }));
    expect(await screen.findAllByText("Decided at an unknown time")).toHaveLength(1);
    const history = screen.getByRole("tabpanel");
    const rows = history.querySelectorAll("li");
    expect(rows[0]).toHaveTextContent("Rotate the deploy key");
    expect(rows[1]).toHaveTextContent("Decided at an unknown time");
    expect(within(history).getByText("Unknown date")).toBeInTheDocument();
  });

  it("groups history by local day and sorts actual instants before malformed dates", async () => {
    const now = new Date();
    const yesterday = new Date(now); yesterday.setDate(now.getDate() - 1);
    const requests = [request({ id: "old", status: "approved", action_description: "Yesterday request", decided_at: yesterday.toISOString() }), request({ id: "invalid", status: "expired", action_description: "Malformed date", decided_at: "invalid", created_at: "invalid" }), request({ id: "today", status: "approved", action_description: "Today request", decided_at: now.toISOString() })];
    mockGet.mockImplementation((url: string) => Promise.resolve(url.startsWith("/notifications/settings") ? { grant_expiry_days: 7 } : listResponse(url.includes("status=pending") ? [] : requests)));
    render(<ApprovalsView />, { wrapper: createWrapper() });
    await userEvent.setup().click(await screen.findByRole("tab", { name: "History" }));
    await screen.findByText("Today request");
    const groups = screen.getByRole("tabpanel").querySelectorAll("section");
    expect(groups[0]).toHaveAccessibleName("Today");
    expect(groups[1]).toHaveAccessibleName("Yesterday");
    expect(groups[2]).toHaveAccessibleName("Unknown date");
  });

  it("stays usable when the listing fails: toast, rendered sections, inline retry", async () => {
    const user = userEvent.setup();
    const toastSpy = vi.spyOn(toast, "error");
    mockGet.mockImplementation((url: string) =>
      url.startsWith("/notifications/settings")
        ? Promise.resolve({ grant_expiry_days: 7 })
        : Promise.reject(new Error("backend down")),
    );
    render(<ApprovalsView />, { wrapper: createWrapper() });

    expect(await screen.findByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(screen.queryByText("Nothing waiting on you")).toBeNull();
    expect(screen.getByText("History")).toBeInTheDocument();
    expect(
      screen.queryByText("Failed to load approvals. Please try again."),
    ).not.toBeInTheDocument();
    await waitFor(() => {
      expect(toastSpy).toHaveBeenCalledWith(
        "Could not load approvals",
        expect.objectContaining({ id: "assistant-approvals-load-failed" }),
      );
    });

    mockApi({ pending: [PENDING] });
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("tab", { name: /Waiting \(1\)/ })).toBeInTheDocument();
    toastSpy.mockRestore();
  });

  it("uses server-computed plain-language presentation on pending cards and history rows without stuttering service names", async () => {
    const rawPath =
      "PUT /v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21L5%3AP5";
    const presentation = {
      operation: "Write values to an A1 or named range, replacing existing cells",
      target: "'费用'!L5:P5",
      raw_request: rawPath,
    };
    const pendingSheet = request({
      id: "req-sheet-pending",
      service_name: "Google Drive",
      service_slug: "google-drive",
      action_description: rawPath,
      presentation,
    });
    const decidedSheet = request({
      id: "req-sheet-done",
      status: "approved",
      service_name: "Google Drive",
      service_slug: "google-drive",
      action_description: rawPath,
      presentation,
      decided_at: new Date().toISOString(),
      decision_channel: "web",
    });
    mockGet.mockImplementation((url: string) => {
      if (url.startsWith("/notifications/settings")) {
        return Promise.resolve({ grant_expiry_days: 7 });
      }
      if (url.includes("status=pending")) {
        return Promise.resolve(listResponse([pendingSheet]));
      }
      return Promise.resolve(listResponse([pendingSheet, decidedSheet]));
    });

    const user = userEvent.setup();
    render(<ApprovalsView />, { wrapper: createWrapper() });
    const pendingArticle = await screen.findByRole("article", { name: "Google Drive request" });
    expect(
      within(pendingArticle).getByRole("heading", {
        name: "Write values to an A1 or named range, replacing existing cells · '费用'!L5:P5",
      }),
    ).toBeVisible();
    const details = pendingArticle.querySelector("details");
    expect(details).not.toBeNull();
    expect(details).not.toHaveAttribute("open");
    expect(details).toHaveTextContent(rawPath);

    await user.click(screen.getByRole("tab", { name: "History" }));
    expect(
      await screen.findByText(
        "Write values to an A1 or named range, replacing existing cells · '费用'!L5:P5",
      ),
    ).toBeVisible();
  });
});


it("keeps an original-owner-chat request visible without web mutations", async () => {
  mockApi({pending: [request({decision_destination: "originating_owner_chat"})]});
  render(<ApprovalsView />, {wrapper: createWrapper()});
  expect(await screen.findByText("Review this request in your original private chat with NyxBot.")).toBeInTheDocument();
  expect(screen.getByText(PENDING.action_description!, { selector: "p" })).toBeVisible();
  expect(screen.queryByRole("button", {name: /Approve/})).not.toBeInTheDocument();
  expect(screen.queryByRole("button", {name: "Deny"})).not.toBeInTheDocument();
  expect(mockPost).not.toHaveBeenCalled();
});
