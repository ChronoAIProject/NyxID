import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { OwnershipTransferDialog } from "./ownership-transfer-dialog";
import { IncomingOwnershipTransfers } from "./incoming-ownership-transfers";
import { ApiError } from "@/lib/api-client";

const mock = vi.hoisted(() => ({
  preview: vi.fn(),
  transfer: vi.fn(),
  close: vi.fn(),
  accept: vi.fn(),
  incoming: vi.fn(),
  result: vi.fn(),
}));
const destination = "52f82de8-217b-4666-9bfc-512e684f781d";
const resource = {
  id: "1e76817e-586e-46af-817f-df1ed1af29cd",
  name: "Team bot",
  owner_user_id: "previous-owner",
  platform: "telegram",
  slug: null,
};
const preview = {
  resource_kind: "channel_bot",
  resource_id: resource.id,
  name: resource.name,
  previous_owner_user_id: resource.owner_user_id,
  new_owner_user_id: destination,
  destination_name: "Operations",
  destination_type: "org",
  version: "a".repeat(64),
  routes_to_retire: 2,
  blockers: [],
  effects: ["Old routes will be retired."],
};

const specialist = {
  name: "research", description: "Research", model: "auto", model_fallback: true,
  memory_count: 3, include_memory: false, organization: true,
  bots: [{ id: "bot", label: "Channel", platform: "telegram", routes_to_retire: 2 }],
  skills: [{ name: "Notes", version: "1", visible: true }],
  grants: [{ id: "old", name: "drive", outcome: "map", targets: [{ id: "new", slug: "work-drive" }] }],
};

vi.mock("@/hooks/use-ownership-transfers", () => ({
  useOutgoingTransfers: () => ({ data: [] }),
  useCloseTransfer: () => ({ mutate: vi.fn() }),
  useIncomingTransfers: () => ({
    data: mock.incoming(),
  }),
  useAcceptTransfer: () => ({ mutate: mock.accept, isPending: false, data: mock.result() }),
  useOwnershipDestinations: () => ({
    data: {
      users: [
        {
          id: destination,
          display_name: "Operations",
          email: "ops@example.com",
          is_active: true,
        },
      ],
      total: 1,
    },
    isLoading: false,
  }),
  useOwnershipTransferPreview: () => ({
    mutateAsync: mock.preview,
    isPending: false,
  }),
  useOwnershipTransfer: () => ({
    mutateAsync: mock.transfer,
    isPending: false,
  }),
}));
beforeEach(() => {
  vi.clearAllMocks();
  mock.incoming.mockReturnValue([{ ...preview, resource_kind: "specialist", resource_name: "Research", invitation_id: "offer", sender_display_name: "Sender", sender_email: "sender@example.test", specialist }]);
  mock.preview.mockResolvedValue(preview);
  mock.transfer.mockResolvedValue({ transfer_id: "receipt" });
});

async function reviewTransfer() {
  const user = userEvent.setup();
  await user.click(screen.getByRole("combobox", { name: "Destination owner" }));
  await user.click(await screen.findByRole("option", { name: /Operations/ }));
  await user.click(screen.getByRole("button", { name: "Review transfer" }));
  await screen.findByText("Review ownership transfer");
  return user;
}

