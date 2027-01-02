import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { displayedMaximum, refill, schedule } from "@/test/credit-refills";
import { CreditRefills } from "./credit-refills";
import { RefillDialog } from "./refill-dialog";

const api = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", async () => ({
  api,
  ApiError: (await import("@/lib/api-error")).ApiError,
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (select: (s: unknown) => unknown) =>
    select({ user: { id: refill.created_by } }),
}));

const root = "/admin/credits/refills";
const path = `${root}/${refill.id}`;
const running = {
  ...refill,
  state: "running",
  confirmed_at: refill.created_at,
  processed: refill.nothing,
  skipped: refill.nothing,
};
const button = (name: string) => screen.findByRole("button", { name });
const failure = (status: number, error_code: number, reason?: string) =>
  new ApiError(status, {
    error_code,
    error: "error",
    message: "error",
    details: { reason },
  });

function open(
  view: ReactNode = (
    <RefillDialog
      start={{ choices: { schedule_id: schedule.id } }}
      onClose={vi.fn()}
    />
  ),
) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(<QueryClientProvider client={client}>{view}</QueryClientProvider>);
}
async function preview() {
  const submit = await button("Preview");
  await waitFor(() => expect(submit).toBeEnabled());
  fireEvent.click(submit);
}

beforeEach(() => {
  vi.resetAllMocks();
  api.get.mockImplementation(async (url: string) =>
    url === "/admin/credits/schedules" ? { schedules: [schedule] } : refill,
  );
  api.post.mockResolvedValue(refill);
});

it("retries one preview unchanged and sends the schedule timestamp exactly", async () => {
  api.post.mockRejectedValueOnce(new TypeError());
  open();
  await preview();
  await screen.findByText(/Could not reach/);
  await preview();
  expect(await screen.findByText("Ready to confirm")).toBeVisible();
  const request = api.post.mock.calls[0]![1];
  expect(request).toEqual({
    request_id: expect.any(String),
    schedule_id: schedule.id,
    expected_updated_at: schedule.updated_at,
    mode: "fill",
    target_kind: "all_users",
    target_user_ids: [],
    target_org_ids: [],
    target_group_ids: [],
  });
  expect(api.post.mock.calls).toEqual([
    [root, request],
    [root, request],
  ]);
  expect(screen.getByText(`${displayedMaximum} credits`)).toBeVisible();
  expect(screen.getByText("First credits this period")).toBeVisible();
  expect(screen.getByText("Need nothing")).toBeVisible();
  expect(screen.getByText(/Confirm by/)).toBeVisible();
});

it("requires a new key after a stale confirmation", async () => {
  api.post
    .mockResolvedValueOnce(refill)
    .mockRejectedValueOnce(failure(409, 1004, "stale"));
  open();
  await preview();
  fireEvent.click(await button("Confirm"));
  await screen.findByText(/Things changed/);
  expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull();
  fireEvent.click(await button("New preview"));
  await preview();
  await screen.findByText("Ready to confirm");
  expect(api.post.mock.calls[2]![1].request_id).not.toBe(
    api.post.mock.calls[0]![1].request_id,
  );
});

it("prevents double confirmation and stops without undoing issued credits", async () => {
  api.post
    .mockResolvedValueOnce(refill)
    .mockResolvedValueOnce(running)
    .mockResolvedValueOnce({ ...running, state: "stopped" });
  open();
  await preview();
  const confirm = await button("Confirm");
  fireEvent.click(confirm);
  fireEvent.click(confirm);
  await screen.findByText("Running");
  expect(
    screen.getByText(
      `Processed ${running.processed} of ${running.people} · Skipped ${running.skipped}`,
    ),
  ).toBeVisible();
  expect(screen.getByText(/credits already given/)).toBeVisible();
  fireEvent.click(await button("Stop"));
  await screen.findByText("Stopped");
  expect(
    screen.getByText("People keep the credits already given."),
  ).toBeVisible();
  expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
  expect(api.post.mock.calls.slice(1)).toEqual([
    [`${path}/confirm`, {}],
    [`${path}/stop`, {}],
  ]);
});

it("reads progress through completion and shows exact issued credits", async () => {
  api.get.mockResolvedValueOnce(running).mockResolvedValueOnce({
    ...running,
    state: "completed",
    processed: running.people,
    issued: refill.maximum,
  });
  open(<RefillDialog start={{ jobId: refill.id }} onClose={vi.fn()} />);
  await screen.findByText("Running");
  await screen.findByText("Completed", {}, { timeout: 4000 });
  expect(
    screen.getByText(`Given so far · ${displayedMaximum} credits`),
  ).toBeVisible();
  expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
  expect(api.get.mock.calls).toEqual([[path], [path]]);
});

