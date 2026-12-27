import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { FormerMembers, HandoverDialog } from "./handover-dialog";
import { HandoverHistory } from "./handover-history";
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
const credentials = [
  { slot: "channel_bot:b", kind: "channel_bot", name: "Team", parents: [], selected: true, blockers: [] },
  { slot: "connection:a", kind: "connection", name: "Reports", parents: [], selected: true, blockers: [] },
];
const transfer = {
  resource_kind: "handover", resource_name: "Handover", resource_id: "p", handover_summary: { counts: { specialist: 1, automation: 1 }, has_required_actions: true },
  previous_owner_user_id: "person", new_owner_user_id: "other",
  expires_at: "2030-06-01T00:00:00Z", invitation_id: "one",
};

const confirm = vi.fn();
const closeOffer = vi.fn();
vi.mock("@/hooks/use-handovers", () => ({
  useFormerMembers: () => ({ data: [{ id: "person", name: "Lee" }] }),
  useHandoverReceipts: () => ({ data: [] }),
  useTakeoverHistory: () => ({ data: [{
    organization: "Studio", admin: "Taylor", recipient: "Lee", outcome: "accepted",
    at: "2026-12-18T10:00:00Z", counts: { specialist: 3 },
  }] }),
  useReconnect: (invitation: string) => ({
    review: { data: {
      guest_policy_blocked: invitation === "restricted",
      slug: "calendar", owner: "recipient", version: "hosted",
      grants: [{ specialist: "s", guest_level: "read", operations: { operations: [{ rule: { method: "GET", path_template: "/events" } }] }, guest_operations: null }],
      automations: ["t"], dropped: ["removed"], choices: [{ id: "mine", version: "selected", key_label: "Team key", endpoint_label: "Work calendar", existing: [{ specialist: "s", broader: true }] }],
    } },
    confirm: { mutate: confirm },
  }),
  useHandoverDetail: () => ({ data: detail() ?? manifest }),
  useHandoverDialog: () => ({
    former: {},
    recipients: { data: [{ id: "other", name: "Taylor" }] },
    inventory: { data: [{ kind: "specialist", id: "s", name: "Research" }] },
    preview: { mutate: preview, reset: vi.fn() },
    offer: { mutate: send, reset: vi.fn() },
  }),
}));