it("shows connection labels, dependent IDs and blockers before consent", async () => {
  mock.preview.mockResolvedValueOnce({
    ...preview,
    resource_kind: "connection",
    connection: {
      slug: "my-app", endpoint_label: "Orders", key_label: "Production",
      credential_class: "bot_token", specialists: [{ id: "specialist-id", expires_at: null }],
      model_routes: [{ id: "model-id", expires_at: null }],
      agent_consents: [{ id: "consent-id", expires_at: "2030-06-01T00:00:00Z" }],
      key_read_grants: [{ id: "read-id", expires_at: null }],
      execution_permissions: [{ id: "permission-id", expires_at: null }],
      agent_bindings: [{ id: "binding-id", expires_at: null }],
      triggers: [{ id: "trigger-id", expires_at: null }],
      api_keys: [{ id: "key-id", expires_at: null }],
    },
    blockers: ["A channel bot uses this credential"],
    effects: [],
  });
  render(<OwnershipTransferDialog kind="connection" resource={resource} onClose={mock.close} />);
  await reviewTransfer();
  for (const text of ["my-app", "Orders", "Production", "Bot token", "specialist-id", "binding-id", "trigger-id", "key-id", "model-id", "consent-id", "read-id", "permission-id"]) {
    expect(screen.getByText(text)).toBeInTheDocument();
  }
  expect(screen.getByText(/Other permissions tied to the original connection/)).toBeVisible();
  expect(screen.getByText(/^Expires /)).toHaveAttribute("datetime", "2030-06-01T00:00:00Z");
  expect(screen.getByRole("alert")).toHaveTextContent("A channel bot uses this credential");
  expect(screen.getByRole("button", { name: "Confirm transfer" })).toBeDisabled();
});

it("binds memory exclusion to the specialist preview and proposal", async () => {
  mock.preview.mockResolvedValueOnce({
    ...preview, resource_kind: "specialist",
    specialist: {
      ...specialist,
      model_fallback: undefined,
      skills: [{ name: "Notes", version: "1" }],
      grants: [{ id: "old", name: "drive", outcome: "recipient", targets: [] }],
    },
  });
  render(<OwnershipTransferDialog kind="specialist" resource={resource} onClose={mock.close} />);
  const memory = screen.getByRole("checkbox", { name: "Include specialist memory notes" });
  expect(memory).toBeChecked();
  fireEvent.click(memory);
  const user = await reviewTransfer();
  expect(mock.preview).toHaveBeenCalledWith({ new_owner_user_id: destination, include_memory: false });
  expect(screen.getByText("Memory notes excluded: 3")).toBeInTheDocument();
  expect(screen.getByText(/Sender verification and private routes reset/)).toBeInTheDocument();
  expect(screen.getByText(/drive · Reviewed by recipient/)).toBeInTheDocument();
  expect(screen.queryByText(/Notes .*Available|Notes .*Unavailable|default model will be used|work-drive/i)).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Confirm transfer" }));
  expect(mock.transfer).toHaveBeenCalledWith(expect.objectContaining({ include_memory: false, expected_version: preview.version }));
});

it("keeps an unavailable offer visible without blocking another transfer", () => {
  mock.incoming.mockReturnValue([
    { ...preview, resource_kind: "specialist", resource_name: "Research", invitation_id: "blocked", blockers: ["Specialist review is temporarily unavailable. Try again."] },
    { ...preview, resource_kind: "service", resource_name: "Calendar", invitation_id: "other" },
  ]);
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("Research")).toBeVisible();
  expect(screen.getByRole("alert")).toHaveTextContent(/temporarily unavailable/);
  const service = screen.getByText("Calendar").parentElement;
  if (!service) throw new Error("Missing service offer");
  expect(screen.getAllByRole("button", { name: "Accept transfer" })[0]).toBeDisabled();
  fireEvent.click(within(service).getByRole("button", { name: "Accept transfer" }));
  expect(mock.accept).toHaveBeenCalledWith("other");
});

it("keeps the paused channel warning visible after the last offer is accepted", () => {
  mock.incoming.mockReturnValue([]);
  mock.result.mockReturnValueOnce({ channels_paused: true });
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByRole("alert")).toHaveTextContent(/bots are paused/);
});

it("accepts the specialist with the recipient's chosen mapping", async () => {
  const user = userEvent.setup();
  render(<IncomingOwnershipTransfers />);
  expect(screen.getByText("Sender")).toBeVisible();
  expect(screen.getByText("sender@example.test")).toBeVisible();
  expect(screen.getByText(/default model will be used/)).toBeInTheDocument();
  await user.click(screen.getByRole("combobox", { name: "Destination connection" }));
  await user.click(await screen.findByRole("option", { name: /work-drive/ }));
  await user.click(screen.getByRole("button", { name: "Accept transfer" }));
  expect(mock.accept).toHaveBeenCalledWith({ id: "offer", grant_mappings: { old: "new" } });
});

