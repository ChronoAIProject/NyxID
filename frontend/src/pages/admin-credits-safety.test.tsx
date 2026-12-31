import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { AdminCreditsPage } from "./admin-credits";
import { useSyncExternalStore } from "react";
const mock = vi.hoisted(() => ({
  admin: true,
  offers: false,
  allowanceActive: true,
  extraDisabled: false,
  replaceAllowance: vi.fn(),
  targetKind: "all_users",
  scheduleActive: true,
  scheduleAmount: undefined as string | undefined,
  scheduleWhole: 20,
  scheduleTiming: undefined as "calendar" | "recipient" | undefined,
  capable: false,
  overviewFailure: true,
  updateAllowance: vi.fn(),
  updateSchedule: vi.fn(),
  navigate: vi.fn(),
  search: {} as Record<string, unknown>,
  listeners: new Set<() => void>(),
}));
vi.mock("@tanstack/react-router", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tanstack/react-router")>()),
  useSearch: () =>
    useSyncExternalStore(
      (listener) => {
        mock.listeners.add(listener);
        return () => {
          mock.listeners.delete(listener);
        };
      },
      () => mock.search,
    ),
  useNavigate: () => (options: { search: Record<string, unknown> }) => {
    mock.navigate(options);
    mock.search = options.search;
    mock.listeners.forEach((listener) => listener());
  },
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (s: unknown) => unknown) =>
    select({ user: { is_admin: mock.admin } }),
}));
vi.mock("@/hooks/use-credit-offers", () => ({
  useCreditOffers: () => ({ data: { enabled: mock.offers } }),
}));
vi.mock("@/hooks/use-services", () => ({
  useServices: () => ({
    data: [
      {
        id: "service-a",
        slug: "test",
        name: "Test service",
        allowance_metrics: ["requests", "images"],
        effective_platform_metric: "requests",
      },
    ],
  }),
}));
vi.mock("@/hooks/use-billing-credits", () => ({
  useAllocationOverview: () => ({
    data: mock.capable
      ? {
          allocations_v1: true,
          summary: {
            remaining: "123.000000000001",
            unreserved: "120",
            held: "3.000000000001",
            pending_activation: "0",
            pending_reclaim: "0",
            expired_awaiting_cleanup: "0",
            restricted: "1",
            generated_at: "2026-10-19T00:00:00Z",
          },
        }
      : undefined,
    isError: mock.overviewFailure,
    refetch: vi.fn(),
  }),
  useAllocateCredits: () => ({
    isPending: false,
    mutateAsync: vi.fn(),
    reset: vi.fn(),
  }),
  useAdminCreditGrants: () => ({ data: { grants: [] } }),
  useAdminAllowances: () => ({
    data: {
      allowances: [
        {
          id: "allowance-a",
          bundle_id: mock.extraDisabled ? "bundle" : null,
          service_id: "service-a",
          service_slug: "test",
          quantity: 10,
          metric: "requests",
          recurrence: "monthly",
          timing: mock.scheduleTiming,
          target_kind: mock.targetKind,
          target_org_ids:
            mock.targetKind === "org_members" ? ["a", "b", "c"] : [],
          target_group_ids: mock.targetKind === "groups" ? ["a", "b"] : [],
          target_user_ids: [],
          is_active: mock.allowanceActive,
        },
        ...(mock.extraDisabled
          ? [
              {
                id: "allowance-b",
                bundle_id: "bundle",
                service_id: "service-a",
                service_slug: "test",
                quantity: 20,
                metric: "images",
                recurrence: "daily",
                target_kind: "all_users",
                target_user_ids: [],
                target_org_ids: [],
                target_group_ids: [],
                is_active: false,
              },
            ]
          : []),
      ],
    },
  }),
  useAdminCreditSchedules: () => ({
    data: {
      schedules: [
        {
          id: "schedule-a",
          amount_credits: mock.scheduleWhole,
          amount: mock.scheduleAmount,
          expiry: { kind: "end_of_period" },
          recurrence: "monthly",
          timing: mock.scheduleTiming,
          target_kind: mock.targetKind,
          target_org_ids:
            mock.targetKind === "org_members" ? ["a", "b", "c"] : [],
          target_group_ids: mock.targetKind === "groups" ? ["a", "b"] : [],
          target_user_ids: [],
          is_active: mock.scheduleActive,
          skipped_periods: 0,
          scope: { all_services: true, service_ids: [] },
        },
      ],
    },
  }),
  useIssueCreditGrant: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useRevokeCreditGrant: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useCreateAllowanceBundle: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useReplaceAllowanceBundle: () => ({
    isPending: false,
    mutateAsync: mock.replaceAllowance,
  }),
  useCreateCreditSchedule: () => ({ isPending: false, mutateAsync: vi.fn() }),
  useSetAllowanceBundleActive: () => ({
    isPending: false,
    mutateAsync: mock.updateAllowance,
  }),
  useUpdateCreditSchedule: () => ({
    isPending: false,
    mutateAsync: mock.updateSchedule,
  }),
}));
beforeEach(() => {
  vi.clearAllMocks();
  mock.admin = true;
  mock.offers = false;
  mock.allowanceActive = true;
  mock.extraDisabled = false;
  mock.targetKind = "all_users";
  mock.scheduleActive = true;
  mock.scheduleAmount = undefined;
  mock.scheduleWhole = 20;
  mock.scheduleTiming = undefined;
  mock.capable = false;
  mock.overviewFailure = true;
  mock.search = {};
});