it.each([
  [{ state: "previewing", confirm_by: null }, /Preparing preview/],
  [{ state: "failed" }, /The refill failed/],
  [
    { state: "stale", confirm_by: new Date(0).toISOString() },
    /This preview expired/,
  ],
  [{ state: "stale" }, /Things changed/],
  [{ created_by: crypto.randomUUID() }, /Only the administrator/],
  [{ confirm_by: new Date(0).toISOString() }, /This preview expired/],
] as const)("cannot confirm %j", async (changes, label) => {
  api.post.mockResolvedValue({ ...refill, ...changes });
  open();
  await preview();
  await screen.findByText(label);
  expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull();
  expect(api.post).toHaveBeenCalledOnce();
});

it("keeps the new mode and group and clears other recipient selections", async () => {
  const user = userEvent.setup();
  const group = {
    id: crypto.randomUUID(),
    name: "Group",
    slug: "group",
    member_count: 0,
  };
  api.get.mockImplementation(async (url: string) =>
    url === "/admin/credits/schedules"
      ? { schedules: [schedule] }
      : url.includes("groups")
        ? { groups: [group] }
        : { users: [] },
  );
  open(
    <RefillDialog
      start={{
        choices: {
          schedule_id: schedule.id,
          target_kind: "selected_users",
          target_user_ids: [crypto.randomUUID()],
        },
      }}
      onClose={vi.fn()}
    />,
  );
  await user.click(screen.getByRole("combobox", { name: "How much to give" }));
  await user.click(
    await screen.findByRole("option", { name: "Add the full amount again" }),
  );
  await user.click(screen.getByRole("combobox", { name: "Recipients" }));
  await user.click(
    await screen.findByRole("option", { name: "Group members" }),
  );
  await user.click(await screen.findByRole("checkbox", { name: /Group/ }));
  await preview();
  await waitFor(() =>
    expect(api.post).toHaveBeenCalledWith(
      root,
      expect.objectContaining({
        mode: "add",
        target_kind: "groups",
        target_user_ids: [],
        target_org_ids: [],
        target_group_ids: [group.id],
      }),
    ),
  );
});

it("pages forward and back using the exclusive cursor, then opens a job", async () => {
  api.get.mockImplementation(async (url: string) =>
    url === root
      ? { items: [running], next: refill.id }
      : {
          items: [{ ...refill, id: crypto.randomUUID(), state: "completed" }],
          next: null,
        },
  );
  const onView = vi.fn();
  open(<CreditRefills schedules={[schedule]} onView={onView} />);
  await screen.findByText("Running");
  expect(
    screen.getByText(
      `Processed ${refill.nothing} of ${refill.people} · Skipped ${refill.nothing}`,
    ),
  ).toBeVisible();
  fireEvent.click(await button("Next"));
  await screen.findByText("Completed");
  expect(api.get).toHaveBeenCalledWith(`${root}?after=${refill.id}`);
  fireEvent.click(await button("Previous"));
  await screen.findByText("Running");
  fireEvent.click(await button("View refill"));
  expect(onView).toHaveBeenCalledWith(refill.id);
});

it.each([
  [400, 1008, undefined, /Check the schedule/],
  [401, 1001, undefined, /Sign in again/],
  [403, 1002, undefined, /Only platform administrators/],
  [403, 2003, undefined, /Verify your identity/],
  [404, 1003, undefined, /Refill or schedule not found/],
  [409, 1004, "key_reused", /already used/],
  [409, 1004, "invalid_state", /schedule is paused/],
  [409, 1004, "stale", /Things changed/],
  [503, 12900, undefined, /temporarily unavailable/],
  [402, 11302, undefined, /temporarily unavailable/],
] as const)(
  "explains preview error %s/%s %s",
  async (status, code, reason, label) => {
    api.post.mockRejectedValueOnce(failure(status, code, reason));
    open();
    await preview();
    await screen.findByText(label);
    expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull();
  },
);

it.each([
  [403, 1002, "not_creator", /Only the administrator/],
  [409, 1004, "invalid_state", /no longer be confirmed/],
] as const)(
  "explains confirmation error %s/%s %s",
  async (status, code, reason, label) => {
    api.post
      .mockResolvedValueOnce(refill)
      .mockRejectedValueOnce(failure(status, code, reason));
    open();
    await preview();
    fireEvent.click(await button("Confirm"));
    await screen.findByText(label);
    expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull();
  },
);
