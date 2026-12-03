import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { ApprovalRequestItem } from "@/types/approvals";

const {
  fixtures,
  mockUseApprovalRequests,
  mockDecideMutateAsync,
  mockRefetch,
  mockToastError,
  mockToastSuccess,
} = vi.hoisted(() => ({
  fixtures: {
    requests: [] as ApprovalRequestItem[],
    total: 0,
    isLoading: false,
    error: null as unknown,
    decideRejection: null as Error | null,
  },
  mockUseApprovalRequests: vi.fn(),
  mockDecideMutateAsync: vi.fn(),
  mockRefetch: vi.fn(),
  mockToastError: vi.fn(),
  mockToastSuccess: vi.fn(),
}));

vi.mock("@/hooks/use-approvals", () => ({
  useApprovalRequests: (page: number, perPage: number, status?: string) =>
    mockUseApprovalRequests(page, perPage, status),
  useDecideApproval: () => ({
    mutateAsync: mockDecideMutateAsync,
    isPending: false,
  }),
}));

// ApiError must be a real class so `err instanceof ApiError` in the page works.
// Mirror the real (status, response) constructor signature so the page reads
// `err.message` exactly as it would in production.
vi.mock("@/lib/api-client", () => ({
  ApiError: class ApiError extends Error {
    readonly status: number;
    constructor(status: number, response: { message: string }) {
      super(response.message);
      this.name = "ApiError";
      this.status = status;
    }
  },
}));

vi.mock("sonner", () => ({
  toast: {
    success: mockToastSuccess,
    error: mockToastError,
  },
}));

import { ApiError } from "@/lib/api-client";
import { ApprovalHistoryPage } from "./approval-history";

function makeRequest(
  overrides: Partial<ApprovalRequestItem> = {},
): ApprovalRequestItem {
  return {
    id: "req-1",
    service_name: "OpenAI",
    service_slug: "openai",
    requester_type: "api_key",
    requester_label: "coding-agent",
    operation_summary: "POST /v1/chat/completions",
    action_description: null,
    tool_name: null,
    tool_call_id: null,
    tool_arguments: null,
    is_destructive: null,
    approval_mode: "per_request",
    status: "pending",
    created_at: "2026-05-01T00:00:00Z",
    expires_at: "2026-05-01T00:15:00Z",
    decided_at: null,
    decision_channel: null,
    ...overrides,
  };
}

// Radix Select relies on pointer-capture + scrollIntoView, neither of which
// happy-dom implements. Polyfill them so the dropdown can actually open.
beforeAll(() => {
  if (!Element.prototype.hasPointerCapture) {
    Element.prototype.hasPointerCapture = () => false;
  }
  if (!Element.prototype.setPointerCapture) {
    Element.prototype.setPointerCapture = () => {};
  }
  if (!Element.prototype.releasePointerCapture) {
    Element.prototype.releasePointerCapture = () => {};
  }
  if (!Element.prototype.scrollIntoView) {
    Element.prototype.scrollIntoView = () => {};
  }
});

beforeEach(() => {
  vi.clearAllMocks();
  fixtures.requests = [];
  fixtures.total = 0;
  fixtures.isLoading = false;
  fixtures.error = null;
  fixtures.decideRejection = null;
  mockDecideMutateAsync.mockImplementation(() =>
    fixtures.decideRejection
      ? Promise.reject(fixtures.decideRejection)
      : Promise.resolve({}),
  );
  mockUseApprovalRequests.mockImplementation(() => ({
    data: {
      requests: fixtures.requests,
      total: fixtures.total,
      page: 1,
      per_page: 20,
    },
    isLoading: fixtures.isLoading,
    error: fixtures.error,
    refetch: mockRefetch,
  }));
});