it("opens a linked credit subsection and writes its tab on navigation", async () => {
  mock.search = { tab: "schedules" };
  render(<AdminCreditsPage />);
  expect(screen.getByRole("tab", { name: "Schedules" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await userEvent.click(screen.getByRole("tab", { name: "Free allowances" }));
  expect(mock.navigate).toHaveBeenLastCalledWith({
    to: "/admin/credits",
    search: { tab: "allowances" },
    replace: true,
  });
  expect(screen.getByRole("tab", { name: "Free allowances" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
});
it("reviews allowance disabling and sends only status after confirmation", async () => {
  const user = userEvent.setup();
  render(<AdminCreditsPage />);
  await user.click(screen.getByRole("tab", { name: "Free allowances" }));
  await user.click(screen.getAllByRole("button", { name: "Disable" })[0]!);
  expect(mock.updateAllowance).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  expect(mock.updateAllowance).not.toHaveBeenCalled();
  await user.click(screen.getAllByRole("button", { name: "Disable" })[0]!);
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() =>
    expect(mock.updateAllowance).toHaveBeenCalledWith({
      id: "allowance-a",
      body: { is_active: false },
    }),
  );
});
it("blocks a reviewed schedule status change after an observed concurrent change", async () => {
  const user = userEvent.setup();
  const view = render(<AdminCreditsPage />);
  await user.click(screen.getByRole("tab", { name: "Schedules" }));
  await user.click(screen.getByRole("switch", { name: "Pause schedule" }));
  expect(mock.updateSchedule).not.toHaveBeenCalled();
  mock.scheduleActive = false;
  view.rerender(<AdminCreditsPage />);
  expect(
    screen.getByRole("button", { name: "Confirm changes" }),
  ).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Confirm changes" }));
  expect(mock.updateSchedule).not.toHaveBeenCalled();
});

it.each([
  ["org_members", "3 organizations · members"],
  ["groups", "2 groups · members"],
])("shows %s allowance recipients", async (kind, label) => {
  mock.targetKind = kind;
  render(<AdminCreditsPage />);
  await userEvent.click(screen.getByRole("tab", { name: "Free allowances" }));
  expect(screen.getAllByText(label)).toHaveLength(2);
});

it.each([false, true])(
  "editing preserves removed units unless explicitly re-added (%s)",
  async (reAdd) => {
    mock.extraDisabled = true;
    const user = userEvent.setup();
    render(<AdminCreditsPage />);
    await user.click(screen.getByRole("tab", { name: "Free allowances" }));
    await user.click(
      screen.getAllByRole("button", { name: "Edit test allowance" })[0]!,
    );
    expect(screen.getAllByRole("combobox", { name: "Unit" })).toHaveLength(1);
    expect(
      screen.getByText(/Disabled units stay disabled/),
    ).toBeInTheDocument();
    fireEvent.change(
      screen.getByRole("spinbutton", { name: "Free quantity" }),
      { target: { value: "15" } },
    );
    if (reAdd)
      await user.click(screen.getByRole("button", { name: "Add unit" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    // Only an explicitly re-added unit appears as a disabled -> active change.
    expect(
      screen.queryByText("images", { selector: "p.font-medium" }) !== null,
    ).toBe(reAdd);
    await user.click(screen.getByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(mock.replaceAllowance).toHaveBeenCalledOnce());
    expect(mock.replaceAllowance.mock.calls[0]![0].body.units).toEqual([
      { metric: "requests", quantity: 15, recurrence: "monthly" },
      ...(reAdd
        ? [{ metric: "images", quantity: 1000, recurrence: "monthly" }]
        : []),
    ]);
  },
);

it("editing a fully disabled bundle loads all units and reviews their re-enablement", async () => {
  mock.allowanceActive = false;
  mock.extraDisabled = true;
  const user = userEvent.setup();
  render(<AdminCreditsPage />);
  await user.click(screen.getByRole("tab", { name: "Free allowances" }));
  await user.click(
    screen.getAllByRole("button", { name: "Edit test allowance" })[0]!,
  );
  expect(screen.getAllByRole("combobox", { name: "Unit" })).toHaveLength(2);
  expect(
    screen.getByText(/Saving re-enables the listed units/),
  ).toBeInTheDocument();
  fireEvent.change(
    screen.getAllByRole("spinbutton", { name: "Free quantity" })[0]!,
    {
      target: { value: "15" },
    },
  );
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(
    screen.getByText("requests", { selector: "p.font-medium" }),
  ).toBeInTheDocument();
  expect(
    screen.getByText("images", { selector: "p.font-medium" }),
  ).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() => expect(mock.replaceAllowance).toHaveBeenCalledOnce());
  expect(mock.replaceAllowance.mock.calls[0]![0].body.units).toEqual([
    { metric: "requests", quantity: 15, recurrence: "monthly" },
    { metric: "images", quantity: 20, recurrence: "daily" },
  ]);
});

it.each([undefined, "20"])(
  "edits a whole legacy schedule via amount_credits with exact read %s and missing capability",
  async (amount) => {
    mock.scheduleAmount = amount;
    mock.search = { tab: "schedules" };
    const user = userEvent.setup();
    render(<AdminCreditsPage />);
    await user.click(screen.getByRole("button", { name: "Edit schedule" }));
    const input = screen.getByLabelText("Credits per recipient");
    expect(input).toHaveValue(20);
    expect(screen.getByRole("button", { name: "Save changes" })).toBeDisabled();
    fireEvent.change(input, { target: { value: "21" } });
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await user.click(screen.getByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(mock.updateSchedule).toHaveBeenCalledOnce());
    expect(mock.updateSchedule.mock.calls[0]![0]).toEqual({
      id: "schedule-a",
      body: { amount_credits: 21 },
    });
  },
);
it.each(["calendar", "recipient"] as const)(
  "edits an existing %s schedule without sending immutable timing or recurrence",
  async (timing) => {
    mock.scheduleTiming = timing;
    mock.search = { tab: "schedules" };
    const user = userEvent.setup();
    render(<AdminCreditsPage />);
    await user.click(screen.getByRole("button", { name: "Edit schedule" }));
    fireEvent.change(screen.getByLabelText("Credits per recipient"), {
      target: { value: "21" },
    });
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await user.click(screen.getByRole("button", { name: "Confirm changes" }));
    await waitFor(() => expect(mock.updateSchedule).toHaveBeenCalledOnce());
    expect(mock.updateSchedule.mock.calls[0]![0]).toEqual({
      id: "schedule-a",
      body: { amount_credits: 21 },
    });
  },
);
it("retains fractional schedule state during capability failure and permits reviewed sparse notes", async () => {
  mock.scheduleAmount = "0.3";
  mock.scheduleWhole = 0;
  mock.search = { tab: "schedules" };
  const user = userEvent.setup();
  render(<AdminCreditsPage />);
  await user.click(screen.getByRole("button", { name: "Edit schedule" }));
  expect(screen.getByLabelText("Credits per recipient")).toHaveValue("0.3");
  expect(screen.getByLabelText("Credits per recipient")).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Reason / note"), {
    target: { value: "Updated note" },
  });
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() => expect(mock.updateSchedule).toHaveBeenCalledOnce());
  expect(mock.updateSchedule.mock.calls[0]![0]).toEqual({
    id: "schedule-a",
    body: { reason: "Updated note" },
  });
});
it("shows one exact summary headline with closed balance details and identifies a failed refresh", () => {
  mock.capable = true;
  mock.overviewFailure = true;
  render(<AdminCreditsPage />);
  expect(screen.getByText(/123.000000000001/)).toBeInTheDocument();
  const details = screen.getByText("Balance details").closest("details");
  expect(details).not.toHaveAttribute("open");
  expect(screen.getByText(/stale/i)).toBeInTheDocument();
});

it("removes an unavailable offer tab from a saved address", async () => {
  mock.search = { tab: "offers" };
  render(<AdminCreditsPage />);
  await waitFor(() => expect(mock.search.tab).toBe("grants"));
  expect(screen.queryByRole("tab", { name: "Offers" })).toBeNull();
});

it.each([[true, false], [false, true], [true, true]])("shows offers only for an admin with the gate on (%s, %s)", (admin, enabled) => {
  mock.admin = admin;
  mock.offers = enabled;
  render(<AdminCreditsPage />);
  expect(Boolean(screen.queryByRole("tab", { name: "Offers" }))).toBe(admin && enabled);
});
