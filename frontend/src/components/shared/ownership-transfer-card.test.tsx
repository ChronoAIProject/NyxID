import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { OwnershipTransferCard } from "./ownership-transfer-card";

const mock = vi.hoisted(() => ({
  user: { id: "admin", is_admin: true, role: "admin" },
  dialog: vi.fn(),
  allowed: true,
  offers: vi.fn(),
  withdraw: vi.fn(),
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (selector: (state: { user: typeof mock.user }) => unknown) =>
    selector({ user: mock.user }),
}));
vi.mock("@/hooks/use-ownership-transfers", () => ({
  useOutgoingTransfers: () => ({ data: mock.offers() }),
  useCloseTransfer: () => ({ mutate: mock.withdraw, reset: vi.fn() }),
  useOwnershipTransferAuthorization: () => ({
    data: { can_transfer: mock.allowed },
  }),
}));
vi.mock("./ownership-transfer-dialog", () => ({
  OwnershipTransferDialog: (props: unknown) => {
    mock.dialog(props);
    return <div role="dialog">Review ownership transfer</div>;
  },
}));
const resource = {
  id: "service",
  name: "Service",
  owner_user_id: "org",
  slug: "service",
  platform: null,
};
beforeEach(() => {
  vi.clearAllMocks();
  mock.allowed = true;
  mock.offers.mockReturnValue([]);
  mock.user = { id: "admin", is_admin: true, role: "admin" };
});

it("shows only matching offers and allows withdrawal with creation disabled", async () => {
  mock.allowed = false;
  const offer = {
    invitation_id: "offer", resource_kind: "connection", resource_id: resource.id,
    resource_name: "orders", new_owner_user_id: "recipient", expires_at: "2030-06-01T00:00:00Z",
  };
  mock.offers.mockReturnValue([offer, { ...offer, resource_kind: "service" }, { ...offer, resource_id: "other" }]);
  const user = userEvent.setup();
  render(<OwnershipTransferCard kind="connection" resource={resource} />);
  expect(screen.queryByText("Transfer connection")).not.toBeInTheDocument();
  expect(screen.getByText("To recipient")).toBeVisible();
  expect(screen.getByText(/Expires/)).toHaveAttribute("datetime", offer.expires_at);
  await user.click(screen.getByRole("button", { name: "Withdraw" }));
  await user.click(screen.getByRole("button", { name: "Confirm withdrawal" }));
  expect(mock.withdraw).toHaveBeenCalledWith("offer", expect.anything());
});

it("offers the personal connection separately from its catalog definition", async () => {
  render(<OwnershipTransferCard kind="connection" resource={resource} />);
  expect(screen.getByText("Transfer connection")).toBeVisible();
  expect(screen.getByText(/app credential moves/)).toBeVisible();
  await userEvent.setup().click(screen.getByRole("button", { name: "Transfer connection" }));
  expect(mock.dialog).toHaveBeenCalledWith(expect.objectContaining({ kind: "connection", resource }));
});

it.each(["operator", "user"])(
  "hides the transfer card from %s accounts",
  (role) => {
    mock.user = { id: "user", is_admin: false, role };
    mock.allowed = false;
    render(<OwnershipTransferCard kind="service" resource={resource} />);
    expect(screen.queryByText("Ownership transfer")).not.toBeInTheDocument();
    expect(mock.dialog).not.toHaveBeenCalled();
  },
);

it("opens the review for the current resource and discards it on resource or identity changes", async () => {
  const user = userEvent.setup();
  const view = render(
    <OwnershipTransferCard kind="service" resource={resource} />,
  );
  await user.click(screen.getByRole("button", { name: "Transfer ownership" }));
  expect(mock.dialog).toHaveBeenLastCalledWith(
    expect.objectContaining({ kind: "service", resource }),
  );
  view.rerender(
    <OwnershipTransferCard
      kind="service"
      resource={{ ...resource, id: "another-service" }}
    />,
  );
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Transfer ownership" }));
  mock.user = { ...mock.user, id: "another-admin" };
  view.rerender(
    <OwnershipTransferCard
      kind="service"
      resource={{ ...resource, id: "another-service" }}
    />,
  );
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it.each(["owner", "org-admin"])(
  "shows the card to an authorized %s without a platform role",
  (id) => {
    mock.user = { id, is_admin: false, role: "user" };
    render(<OwnershipTransferCard kind="service" resource={resource} />);
    expect(
      screen.getByRole("button", { name: "Transfer ownership" }),
    ).toBeVisible();
  },
);
