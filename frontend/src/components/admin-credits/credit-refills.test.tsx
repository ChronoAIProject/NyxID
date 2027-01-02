import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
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
async function button(name: string) {
  const action = await screen.findByRole("button", { name });
  await waitFor(() => expect(action).toBeEnabled());
  return action;
}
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
  return render(
    <QueryClientProvider client={client}>{view}</QueryClientProvider>,
  );
}
async function preview() {
  const submit = await button("Preview");
  fireEvent.click(submit);
}

beforeEach(() => {
  vi.resetAllMocks();
  api.get.mockImplementation(async (url: string) =>
    url === "/admin/credits/schedules" ? { schedules: [schedule] } : refill,
  );
  api.post.mockResolvedValue(refill);
});

it("uses the frozen amount in the schedule picker and refill list", async () => {
  const edited = {
    ...schedule,
    amount: "90",
    amount_credits: 90,
    amount_micros: 90_000_000,
    current_period: {
      start: schedule.created_at,
      end: refill.confirm_by!,
      status: "complete" as const,
      disbursed_count: 3,
      amount: "25.000000000001",
      amount_micros: 25_000_000,
    },
  };
  api.get.mockImplementation(async (url: string) =>
    url === root ? { items: [refill], next: null } : { schedules: [edited] },
  );
  open(
    <>
      <CreditRefills schedules={[edited]} onView={vi.fn()} />
      <RefillDialog
        start={{ choices: { schedule_id: edited.id } }}
        onClose={vi.fn()}
      />
    </>,
  );
  await screen.findByText("Ready to confirm");
  const picker = await screen.findByRole("combobox", { name: "Schedule" });
  await waitFor(() => expect(picker).toHaveTextContent("Monthly"));
  expect.soft(picker).toHaveTextContent("25.000000000001 credits");
  expect(screen.getByRole("article", { hidden: true })).toHaveTextContent(
    "25.000000000001 credits",
  );
});

it("can be left right after a write, but not while it runs", async () => {
  const onClose = vi.fn();
  let answer!: (job: typeof refill) => void;
  api.post.mockReturnValue(new Promise((resolve) => (answer = resolve)));
  open(
    <RefillDialog
      start={{ choices: { schedule_id: schedule.id } }}
      onClose={onClose}
    />,
  );
  await preview();
  await waitFor(() => expect(api.post).toHaveBeenCalledOnce());
  // The corner button comes last, after the one in the footer.
  const leave = () =>
    fireEvent.click(screen.getAllByRole("button", { name: "Close" }).at(-1)!);
  leave();
  expect(onClose).not.toHaveBeenCalled();
  await act(async () => answer(refill));
  await screen.findByText("Ready to confirm");
  expect(screen.getByRole("button", { name: "Confirm" })).toBeDisabled();
  leave();
  expect(onClose).toHaveBeenCalledOnce();
});

it("explains the per-person limit in a fill preview", async () => {
  open();
  await preview();
  await screen.findByText("Ready to confirm");
  expect(screen.getByRole("status")).toHaveTextContent(
    "Each person gets at most the amount calculated for them in this preview.",
  );
});

it("shows the organization name and short refill ID while running", async () => {
  const id = crypto.randomUUID();
  api.get.mockImplementation(async (url: string) => {
    if (url === path)
      return { ...running, target_kind: "org_members", target_org_ids: [id] };
    if (url === `/admin/users/${id}`)
      return { id, display_name: "Engineering" };
    return { users: [], total: 101 };
  });
  open(<RefillDialog start={{ jobId: refill.id }} onClose={vi.fn()} />);
  await screen.findByText("Running");
  await waitFor(() =>
    expect(screen.getByRole("dialog")).toHaveTextContent("Engineering"),
  );
  expect(screen.getByRole("dialog")).toHaveTextContent(refill.id.slice(0, 8));
});

it("counts selected groups, shortens long lists and keeps unresolved IDs", async () => {
  const ids = Array.from({ length: 4 }, () => crypto.randomUUID());
  api.get.mockImplementation(async (url: string) =>
    url === root
      ? {
          items: [{ ...running, target_kind: "groups", target_group_ids: ids }],
          next: null,
        }
      : {
          groups: [
            { id: ids[0], name: "Design" },
            { id: ids[1], name: "Support" },
          ],
        },
  );
  open(<CreditRefills schedules={[schedule]} onView={vi.fn()} />);
  const row = await screen.findByRole("article");
  await waitFor(() => expect(row).toHaveTextContent("Design"));
  expect(row).toHaveTextContent("Group members (4)");
  expect(row).toHaveTextContent("Support");
  expect(row).toHaveTextContent(ids[2]!);
  expect(row).not.toHaveTextContent(ids[3]!);
});

it.each(["completion", "leaving"])(
  "polls the list after closing details until %s",
  async (end) => {
    vi.useFakeTimers();
    try {
      api.get.mockImplementation(async (url: string) =>
        url === root ? { items: [running], next: null } : running,
      );
      const list = open(
        <CreditRefills schedules={[schedule]} onView={vi.fn()} />,
      );
      const details = open(
        <RefillDialog start={{ jobId: refill.id }} onClose={vi.fn()} />,
      );
      const advance = (ms: number) =>
        act(async () => {
          await vi.advanceTimersByTimeAsync(ms);
        });
      await advance(10);
      details.unmount();
      expect(api.get.mock.calls).toEqual([[root], [path]]);
      if (end === "completion")
        api.get.mockResolvedValue({
          items: [{ ...running, state: "completed" }],
          next: null,
        });
      await advance(5000);
      expect(api.get.mock.calls).toEqual([[root], [path], [root]]);
      if (end === "leaving") list.unmount();
      await advance(10000);
      expect(api.get).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  },
);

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
