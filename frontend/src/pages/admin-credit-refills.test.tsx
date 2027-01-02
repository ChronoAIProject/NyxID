import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { refill, schedule } from "@/test/credit-refills";
import { AdminCreditsPage } from "./admin-credits";
import { AdminUserDetailPage } from "./admin-user-detail";

const mock = vi.hoisted(() => ({
  role: "admin",
  account: {
    id: crypto.randomUUID(),
    slug: null as string | null,
    is_active: true,
    display_name: "Account",
    created_at: new Date().toISOString(),
  },
  get: vi.fn(),
  post: vi.fn(),
}));
vi.mock("@tanstack/react-router", async (original) => ({
  ...(await original<typeof import("@tanstack/react-router")>()),
  useSearch: () => ({ tab: "schedules" }),
  useParams: () => ({ userId: mock.account.id }),
  useNavigate: () => vi.fn(),
}));
vi.mock("@/components/layout/dashboard-layout", () => ({
  useBreadcrumbLabel: vi.fn(),
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (s: unknown) => unknown) =>
    select({
      user: {
        id: refill.created_by,
        role: mock.role,
        capabilities: { manage_credit_grants: true },
      },
      isLoading: false,
    }),
}));
vi.mock("@/lib/api-client", async () => ({
  api: { get: mock.get, post: mock.post },
  apiClient: async () => ({}),
  ApiError: (await import("@/lib/api-error")).ApiError,
}));

function open(Page: typeof AdminCreditsPage, offers: unknown) {
  mock.get.mockImplementation(async (url: string) => {
    if (url === "/billing/offers") {
      if (offers instanceof Error) throw offers;
      return offers;
    }
    if (url === "/admin/credits/refills") return { items: [], next: null };
    if (url === "/admin/credits/schedules")
      return {
        schedules: [
          schedule,
          { ...schedule, id: crypto.randomUUID(), is_active: false },
        ],
      };
    if (url === `/admin/users/${mock.account.id}`) return mock.account;
    if (url.startsWith("/admin/users?")) return { users: [mock.account] };
    if (url === "/services") return { services: [] };
    return {};
  });
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={client}>
      <Page />
    </QueryClientProvider>,
  );
  return client;
}

const enabled = { enabled: true, refills: true, items: [] };
beforeEach(() => {
  vi.resetAllMocks();
  mock.role = "admin";
  mock.account.slug = null;
  mock.post.mockResolvedValue(refill);
});

it.each([
  ["admin", { ...enabled, enabled: false }],
  ["admin", { ...enabled, refills: false }],
  [
    "admin",
    new ApiError(404, { error: "not_found", error_code: 1003, message: "" }),
  ],
  ["admin", { enabled: true, items: [] }],
  ["operator", enabled],
  ["user", enabled],
] as const)(
  "hides all refill controls for %s with %j",
  async (role, offers) => {
    mock.role = role;
    const client = open(AdminCreditsPage, offers);
    await screen.findByText("Active");
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(screen.queryByText("Refills")).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Schedule actions" }),
    ).toBeNull();
    expect(mock.get.mock.calls.some(([url]) => url.includes("refill"))).toBe(
      false,
    );
  },
);

it("offers refills only on the active schedule", async () => {
  const user = userEvent.setup();
  open(AdminCreditsPage, enabled);
  await screen.findByText("No refills yet.");
  await user.click(screen.getByRole("button", { name: "Schedule actions" }));
  await user.click(await screen.findByRole("menuitem", { name: "Refill" }));
  expect(
    await screen.findByRole("combobox", { name: "Schedule" }),
  ).toHaveTextContent(schedule.id.slice(0, 8));
});

it.each([null, "organization"])(
  "prefills the account with slug %s but leaves the schedule for the administrator",
  async (slug) => {
    const user = userEvent.setup();
    mock.account.slug = slug;
    open(AdminUserDetailPage, enabled);
    await user.click(
      await screen.findByRole("button", { name: "Refill credits" }),
    );
    const dialog = within(screen.getByRole("dialog"));
    expect(
      dialog.getByRole("combobox", { name: "Recipients" }),
    ).toHaveTextContent(slug ? "Organization members" : "Selected people");
    expect(
      await dialog.findByRole("checkbox", { name: /Account/ }),
    ).toBeChecked();
    expect(dialog.getByRole("button", { name: "Preview" })).toBeDisabled();
    await user.click(dialog.getByRole("combobox", { name: "Schedule" }));
    await user.click(await screen.findByRole("option"));
    const preview = dialog.getByRole("button", { name: "Preview" });
    await waitFor(() => expect(preview).toBeEnabled());
    await user.click(preview);
    await waitFor(() =>
      expect(mock.post).toHaveBeenCalledWith(
        "/admin/credits/refills",
        expect.objectContaining({
          schedule_id: schedule.id,
          target_kind: slug ? "org_members" : "selected_users",
          target_org_ids: slug ? [mock.account.id] : [],
          target_user_ids: slug ? [] : [mock.account.id],
          target_group_ids: [],
        }),
      ),
    );
  },
);

it.each(["operator", "user", "admin"])(
  "hides account refills for %s without access",
  async (role) => {
    mock.role = role;
    const client = open(AdminUserDetailPage, {
      ...enabled,
      refills: role !== "admin",
    });
    await screen.findByText("User Information");
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(screen.queryByRole("button", { name: "Refill credits" })).toBeNull();
    expect(mock.get.mock.calls.some(([url]) => url.includes("refill"))).toBe(
      false,
    );
  },
);
