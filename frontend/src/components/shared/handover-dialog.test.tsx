import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { HandoverDialog } from "./handover-dialog";
import { IncomingOwnershipTransfers } from "./incoming-ownership-transfers";
import { AcceptedHandover, ManifestView } from "./handover-manifest";

const { detail, send, preview, accept } = vi.hoisted(() => ({ detail: vi.fn(), send: vi.fn(), preview: vi.fn(), accept: vi.fn() }));
const checklist = [{
  slot: "connection:c", slug: "calendar", action: "reconnect",
  affected: ["specialist:s", "automation:t"],
}];
const manifest = {
  preview_id: "p", version: "reviewed", blockers: [], blocked: false, checklist,
  items: [
    { slot: "specialist:s", kind: "specialist", name: "Research", parents: [], selected: true, blockers: [] },
    { slot: "automation:t", kind: "automation", name: "Monday", parents: ["specialist:s"], selected: true, blockers: [] },
  ],
};
const transfer = {
  resource_kind: "handover", resource_name: "Handover", resource_id: "p", handover_summary: { counts: { specialist: 1, automation: 1 }, has_required_actions: true },
  previous_owner_user_id: "person", new_owner_user_id: "other",
  expires_at: "2030-06-01T00:00:00Z", invitation_id: "one",
};

vi.mock("@/hooks/use-handovers", () => ({
  useHandoverDetail: () => ({ data: detail() ?? manifest }),
  useHandoverDialog: () => ({
    inventory: { data: [{ kind: "specialist", id: "s", name: "Research" }] },
    preview: { mutate: preview, reset: vi.fn() },
    offer: { mutate: send, reset: vi.fn() },
  }),
}));
vi.mock("@/hooks/use-ownership-transfers", () => ({
  useIncomingTransfers: () => ({ data: [transfer] }),
  useOutgoingTransfers: () => ({ data: [transfer] }),
  useCloseTransfer: () => ({ reset: vi.fn() }),
  useAcceptTransfer: () => ({ mutate: accept }),
}));

it("reviews memory and deselected dependencies before sending the exact revision", async () => {
  const user = userEvent.setup();
  preview.mockImplementation((input, options) => options.onSuccess({
    ...manifest, version: input.exclude.length ? "second" : "first",
    items: manifest.items.map((item) => ({ ...item, selected: !input.exclude.includes(item.slot) })),
  }));
  render(<HandoverDialog specialist="s" onClose={vi.fn()} />);
  await user.type(screen.getByRole("textbox"), "destination");
  await user.click(screen.getByLabelText("Include specialist memory notes"));
  await user.click(screen.getByRole("button", { name: "Review handover" }));
  await user.click(await screen.findByRole("checkbox", { name: /Monday/ }));
  expect(preview.mock.lastCall?.[0]).toMatchObject({ specialists: { s: false }, exclude: ["automation:t"] });
  expect(screen.getByText(/stays with the sender/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Send handover" }));
  expect(send.mock.lastCall?.[0]).toMatchObject({ preview_id: "p", expected_version: "second" });
});

it("shows one expandable offer and one decision per direction", async () => {
  const user = userEvent.setup();
  render(<IncomingOwnershipTransfers />);
  expect(screen.queryByText("Research")).toBeNull();
  expect(screen.queryByRole("button", { name: "Accept transfer" })).toBeNull();
  expect(screen.getAllByText(/Setup required/)).toHaveLength(2);
  const reviews = screen.getAllByText("Review handover");
  expect(reviews).toHaveLength(2);
  for (const review of reviews) {
    await user.click(review);
    expect(await within(review.parentElement!).findByText("Research")).toBeVisible();
  }
  expect(screen.getByRole("button", { name: "Withdraw" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Decline" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "Accept transfer" }));
  expect(accept).toHaveBeenCalledWith("one");
});

it("shows one capacity notice and keeps busy items reviewable with acceptance disabled", async () => {
  const user = userEvent.setup();
  const capacity = "The destination has reached its specialist limit";
  const busy = "Automation work is still pending. Wait for it to finish and retry.";
  detail.mockReturnValue({
    ...manifest, blocked: true, blockers: [capacity],
    items: manifest.items.map((item) => item.kind === "automation" ? { ...item, blockers: [busy] } : item),
  });
  render(<IncomingOwnershipTransfers />);
  await user.click(screen.getAllByText("Review handover")[0]!);
  expect(await screen.findByText(busy)).toBeVisible();
  expect(screen.getAllByText(capacity)).toHaveLength(1);
  expect(screen.getByText("Monday")).toBeVisible();
  expect(screen.getByRole("button", { name: "Accept transfer" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Decline" })).toBeEnabled();
  detail.mockReset();
});

it("distinguishes a disconnected bot from an excluded NyxBot automation", () => {
  render(<ManifestView manifest={{ ...manifest, items: [
    { slot: "channel_bot:b", kind: "channel_bot", name: "Team", selected: false, blockers: [], parents: [] },
    { slot: "automation:a", kind: "automation", name: "Morning", selected: false, blockers: [], parents: [] },
  ], checklist: [] }} />);
  expect(screen.getByText(/disconnected from the specialist/)).toBeVisible();
  expect(screen.queryByText(/needs another agent/)).toBeNull();
});

it("groups the receipt by original slug with affected destinations and no setup action", () => {
  render(<AcceptedHandover receipt={{ invitation_id: "one", checklist, items: [
    { slot: "specialist:s", destination_id: "agent-id", kind: "specialist" },
    { slot: "automation:t", destination_id: "schedule-id", kind: "automation" },
  ] }} />);
  expect(screen.getAllByText("calendar")).toHaveLength(1);
  expect(screen.getByText(/Specialist · agent-id, Automation · schedule-id/)).toBeVisible();
  expect(screen.queryByRole("button")).toBeNull();
});
