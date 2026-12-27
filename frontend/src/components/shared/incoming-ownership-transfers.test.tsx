import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { IncomingOwnershipTransfers } from "./incoming-ownership-transfers";

const incoming = vi.hoisted(() => vi.fn());
const accept = vi.hoisted(() => vi.fn());
const close = vi.hoisted(() => vi.fn());
const fetchNextPage = vi.hoisted(() => vi.fn());
vi.mock("@/hooks/use-ownership-transfers", () => ({
  useCloseTransfer: (action: string) => ({
    mutate: (id: string) => close(action, id),
    reset: vi.fn(),
  }),
  useOutgoingTransfers: () => ({
    hasNextPage: true,
    fetchNextPage,
    data: [{
      invitation_id: "sent-id", resource_kind: "service", resource_id: "catalog-id",
      resource_name: "Calendar", previous_owner_user_id: "person",
      new_owner_user_id: "recipient-id", expires_at: "2030-06-01T00:00:00Z",
    }],
  }),
  useIncomingTransfers: () => ({
    data: incoming() ?? [{
      invitation_id: "invitation", resource_kind: "connection", resource_id: "source",
      resource_name: "orders-app", previous_owner_user_id: "person",
      sender_display_name: "Test Sender", sender_email: "sender@example.test",
      new_owner_user_id: "organization", routes_to_retire: 0,
    }],
  }),
  useAcceptTransfer: () => ({ mutate: accept, isPending: false }),
}));

it("labels the sender instruction and timing before accepting an automation", async () => {
  incoming.mockReturnValue([{
    invitation_id: "offer", resource_kind: "automation", resource_name: "Daily summary",
    resource_id: "source", previous_owner_user_id: "giver", new_owner_user_id: "recipient",
    automation: {
      instruction: "<strong>Summarize</strong>", schedule: { kind: "cron", expression: "0 8 * * *", timezone: "Asia/Singapore" },
      verification: { mode: "schedule" }, occurrences: 4, overlap: "skip", nyxbot: true,
    },
  }]);
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("Instruction written by the sender")).toBeVisible();
  expect(screen.getByText("<strong>Summarize</strong>")).toBeVisible();
  expect(screen.getByText(/Asia\/Singapore/)).toBeVisible();
  expect(screen.getByText(/Arrives paused/)).toBeVisible();
  await userEvent.setup().click(screen.getByRole("button", { name: "Accept transfer" }));
  expect(accept).toHaveBeenCalledWith("offer");
  incoming.mockReset();
});

it("keeps per-run webhook threads when confirmation resets", () => {
  incoming.mockReturnValue([{
    invitation_id: "isolated", resource_kind: "automation", resource_name: "Events",
    resource_id: "source", previous_owner_user_id: "giver", new_owner_user_id: "recipient",
    automation: {
      instruction: "Review events", webhook: true, verification: { mode: "token", location: "bearer" },
      thread_policy: "new", confirmation_policy: "destructive", nyxbot: true,
      reset_policies: ["confirmation_policy"],
    },
  }]);
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("New thread each run")).toBeVisible();
  expect(screen.getByText(/Webhook confirmations reset/)).toBeVisible();
  expect(screen.queryByText(/Webhook thread reset/)).toBeNull();
  expect(screen.queryByText("One thread for this automation")).toBeNull();
  incoming.mockReset();
});

it("identifies both webhook policies cleared on acceptance", () => {
  incoming.mockReturnValue([{
    invitation_id: "webhook", resource_kind: "automation", resource_name: "Updates",
    resource_id: "source", previous_owner_user_id: "giver", new_owner_user_id: "recipient",
    automation: {
      instruction: "Review updates", webhook: true, verification: { mode: "token", location: "bearer" },
      thread_policy: "home", confirmation_policy: "destructive", nyxbot: true,
      reset_policies: ["thread_policy", "confirmation_policy"],
    },
  }]);
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText(/Webhook thread reset from Home/)).toBeVisible();
  expect(screen.getByText(/Webhook confirmations reset/)).toBeVisible();
  expect(screen.getByText(/choose again in the automation/)).toBeVisible();
  expect(screen.queryByText("Only destructive actions")).toBeNull();
  expect(screen.queryByText("Home thread")).toBeNull();
  incoming.mockReset();
});

it("shows sender contact and provider access risk before acceptance", () => {
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("Test Sender")).toBeVisible();
  expect(screen.getByText("sender@example.test")).toBeVisible();
  const warning = screen.getByRole("note");
  expect(warning).toHaveTextContent("The sender can still see and use this credential at the provider");
  expect(warning).toHaveTextContent("Rotate the credential at the provider after accepting");
  expect(warning.compareDocumentPosition(screen.getByRole("button", { name: "Accept transfer" })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it.each([
  ["Decline", "Confirm decline", "decline", "invitation"],
  ["Withdraw", "Confirm withdrawal", "withdraw", "sent-id"],
])("confirms %s only for the selected offer", async (label, confirm, action, id) => {
  close.mockClear();
  const user = userEvent.setup();
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByRole("heading", { name: "Sent" })).toBeVisible();
  expect(screen.getByText("Calendar")).toBeVisible();
  expect(screen.getByText("To recipient-id")).toBeVisible();
  await user.click(screen.getByRole("button", { name: label }));
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  expect(close).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: label }));
  await user.click(screen.getByRole("button", { name: confirm }));
  expect(close).toHaveBeenCalledExactlyOnceWith(action, id);
});

it("requests the next page of sent offers", async () => {
  render(<IncomingOwnershipTransfers />);
  await userEvent.setup().click(screen.getByRole("button", { name: "Show more" }));
  expect(fetchNextPage).toHaveBeenCalledTimes(1);
});

it("identifies the incoming connection and accepts its invitation", async () => {
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("orders-app")).toBeVisible();
  expect(screen.getByText(/Connection · source/)).toBeVisible();
  expect(screen.getByText(/sender’s app credential/)).toBeVisible();
  await userEvent.setup().click(screen.getByRole("button", { name: "Accept transfer" }));
  expect(accept).toHaveBeenCalledWith("invitation");
});
