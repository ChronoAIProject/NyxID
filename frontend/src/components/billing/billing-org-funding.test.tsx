import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import {
  FundingLinkPanel,
  TransferForm,
  TransferHistory,
} from "./billing-org-funding";
import type { FundingLink } from "@/schemas/billing-funding";
import { ApiError } from "@/lib/api-error";

const api = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  put: vi.fn(),
}));
vi.mock("@/lib/api-client", () => ({ api }));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (state: { user: { id: string } }) => unknown) =>
    select({ user: { id: "donor" } }),
}));

const pending: FundingLink = {
  id: "offer",
  org_id: "org",
  donor_user_id: "donor",
  is_caller_donor: true,
  revision: 2,
  consent_revision: 2,
  status: "pending_org_approval",
  allowed_source_kinds: ["grant"],
  threshold: "10",
  replenish_amount: "5",
  total_limit: "30",
  total_transferred: "0",
  total_reserved: "0",
  current_period_transferred: "0",
  period_kind: null,
  period_limit: null,
  cooldown_secs: 300,
  expires_at: null,
  last_failure_code: null,
  last_replenished_at: null,
};
const receipt = {
  id: "receipt",
  source_owner_id: "donor",
  destination_owner_id: "org",
  source_kind: "grant",
  amount: "1.000000000001",
  status: "completed",
  created_at: "2026-02-01T12:00:00Z",
  grant_expires_at: null,
  failure_code: null,
};
const sources = {
  destination_org_id: "org",
  destination_org_name: "Example organization",
  destination_ready: true,
  wallet_transfer_supported: false,
  wallet_transfer_step_credits: "0.01",
  wallet: null,
  grants: [
    {
      grant_id: "grant",
      reason: "Issuer award",
      available: "10",
      remaining: "10",
      scope: { all_services: true, service_ids: [], service_slugs: [] },
      expires_at: null,
      full_transfer_only: false,
      full_transfer_blocked_by_holds: false,
    },
  ],
};
function setup(node: ReactNode) {
  return render(
    <QueryClientProvider
      client={
        new QueryClient({
          defaultOptions: {
            queries: { retry: false },
            mutations: { retry: false },
          },
        })
      }
    >
      {node}
    </QueryClientProvider>,
  );
}
function list(links: FundingLink[]) {
  return { links, wallet_transfer_supported: false };
}

beforeEach(() => {
  vi.resetAllMocks();
  sessionStorage.clear();
});

it("offers personal funding as a member without admin reads or self-acceptance", async () => {
  api.get.mockResolvedValue(list([{ ...pending, org_id: "different" }]));
  api.post.mockResolvedValue(pending);
  setup(<FundingLinkPanel orgId="org" mineOnly />);
  await userEvent.click(
    await screen.findByRole("button", { name: "Link my credits" }),
  );
  expect(
    screen.queryByText("Accept immediately as organization administrator"),
  ).not.toBeInTheDocument();
  await userEvent.click(
    screen.getByRole("checkbox", { name: /authorize automatic transfers/ }),
  );
  await userEvent.click(
    screen.getByRole("button", { name: "Save funding consent" }),
  );
  await waitFor(() =>
    expect(api.post).toHaveBeenCalledWith(
      "/billing/funding-links",
      expect.objectContaining({
        org_id: "org",
        attach_now: false,
        consent_confirmed: true,
        allowed_source_kinds: ["grant"],
      }),
    ),
  );
  expect(
    api.get.mock.calls.every(([url]) => url === "/billing/funding-links"),
  ).toBe(true);
});

it("admits an admin acceptance of the exact offered revision and permits a separate self offer", async () => {
  const otherOffer = {
    ...pending,
    is_caller_donor: false,
    donor_display_name: "Member donor",
  };
  api.get.mockResolvedValue(list([otherOffer]));
  api.post.mockResolvedValue({ ...otherOffer, status: "active" });
  setup(<FundingLinkPanel orgId="org" />);
  expect(await screen.findByText("Member donor")).toBeInTheDocument();
  expect(
    await screen.findByRole("button", { name: "Link my credits" }),
  ).toBeEnabled();
  expect(
    screen.queryByRole("button", { name: "Edit" }),
  ).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Accept funding" }));
  await waitFor(() =>
    expect(api.post).toHaveBeenCalledWith(
      "/billing/funding-links/offer/attach",
      {
        expected_consent_revision: 2,
      },
    ),
  );
});