it("reviews exact restrictions before either connection action and shows live status", async () => {
  const user = userEvent.setup();
  const receipt = { invitation_id: "one", items: [], checklist: [
    { ...checklist[0]!, resolved: false },
    { slot: "automation:t", action: "choose_agent", slug: null, affected: [], resolved: false, href: "/assistant/automations?setup=t" },
    { slot: "channel_bot:b", action: "verify_bot", slug: null, affected: [], resolved: true },
  ] };
  render(<AcceptedHandover receipt={receipt} />);
  expect(screen.getByText("Resolved")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open" })).toHaveAttribute("href", "/assistant/automations?setup=t");
  await user.click(screen.getByRole("button", { name: "Connect" }));
  expect(screen.getByText("GET /events")).toBeVisible();
  expect(screen.getByText(/Guest access.*Read/)).toBeVisible();
  expect(confirm).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Confirm and connect" }));
  expect(confirm).toHaveBeenCalledWith({ version: "hosted" });
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  await user.click(screen.getByRole("button", { name: "Use existing" }));
  expect(screen.getByText("Team key")).toBeVisible();
  expect(screen.getByText("Work calendar")).toBeVisible();
  expect(screen.getByText(/Existing access may be broader/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: /Confirm connection/ }));
  expect(confirm).toHaveBeenCalledWith({ connection_id: "mine", version: "selected" });
});
it("explains why guest restrictions block both reconnect actions", async () => {
  const user = userEvent.setup();
  const receipt = { invitation_id: "restricted", items: [], checklist: [{ ...checklist[0]!, resolved: false }] };
  render(<AcceptedHandover receipt={receipt} />);
  await user.click(screen.getByRole("button", { name: "Connect" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Restoring guest restrictions requires organization specialist channel access.");
  expect(screen.getByRole("button", { name: "Confirm and connect" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  await user.click(screen.getByRole("button", { name: "Use existing" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Restoring guest restrictions requires organization specialist channel access.");
  expect(screen.getByRole("button", { name: /Confirm connection/ })).toBeDisabled();
});

vi.mock("@/hooks/use-ownership-transfers", () => ({
  useIncomingTransfers: () => ({ data: [transfer] }),
  useOutgoingTransfers: () => ({ data: [transfer] }),
  useCloseTransfer: () => ({ reset: vi.fn(), mutate: closeOffer }),
  useAcceptTransfer: () => ({ mutate: accept }),
}));

it("opens a takeover from Former members with a current member picker and mandatory memory", async () => {
  const user = userEvent.setup();
  preview.mockImplementationOnce((_, options) => options.onSuccess({ ...manifest, items: [...manifest.items, ...credentials] }));
  render(<FormerMembers org="org" />);
  expect(screen.getByRole("heading", { name: "Former members" })).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Hand over their automations" }));
  expect(screen.getByText(/All memory notes move/)).toBeVisible();
  expect(screen.getByText(/Eligible app and bot credentials move/)).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  await user.click(screen.getByRole("checkbox", { name: "Research" }));
  expect(screen.queryByLabelText("Include specialist memory notes")).toBeNull();
  await user.click(screen.getByRole("combobox"));
  await user.click(await screen.findByRole("option", { name: /Taylor/ }));
  await user.click(screen.getByRole("button", { name: "Review handover" }));
  expect(preview.mock.lastCall?.[0]).toMatchObject({ specialists: { s: true }, new_owner_user_id: "other" });
  expect(await screen.findByRole("checkbox", { name: /Reports/ })).toBeEnabled();
  await user.click(screen.getByRole("checkbox", { name: /Team/ }));
  expect(preview.mock.lastCall?.[0]).toMatchObject({ exclude: ["channel_bot:b"] });
});

it("shows the former member a counts-only record without decision controls", async () => {
  const user = userEvent.setup();
  render(<HandoverHistory />);
  await user.click(screen.getByText("Administrative handover history"));
  expect(screen.getByText("Studio")).toBeVisible();
  expect(screen.getByText("Specialist × 3")).toBeVisible();
  expect(screen.queryByRole("button")).toBeNull();
});

it.each(credentials)("identifies the initiating admin and warns about the former owner's access to a $kind", async (item) => {
  const user = userEvent.setup();
  const row: typeof transfer & { takeover_admin?: string } = transfer;
  row.takeover_admin = "Taylor";
  detail.mockReturnValue({ ...manifest, items: [item], checklist: [] });
  try {
    render(<IncomingOwnershipTransfers />);
    expect(screen.getByText("Administrative takeover from a former member, initiated by Taylor.")).toBeVisible();
    await user.click(screen.getAllByText("Review handover")[0]!);
    const note = await screen.findByRole("note");
    expect(note).toHaveTextContent("The former owner may still have access");
    expect(note).toHaveTextContent("Rotate each credential at the provider after accepting, before using it.");
    expect(screen.getByText("Administrative takeover")).toBeVisible();
    expect(screen.getByText(item.name)).toBeVisible();
  } finally {
    delete row.takeover_admin;
    detail.mockReset();
  }
});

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

it("opens and withdraws the initiating admin's takeover from Sent", async () => {
  const user = userEvent.setup();
  const row: typeof transfer & { takeover_org_id?: string } = transfer;
  row.takeover_org_id = "studio";
  try {
    render(<IncomingOwnershipTransfers />);
    expect(screen.getByText("Organization studio · Former member person")).toBeVisible();
    expect(screen.getByText("one")).toBeVisible();
    const review = screen.getAllByText("Review handover")[1]!;
    await user.click(review);
    expect(await within(review.parentElement!).findByText("Research")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Withdraw" }));
    await user.click(screen.getByRole("button", { name: "Confirm withdrawal" }));
    expect(closeOffer).toHaveBeenCalledWith("one", expect.anything());
  } finally {
    delete row.takeover_org_id;
  }
});

it("shows ineligible assignments and links personal OAuth bot setup to Channel bots", () => {
  render(<>
    <ManifestView takeover manifest={{ ...manifest, items: [{
      ...credentials[0]!, kind: "channel_bot", selected: false, blockers: ["This bot cannot move because its channel assignment is incomplete."],
    }] }} />
    <AcceptedHandover receipt={{ invitation_id: "one", items: [], checklist: [{
      slot: "channel_bot:opaque", action: "connect_bot", slug: null, affected: [], resolved: false, href: "/channel-bots",
    }] }} />
  </>);
  expect(screen.getByText(/channel assignment is incomplete/)).toBeVisible();
  expect(screen.getByText(/Connect a new bot with your own account/)).toBeVisible();
  expect(screen.getByRole("link", { name: "Open" })).toHaveAttribute("href", "/channel-bots");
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