describe("ApprovalHistoryPage", () => {
  it.each(["pending", "approved", "rejected", "expired"] as const)(

    "opens %s execution proposals at their supported review destination on desktop and mobile",
    (status) => {
      const reviewPath = "/assistant?c=original&card=request-execution";
      fixtures.requests = [makeRequest({
        id: "request-execution",
        status,
        execution_proposal: {
          version: 4, supported: true, revision: 1, state: status === "pending" ? "pending" : status === "approved" ? "completed" : "cancelled",

          can_decide: status === "pending", review_path: reviewPath, review: null,
          choices: [], grant_id: null, failure_code: null,
        },
      })];
      fixtures.total = 1;
      render(<ApprovalHistoryPage />);
      const links = screen.getAllByRole("link", { name: "Review" });
      expect(links).toHaveLength(2);
      for (const link of links) expect(link).toHaveAttribute("href", reviewPath);
      expect(screen.queryByRole("button", { name: "Approve" })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Reject" })).not.toBeInTheDocument();
      expect(mockDecideMutateAsync).not.toHaveBeenCalled();
    },
  );

  it("keeps legacy decisions available alongside execution review links", async () => {
    fixtures.requests = [makeRequest({
      id: "execution", execution_proposal: {
        version: 4, supported: true, revision: 1, state: "pending", can_decide: true,
        review_path: "/assistant/approvals", review: null, choices: [], grant_id: null, failure_code: null,
      },
    }), makeRequest({ id: "legacy", service_name: "Legacy service" })];
    fixtures.total = 2;
    render(<ApprovalHistoryPage />);
    expect(screen.getAllByRole("link", { name: "Review" })).toHaveLength(2);
    expect(screen.getAllByRole("button", { name: "Approve" })).toHaveLength(2);
    expect(screen.getAllByRole("button", { name: "Reject" })).toHaveLength(2);
    await userEvent.click(screen.getAllByRole("button", { name: "Approve" })[0]!);
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(within(dialog).getByRole("button", { name: "Approve" }));
    expect(mockDecideMutateAsync).toHaveBeenCalledWith({ requestId: "legacy", approved: true });
  });

  it("can discover a new request after an empty page and refresh its expiry", async () => {
    const view = render(<ApprovalHistoryPage />);
    expect(screen.getByText("No Approval Requests")).toBeInTheDocument();
    mockRefetch.mockImplementationOnce(() => {
      fixtures.requests = [makeRequest()]; fixtures.total = 1;
      view.rerender(<ApprovalHistoryPage />);
      return Promise.resolve({});
    });
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(mockRefetch).toHaveBeenCalledOnce();
    expect(screen.getAllByRole("button", { name: /approve/i }).length).toBeGreaterThan(0);
    mockRefetch.mockImplementationOnce(() => {
      fixtures.requests = [makeRequest({ status: "expired" })];
      view.rerender(<ApprovalHistoryPage />);
      return Promise.resolve({});
    });
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(screen.queryByRole("button", { name: /approve/i })).not.toBeInTheDocument();
    expect(screen.getAllByText("Expired").length).toBeGreaterThan(0);
  });
  it("requests the first page, perPage 20, and no status filter by default", () => {
    render(<ApprovalHistoryPage />);
    // "all" maps to undefined so the hook is not narrowed by status.
    expect(mockUseApprovalRequests).toHaveBeenCalledWith(1, 20, undefined);
  });

  it("renders one table row per proxy request with service, slug, requester, action, status", () => {
    fixtures.requests = [
      makeRequest({
        id: "r1",
        service_name: "OpenAI",
        service_slug: "openai",
        requester_label: "coding-agent",
        requester_type: "api_key",
        operation_summary: "POST /v1/chat/completions",
        action_description: "Generate a chat completion",
        status: "approved",
        created_at: "2026-05-01T00:00:00Z",
        decided_at: "2026-05-02T00:00:00Z",
      }),
      makeRequest({
        id: "r2",
        service_name: "GitHub",
        service_slug: "github",
        requester_label: null,
        requester_type: "user",
        operation_summary: "GET /repos",
        status: "rejected",
      }),
    ];
    fixtures.total = 2;

    render(<ApprovalHistoryPage />);

    const table = screen.getByRole("table");
    expect(within(table).getByText("OpenAI")).toBeInTheDocument();
    expect(within(table).getByText("openai")).toBeInTheDocument();
    expect(within(table).getByText("GitHub")).toBeInTheDocument();
    // requester_label is shown when present; falls back to requester_type.
    expect(within(table).getByText("coding-agent")).toBeInTheDocument();
    // r2 has a null label, so "user" stands in for the label and is also the
    // secondary type line -> 2 occurrences.
    expect(within(table).getAllByText("user")).toHaveLength(2);
    // action_description takes precedence over operation_summary as the title.
    expect(
      within(table).getByText("Generate a chat completion"),
    ).toBeInTheDocument();
    // ...with operation_summary shown as the secondary line beneath it.
    expect(
      within(table).getByText("POST /v1/chat/completions"),
    ).toBeInTheDocument();
    // r2 has no action_description, so its operation_summary is the title.
    expect(within(table).getByText("GET /repos")).toBeInTheDocument();
    // Distinct status badges per row.
    expect(within(table).getByText("Approved")).toBeInTheDocument();
    expect(within(table).getByText("Rejected")).toBeInTheDocument();
    // Decided cell renders "-" for the row that has no decided_at.
    expect(within(table).getByText("-")).toBeInTheDocument();
  });

  it("renders tool approvals with the tool name and a Destructive badge", () => {
    fixtures.requests = [
      makeRequest({
        id: "tool-1",
        tool_name: "delete_repository",
        tool_arguments: '{"repo":"acme/site"}',
        is_destructive: true,
        status: "approved",
      }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    const table = screen.getByRole("table");
    expect(within(table).getByText("delete_repository")).toBeInTheDocument();
    // Tool rows use a fixed action title plus the serialized arguments line.
    expect(within(table).getByText("Tool execution approval")).toBeInTheDocument();
    expect(within(table).getByText('{"repo":"acme/site"}')).toBeInTheDocument();
    // is_destructive surfaces a Destructive badge.
    expect(within(table).getByText("Destructive")).toBeInTheDocument();
  });

  it("synthesizes a human label from method + resource when no description or summary is supplied", () => {
    fixtures.requests = [
      makeRequest({
        id: "r-synth",
        service_name: "NyxID",
        service_slug: "nyxid",
        action_description: null,
        operation_summary: "",
        http_method: "DELETE",
        resource: "/api/v1/sessions/abc",
        status: "approved",
      }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    const table = screen.getByRole("table");
    // Primary affordance is the synthesized human label, not the raw form.
    expect(within(table).getByText("Revoke a session")).toBeInTheDocument();
    // ...and the raw method/resource is retained as secondary detail because
    // no action_description was supplied.
    expect(
      within(table).getByText("DELETE /api/v1/sessions/abc"),
    ).toBeInTheDocument();
  });

  it("drops the raw method/resource secondary line when an action_description is present", () => {
    fixtures.requests = [
      makeRequest({
        id: "r-drop",
        service_name: "NyxID",
        service_slug: "nyxid",
        action_description: "Expire a user session",
        operation_summary: "",
        http_method: "DELETE",
        resource: "/api/v1/sessions/abc",
        status: "approved",
      }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    const table = screen.getByRole("table");
    expect(
      within(table).getByText("Expire a user session"),
    ).toBeInTheDocument();
    // The raw `METHOD /resource` form is redundant noise once a human
    // action_description is present, so it must not render.
    expect(
      within(table).queryByText("DELETE /api/v1/sessions/abc"),
    ).not.toBeInTheDocument();
  });

  it("falls back to a neutral placeholder when nothing describes the request", () => {
    fixtures.requests = [
      makeRequest({
        id: "r-empty",
        service_name: "NyxID",
        service_slug: "nyxid",
        action_description: null,
        operation_summary: "",
        http_method: null,
        resource: null,
        verb: null,
        status: "approved",
      }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    const table = screen.getByRole("table");
    expect(within(table).getByText("Proxy request")).toBeInTheDocument();
  });

  it("changing the status filter re-queries the hook with that status and resets to page 1", async () => {
    const user = userEvent.setup();
    fixtures.requests = [makeRequest()];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    expect(mockUseApprovalRequests).toHaveBeenLastCalledWith(1, 20, undefined);

    await user.click(screen.getByRole("combobox"));
    await user.click(await screen.findByRole("option", { name: "Approved" }));

    await waitFor(() => {
      expect(mockUseApprovalRequests).toHaveBeenLastCalledWith(
        1,
        20,
        "approved",
      );
    });
  });

  it("approving a pending request confirms then calls useDecideApproval with approved=true", async () => {
    const user = userEvent.setup();
    fixtures.requests = [
      makeRequest({ id: "req-42", service_name: "OpenAI", status: "pending" }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    // Desktop table + mobile card each render an Approve button; either opens
    // the same confirmation dialog. Use the first.
    const approveTriggers = screen.getAllByRole("button", { name: /approve/i });
    await user.click(approveTriggers[0]!);

    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText(/approve access to "OpenAI"/i),
    ).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Approve" }));

    await waitFor(() => {
      expect(mockDecideMutateAsync).toHaveBeenCalledWith({
        requestId: "req-42",
        approved: true,
      });
    });
    expect(mockToastSuccess).toHaveBeenCalledWith("Request approved");
  });

  it("shows the reusable-grant copy in the approve dialog for a grant-mode request", async () => {
    const user = userEvent.setup();
    fixtures.requests = [
      makeRequest({
        id: "req-grant",
        service_name: "OpenAI",
        status: "pending",
        approval_mode: "grant",
      }),
    ];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    const approveTriggers = screen.getAllByRole("button", { name: /approve/i });
    await user.click(approveTriggers[0]!);

    const dialog = await screen.findByRole("dialog");
    // grant mode swaps the per-request copy for the reusable-grant copy.
    expect(
      within(dialog).getByText(
        /A reusable approval grant will be created using your configured expiry\./i,
      ),
    ).toBeInTheDocument();
    // ...and the per-request sentence is NOT shown for a grant-mode request.
    expect(
      within(dialog).queryByText(
        /This approval applies only to the current request\./i,
      ),
    ).not.toBeInTheDocument();
  });

  it("surfaces the ApiError message via toast.error when a decision fails", async () => {
    const user = userEvent.setup();
    fixtures.requests = [
      makeRequest({ id: "req-99", service_name: "OpenAI", status: "pending" }),
    ];
    fixtures.total = 1;
    fixtures.decideRejection = new ApiError(409, {
      error: "conflict",
      error_code: 4090,
      message: "Request already decided",
    });

    render(<ApprovalHistoryPage />);

    const rejectTriggers = screen.getAllByRole("button", { name: /reject/i });
    await user.click(rejectTriggers[0]!);
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Reject" }));

    await waitFor(() => {
      expect(mockToastError).toHaveBeenCalledWith("Request already decided");
    });
    expect(mockToastSuccess).not.toHaveBeenCalled();
  });

  it("renders the empty state and no table when there are no requests", () => {
    fixtures.requests = [];
    fixtures.total = 0;

    render(<ApprovalHistoryPage />);

    expect(screen.getByText("No Approval Requests")).toBeInTheDocument();
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
  });

  it("renders skeletons (no table, no empty state) while loading", () => {
    fixtures.isLoading = true;

    render(<ApprovalHistoryPage />);

    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    expect(screen.queryByText("No Approval Requests")).not.toBeInTheDocument();
    expect(
      screen.queryByText("Failed to load approval history. Please try again."),
    ).not.toBeInTheDocument();
  });

  it("renders an error banner with a retry that calls refetch", async () => {
    const user = userEvent.setup();
    fixtures.error = new Error("boom");

    render(<ApprovalHistoryPage />);

    expect(
      screen.getByText("Failed to load approval history. Please try again."),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /retry/i }));
    expect(mockRefetch).toHaveBeenCalled();
  });

  it("hides pagination when there is a single page of results", () => {
    fixtures.requests = [makeRequest()];
    fixtures.total = 1;

    render(<ApprovalHistoryPage />);

    expect(
      screen.queryByRole("button", { name: "Next page" }),
    ).not.toBeInTheDocument();
  });

  it("shows pagination controls (prev disabled on page 1) when total exceeds one page", () => {
    fixtures.requests = [makeRequest()];
    fixtures.total = 25; // 25 / 20 perPage => 2 pages

    render(<ApprovalHistoryPage />);

    const next = screen.getByRole("button", { name: "Next page" });
    const prev = screen.getByRole("button", { name: "Previous page" });
    expect(next).toBeEnabled();
    expect(prev).toBeDisabled();
    expect(screen.getByText(/Page 1 of 2/)).toBeInTheDocument();
  });

  it("advancing a page re-queries useApprovalRequests for page 2", async () => {
    const user = userEvent.setup();
    fixtures.requests = [makeRequest()];
    fixtures.total = 25;

    render(<ApprovalHistoryPage />);

    await user.click(screen.getByRole("button", { name: "Next page" }));

    await waitFor(() => {
      expect(mockUseApprovalRequests).toHaveBeenLastCalledWith(2, 20, undefined);
    });
  });
});


describe("owner-chat decision destination", () => {
  it("expires mounted owner-chat rows at each deadline in compact and table layouts without a web action", async () => {
    vi.useFakeTimers();
    const start = Date.parse("2026-11-28T00:00:00Z");
    vi.setSystemTime(start);
    try {
      const reviewPath = "/assistant?c=task&card=execution";
      fixtures.requests = [
        makeRequest({ id: "first", service_name: "First ledger", decision_destination: "originating_owner_chat", expires_at: new Date(start + 1_000).toISOString() }),
        makeRequest({ id: "second", service_name: "Second ledger", decision_destination: "originating_owner_chat", expires_at: new Date(start + 2_000).toISOString() }),
        makeRequest({ id: "ordinary", service_name: "Ordinary write" }),
        makeRequest({ id: "execution", service_name: "Execution review", execution_proposal: {
          version: 5, supported: true, revision: 1, state: "pending", can_decide: true,
          review_path: reviewPath, review: null, choices: [], grant_id: null, failure_code: null,
        } }),
      ];
      fixtures.total = fixtures.requests.length;
      const view = render(<ApprovalHistoryPage />);
      const check = (name: string, expired: boolean) => {
        for (const [layout, selector] of [[view.container.querySelector<HTMLElement>(".md\\:hidden")!, "div.relative"], [screen.getByRole("table"), "tr"]] as const) {
          const row = within(layout).getByText(name).closest(selector) as HTMLElement;
          expect(within(row).getByText(expired ? "Expired" : "Pending")).toBeInTheDocument();
          expect(within(row).queryByText("Review this request in your original private chat with NyxBot.") !== null).toBe(!expired);
          expect(within(row).queryByRole("button")).not.toBeInTheDocument();
          expect(within(row).queryByRole("link")).not.toBeInTheDocument();
        }
      };
      check("First ledger", false);
      check("Second ledger", false);
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      check("First ledger", true);
      check("Second ledger", false);
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      check("First ledger", true);
      check("Second ledger", true);
      expect(screen.getAllByRole("link", { name: "Review" })).toHaveLength(2);
      for (const link of screen.getAllByRole("link", { name: "Review" })) expect(link).toHaveAttribute("href", reviewPath);
      expect(screen.getAllByRole("button", { name: "Approve" })).toHaveLength(2);
      expect(screen.getAllByRole("button", { name: "Reject" })).toHaveLength(2);
      expect(mockDecideMutateAsync).not.toHaveBeenCalled();
      expect(mockRefetch).not.toHaveBeenCalled();
      view.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ["pending", "2099-01-01T00:00:00Z", "Pending", true],
    ["pending", "2000-01-01T00:00:00Z", "Expired", false],
    ["expired", "2099-01-01T00:00:00Z", "Expired", false],
    ["approved", "2000-01-01T00:00:00Z", "Approved", false],
    ["rejected", "2000-01-01T00:00:00Z", "Rejected", false],
    ["pending", "invalid-server-deadline", "Pending", false],
  ] as const)("keeps %s history factual in both layouts with no owner-chat decisions", (status, expires_at, label, live) => {
    const reviewPath = "/assistant?c=execution-origin&card=proposal";
    fixtures.requests = [
      makeRequest({id: "dm", service_name: "Owner ledger", status, expires_at, decision_destination: "originating_owner_chat"}),
      makeRequest({id: "ordinary", service_name: "Ordinary write"}),
      makeRequest({id: "proposal", service_name: "Execution scope", status: "approved", execution_proposal: {
        version: 5, supported: true, revision: 1, state: "completed", can_decide: false,
        review_path: reviewPath, review: null, choices: [], grant_id: null, failure_code: null,
      }}),
    ];
    fixtures.total = 3;
    const view = render(<ApprovalHistoryPage />);
    const mobile = view.container.querySelector(".md\\:hidden")!;
    for (const [layout, selector] of [[mobile, "div.relative"], [screen.getByRole("table"), "tr"]] as const) {
      const row = within(layout as HTMLElement).getByText("Owner ledger").closest(selector) as HTMLElement;
      expect(within(row).getByText(label)).toBeInTheDocument();
      expect(within(row).queryByRole("button")).not.toBeInTheDocument();
      expect(within(row).queryByRole("link")).not.toBeInTheDocument();
      expect(within(row).queryByText("Review this request in your original private chat with NyxBot.") !== null).toBe(live);
      expect(within(row).queryByText("Waiting for the server") !== null).toBe(!Number.isFinite(Date.parse(expires_at)));
      const ordinary = within(layout as HTMLElement).getByText("Ordinary write").closest(selector) as HTMLElement;
      expect(within(ordinary).getByRole("button", {name: "Approve"})).toBeInTheDocument();
      expect(within(ordinary).getByRole("button", {name: "Reject"})).toBeInTheDocument();
      const proposal = within(layout as HTMLElement).getByText("Execution scope").closest(selector) as HTMLElement;
      expect(within(proposal).queryByText("Review this request in your original private chat with NyxBot.")).not.toBeInTheDocument();
      expect(within(proposal).getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewPath);
      expect(within(proposal).queryByRole("button")).not.toBeInTheDocument();
    }
    expect(mockDecideMutateAsync).not.toHaveBeenCalled();
  });
});


describe("integrated history action destinations", () => {
  it.each([
    ["mobile", "Approve", true],
    ["mobile", "Reject", false],
    ["desktop", "Approve", true],
    ["desktop", "Reject", false],
  ] as const)("routes only the legacy %s %s action to its decision endpoint", async (layout, action, approved) => {
    const user = userEvent.setup();
    const reviewPath = "/assistant?c=original-task&card=exact-execution";
    fixtures.requests = [
      makeRequest({ id: "bound", service_name: "Original-chat request", expires_at: "2099-01-01T00:00:00Z", decision_destination: "originating_owner_chat" }),
      makeRequest({ id: "exact-execution", service_name: "Execution review", status: "expired", execution_proposal: {
        version: 5, supported: true, revision: 1, state: "cancelled", can_decide: false,
        review_path: reviewPath, review: null, choices: [], grant_id: null, failure_code: null,
      } }),
      makeRequest({ id: "ordinary", service_name: "Legacy decision" }),
    ];
    fixtures.total = fixtures.requests.length;
    const view = render(<ApprovalHistoryPage />);
    const surface = layout === "mobile"
      ? view.container.querySelector<HTMLElement>(".md\\:hidden")!
      : screen.getByRole("table");
    const selector = layout === "mobile" ? "div.relative" : "tr";
    const bound = within(surface).getByText("Original-chat request").closest(selector) as HTMLElement;
    expect(within(bound).getByText("Review this request in your original private chat with NyxBot.")).toBeInTheDocument();
    expect(within(bound).queryByRole("button")).not.toBeInTheDocument();
    expect(within(bound).queryByRole("link")).not.toBeInTheDocument();
    const execution = within(surface).getByText("Execution review").closest(selector) as HTMLElement;
    expect(within(execution).getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewPath);
    expect(within(execution).queryByRole("button")).not.toBeInTheDocument();
    expect(mockDecideMutateAsync).not.toHaveBeenCalled();
    const ordinary = within(surface).getByText("Legacy decision").closest(selector) as HTMLElement;
    await user.click(within(ordinary).getByRole("button", { name: action }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: action }));
    await waitFor(() => expect(mockDecideMutateAsync).toHaveBeenCalledExactlyOnceWith({ requestId: "ordinary", approved }));
  });

  it.each(["pending", "approved", "rejected", "expired"] as const)("keeps the %s original-chat restriction authoritative even with execution metadata", (status) => {
    fixtures.requests = [makeRequest({
      status, decision_destination: "originating_owner_chat", expires_at: "2099-01-01T00:00:00Z",
      execution_proposal: { version: 5, supported: true, revision: 1, state: "pending", can_decide: true,
        review_path: "/assistant?c=original&card=restricted", review: null, choices: [], grant_id: null, failure_code: null },
    })];
    fixtures.total = 1;
    render(<ApprovalHistoryPage />);
    expect(screen.queryAllByText("Review this request in your original private chat with NyxBot.")).toHaveLength(status === "pending" ? 2 : 0);
    expect(screen.queryByRole("columnheader", { name: "Actions" }) !== null).toBe(status === "pending");
    expect(screen.queryByRole("link", { name: "Review" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Approve" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Reject" })).not.toBeInTheDocument();
    expect(mockDecideMutateAsync).not.toHaveBeenCalled();
  });
});