it("edits the donor's own offer with pending consent and displays the organization name", async () => {
  api.get.mockResolvedValue(list([pending]));
  api.put.mockResolvedValue({ ...pending, revision: 3, consent_revision: 3 });
  setup(<FundingLinkPanel orgNames={{ org: "Example organization" }} />);
  expect(await screen.findByText("Example organization")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  const amount = screen.getByLabelText("Contribution amount");
  expect(amount).toHaveValue("5");
  await userEvent.clear(amount);
  await userEvent.type(amount, "4");
  await userEvent.click(
    screen.getByRole("checkbox", { name: /authorize automatic transfers/ }),
  );
  await userEvent.click(
    screen.getByRole("button", { name: "Save funding consent" }),
  );
  await waitFor(() =>
    expect(api.put).toHaveBeenCalledWith(
      "/billing/funding-links/offer",
      expect.objectContaining({
        expected_revision: 2,
        attach_now: false,
        replenish_amount: "4",
      }),
    ),
  );
});

it("blocks replacing an accepted sponsor and omits controls on revoked links", async () => {
  api.get.mockResolvedValue(
    list([
      { ...pending, is_caller_donor: false, status: "active", id: "accepted" },
      { ...pending, id: "another", is_caller_donor: false },
      { ...pending, id: "revoked", status: "revoked" },
    ]),
  );
  setup(<FundingLinkPanel orgId="org" />);
  expect(
    await screen.findByRole("button", { name: "Accept funding" }),
  ).toBeDisabled();
  expect(screen.getAllByRole("button", { name: "Disconnect" })).toHaveLength(2);
  expect(screen.getByRole("button", { name: "Link my credits" })).toBeEnabled();
  expect(
    screen.getByText(/already has an accepted funding link/),
  ).toBeInTheDocument();
});

it("locks the reviewed transfer after ambiguity, reuses the request and reads back the receipt", async () => {
  api.get.mockImplementation((path: string) =>
    Promise.resolve(
      path.endsWith("/receipt")
        ? receipt
        : {
            destination_org_id: "org",
            destination_org_name: "Example organization",
            destination_ready: true,
            wallet_transfer_supported: false,
            wallet_transfer_step_credits: "0.01",
            wallet: null,
            grants: [
              {
                grant_id: "grant",
                reason: "Issuer award",
                available: "10",
                remaining: "10",
                scope: {
                  all_services: true,
                  service_ids: [],
                  service_slugs: [],
                },
                expires_at: null,
                full_transfer_only: false,
                full_transfer_blocked_by_holds: false,
              },
            ],
          },
    ),
  );
  api.post
    .mockRejectedValueOnce(new Error("Network unavailable"))
    .mockResolvedValueOnce({ ...receipt, status: "source_held" });
  setup(<TransferForm orgId="org" onClose={vi.fn()} />);
  await userEvent.selectOptions(
    await screen.findByLabelText("Personal credit source"),
    "grant",
  );
  await userEvent.type(screen.getByLabelText("Amount"), "1.000000000001");
  await userEvent.click(
    screen.getByRole("button", { name: "Review contribution" }),
  );
  expect(screen.getByText(/Personal · Issuer award/)).toBeInTheDocument();
  await userEvent.click(
    screen.getByRole("button", { name: "Confirm transfer" }),
  );
  expect(await screen.findByText(/outcome is unresolved/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Back" })).toBeDisabled();
  const body = api.post.mock.calls[0]?.[1];
  await userEvent.click(
    screen.getByRole("button", { name: "Confirm transfer" }),
  );
  await waitFor(() =>
    expect(api.post).toHaveBeenLastCalledWith("/billing/transfers", body),
  );
  expect(
    await screen.findByText("Transfer status · Completed"),
  ).toBeInTheDocument();
  expect(screen.getByText("Transfer receipt · receipt")).toBeInTheDocument();
});

it.each([400, 401, 402, 403, 404, 409, 422, 501])(
  "clears unresolved state and the saved review after a definite HTTP %s retry",
  async (status) => {
    api.get.mockResolvedValue(sources);
    api.post
      .mockRejectedValueOnce(new Error("Network unavailable"))
      .mockRejectedValueOnce(
        new ApiError(status, {
          error: status === 501 ? "credit_transfer_unsupported" : "conflict",
          error_code: status === 501 ? 13600 : 1004,
          message: "Transfer refused",
        }),
      );
    setup(<TransferForm orgId="org" onClose={vi.fn()} />);
    await userEvent.selectOptions(
      await screen.findByLabelText("Personal credit source"),
      "grant",
    );
    await userEvent.type(screen.getByLabelText("Amount"), "1");
    await userEvent.click(
      screen.getByRole("button", { name: "Review contribution" }),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Confirm transfer" }),
    );
    expect(
      await screen.findByText(/outcome is unresolved/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Back" })).toBeDisabled();
    const storageKey = "credit-transfer-in-flight:donor:org";
    expect(sessionStorage.getItem(storageKey)).not.toBeNull();
    const request = api.post.mock.calls[0]?.[1];

    await userEvent.click(
      screen.getByRole("button", { name: "Confirm transfer" }),
    );
    await waitFor(() => {
      expect(
        screen.queryByText(/outcome is unresolved/),
      ).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Back" })).toBeEnabled();
      expect(sessionStorage.getItem(storageKey)).toBeNull();
    });
    expect(api.post).toHaveBeenNthCalledWith(2, "/billing/transfers", request);
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByLabelText("Personal credit source")).toBeInTheDocument();
  },
);

it("keeps Back enabled and clears the saved review after a 501 refusal", async () => {
  api.get.mockResolvedValue({
    ...sources,
    wallet_transfer_supported: true,
    wallet: { available: "10", transferable: "10" },
  });
  api.post.mockRejectedValue(
    new ApiError(501, {
      error: "credit_transfer_unsupported",
      error_code: 13600,
      message: "Purchased transfers are unavailable",
    }),
  );
  setup(<TransferForm orgId="org" onClose={vi.fn()} />);
  await userEvent.selectOptions(
    await screen.findByLabelText("Personal credit source"),
    "wallet",
  );
  await userEvent.type(screen.getByLabelText("Amount"), "1");
  await userEvent.click(
    screen.getByRole("button", { name: "Review contribution" }),
  );
  await userEvent.click(
    screen.getByRole("button", { name: "Confirm transfer" }),
  );
  expect(
    await screen.findByText("Purchased transfers are unavailable"),
  ).toBeInTheDocument();
  expect(screen.queryByText(/outcome is unresolved/)).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Back" })).toBeEnabled();
  expect(
    sessionStorage.getItem("credit-transfer-in-flight:donor:org"),
  ).toBeNull();
});

it("paginates a member's own history with readable statuses", async () => {
  api.get.mockImplementation((path: string) =>
    Promise.resolve({
      transfers: [
        {
          ...receipt,
          id: path.includes("page=2") ? "older" : "recent",
          status: "manual_review_required",
        },
      ],
      page: path.includes("page=2") ? 2 : 1,
      per_page: 20,
      total: 21,
    }),
  );
  setup(<TransferHistory orgId="org" mineOnly />);
  expect(
    await screen.findByText("Transfer receipt · recent"),
  ).toBeInTheDocument();
  expect(screen.getByText(/Manual review required/)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Next" }));
  expect(
    await screen.findByText("Transfer receipt · older"),
  ).toBeInTheDocument();
  expect(api.get).toHaveBeenLastCalledWith(
    "/billing/transfers?period=all&page=2&destination_org_id=org&mine_only=true",
  );
  expect(screen.getByRole("button", { name: "Next" })).toBeDisabled();
});

it("keeps a donor from resuming an administrator's independent pause", async () => {
  api.get.mockResolvedValue(
    list([
      {
        ...pending,
        status: "paused",
        paused_by_donor: false,
        paused_by_org: true,
      },
    ]),
  );
  api.post.mockResolvedValue({
    ...pending,
    status: "paused",
    paused_by_donor: true,
    paused_by_org: true,
  });
  setup(<FundingLinkPanel orgId="org" mineOnly />);
  expect(await screen.findByRole("button", { name: "Pause" })).toBeEnabled();
  expect(
    screen.queryByRole("button", { name: "Resume" }),
  ).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Pause" }));
  await waitFor(() =>
    expect(api.post).toHaveBeenCalledWith(
      "/billing/funding-links/offer/pause",
      { expected_revision: 2 },
    ),
  );
});