it("previews before writing and submits the reviewed destination and version", async () => {
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
    />,
  );
  const user = await reviewTransfer();
  expect(mock.preview).toHaveBeenCalledWith(destination);
  expect(mock.transfer).not.toHaveBeenCalled();
  expect(
    screen.getByText("2 routes will be permanently retired."),
  ).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Confirm transfer" }));
  await waitFor(() =>
    expect(mock.transfer).toHaveBeenCalledWith({
      new_owner_user_id: destination,
      expected_version: preview.version,
      request_id: expect.any(String),
    }),
  );
  expect(mock.close).toHaveBeenCalledOnce();
});

it("keeps the sender's resource open while the recipient reviews the transfer", async () => {
  mock.transfer.mockResolvedValueOnce({ pending: true, transfer_id: "request" });
  const onTransferred = vi.fn();
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
      onTransferred={onTransferred}
    />,
  );
  const user = await reviewTransfer();
  await user.click(screen.getByRole("button", { name: "Confirm transfer" }));
  await waitFor(() => expect(mock.close).toHaveBeenCalledOnce());
  expect(onTransferred).not.toHaveBeenCalled();
});

it("cancelling the review preserves the destination and never transfers", async () => {
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
    />,
  );
  const user = await reviewTransfer();
  await user.click(screen.getByRole("button", { name: "Back" }));
  expect(
    screen.getByRole("combobox", { name: "Destination owner" }),
  ).toHaveTextContent("Operations");
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  expect(mock.close).toHaveBeenCalledOnce();
  expect(mock.transfer).not.toHaveBeenCalled();
});

it("shows blockers and prevents confirmation", async () => {
  mock.preview.mockResolvedValue({
    ...preview,
    blockers: ["This bot requires OAuth reconnection."],
  });
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
    />,
  );
  await reviewTransfer();
  expect(screen.getByRole("alert")).toHaveTextContent(
    "This bot requires OAuth reconnection.",
  );
  expect(
    screen.getByRole("button", { name: "Confirm transfer" }),
  ).toBeDisabled();
  expect(mock.transfer).not.toHaveBeenCalled();
});

it("retains the request ID after an uncertain failure and suppresses duplicate submits", async () => {
  let fail!: (error: Error) => void;
  mock.transfer.mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        fail = reject;
      }),
  );
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
    />,
  );
  const user = await reviewTransfer();
  const confirm = screen.getByRole("button", { name: "Confirm transfer" });
  fireEvent.click(confirm);
  fireEvent.click(confirm);
  expect(mock.transfer).toHaveBeenCalledOnce();
  fail(new Error("Response lost. Retry the transfer."));
  await screen.findByText("Response lost. Retry the transfer.");
  await user.click(confirm);
  expect(mock.transfer).toHaveBeenCalledTimes(2);
  expect(mock.transfer.mock.calls[1]).toEqual(mock.transfer.mock.calls[0]);
});

it("requires a new preview after a conflict while preserving the chosen owner", async () => {
  mock.transfer.mockRejectedValueOnce(
    new ApiError(409, {
      message: "Resource changed. Review again.",
      error_code: 1003,
      error: "conflict",
    }),
  );
  render(
    <OwnershipTransferDialog
      kind="channel_bot"
      resource={resource}
      onClose={mock.close}
    />,
  );
  const user = await reviewTransfer();
  await user.click(screen.getByRole("button", { name: "Confirm transfer" }));
  await screen.findByText("Resource changed. Review again.");
  expect(
    screen.queryByRole("button", { name: "Confirm transfer" }),
  ).not.toBeInTheDocument();
  expect(
    screen.getByRole("combobox", { name: "Destination owner" }),
  ).toHaveTextContent("Operations");
  expect(screen.getByRole("button", { name: "Review transfer" })).toBeEnabled();
});
