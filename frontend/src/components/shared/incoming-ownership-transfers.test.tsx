import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { IncomingOwnershipTransfers } from "./incoming-ownership-transfers";

const accept = vi.hoisted(() => vi.fn());
vi.mock("@/hooks/use-ownership-transfers", () => ({
  useIncomingTransfers: () => ({
    data: [{
      invitation_id: "invitation", resource_kind: "connection", resource_id: "source",
      resource_name: "orders-app", previous_owner_user_id: "person",
      sender_display_name: "Test Sender", sender_email: "sender@example.test",
      new_owner_user_id: "organization", routes_to_retire: 0,
    }],
  }),
  useAcceptTransfer: () => ({ mutate: accept, isPending: false }),
}));

it("shows sender contact and provider access risk before acceptance", () => {
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("Test Sender")).toBeVisible();
  expect(screen.getByText("sender@example.test")).toBeVisible();
  const warning = screen.getByRole("note");
  expect(warning).toHaveTextContent("The sender can still see and use this credential at the provider");
  expect(warning).toHaveTextContent("Rotate the credential at the provider after accepting");
  expect(warning.compareDocumentPosition(screen.getByRole("button")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("identifies the incoming connection and accepts its invitation", async () => {
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("orders-app")).toBeVisible();
  expect(screen.getByText(/Connection · source/)).toBeVisible();
  expect(screen.getByText(/sender’s app credential/)).toBeVisible();
  await userEvent.setup().click(screen.getByRole("button", { name: "Accept transfer" }));
  expect(accept).toHaveBeenCalledWith("invitation");
});
