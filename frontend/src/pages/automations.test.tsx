import { formatAutomationTime } from "@/lib/automation-time";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
const mocks = vi.hoisted(() => ({
  search: vi.fn(),
  router: vi.fn(),
  setup: vi.fn(),
  create: vi.fn(),
  update: vi.fn(),
  preview: vi.fn(),
  saveSettings: vi.fn(),
  settings: vi.fn(),
  triggers: vi.fn(),
  authorization: vi.fn(),
  remove: vi.fn(),
  run: vi.fn(),
  cancel: vi.fn(),
  cancelHook: vi.fn(),
  history: vi.fn(),
  older: vi.fn(),
  notificationSettings: vi.fn(),
  pushDevices: vi.fn(),
  openPanel: vi.fn(),
}));
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => mocks.router(),
  useSearch: () => mocks.search(),
  Link: ({
    to,
    search,
    children,
    ...props
  }: {
    to: string;
    search?: Record<string, string>;
    children: React.ReactNode;
  }) => (
    <a href={to + (search ? `?${new URLSearchParams(search)}` : "")} {...props}>
      {children}
    </a>
  ),
}));
vi.mock("@/hooks/use-account-panel", () => ({
  useAccountPanel: () => ({ open: mocks.openPanel }),
}));
vi.mock("@/hooks/use-approvals", () => ({
  useNotificationSettings: mocks.notificationSettings,
  usePushDevices: mocks.pushDevices,
}));
vi.mock("@/hooks/use-ownership-transfers", () => ({
  useOwnershipTransferAuthorization: mocks.authorization,
  useOutgoingTransfers: () => ({ data: [] }),
  useOwnershipTransferPreview: () => ({}),
  useOwnershipTransfer: () => ({}),
  useOwnershipDestinations: () => ({ data: { users: [], total: 0 } }),
}));
vi.mock("@/hooks/use-triggers", () => ({
  useCreateTrigger: () => ({ mutateAsync: mocks.create }),
  useUpdateTrigger: () => ({ mutateAsync: mocks.update }),
  useDeleteTrigger: () => ({ mutateAsync: mocks.remove }),
  useTriggers: mocks.triggers,
}));
vi.mock("@/hooks/use-nyxbot-agents", () => ({
  useNyxBotAgents: () => ({
    data: { agents: [{ id: "nyxbot", name: "nyxbot", status: "active" }] },
  }),
  useNyxBotSettings: mocks.settings,
  useUpdateNyxBotSettings: () => ({ mutateAsync: mocks.saveSettings }),
}));
vi.mock("@/hooks/use-automations", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-automations")>()),
  useAutomationSetup: mocks.setup,
  useSchedulePreview: mocks.preview,
  useAutomationChats: () => ({
    data: [{ id: "telegram", bot_label: "My bot", title: "Owner chat" }],
  }),
  useRunAutomation: () => ({ mutateAsync: mocks.run }),
  useAutomationRuns: mocks.history,
  useCancelAutomationRun: mocks.cancelHook,
}));
import { AutomationEditor, AutomationsPage } from "./automations";
import { appI18n } from "@/i18n";
import { AutomationPreferences } from "@/components/assistant/automation-preferences";
import type { TriggerResponse } from "@/schemas/triggers";
const trigger: TriggerResponse = {
  id: "80c7e6d9-41d5-48c3-bfd7-2bf9c92fa288",
  user_id: "owner",
  label: "Morning summary",
  source: "schedule",
  status: "active",
  user_service_id: null,
  schedule: {
    kind: "cron",
    expression: "0 8 * * 1-5",
    timezone: "Asia/Singapore",
  },
  verification: { mode: "schedule" },
  delivery: {
    type: "assistant",
    agent_id: "nyxbot",
    instruction: "Summarise GitHub",
    deliver_to: { type: "thread" },
  },
  inbound_url: null,
  created_at: "2026-10-01T00:00:00Z",
  updated_at: "2026-10-01T00:00:00Z",
};
beforeEach(() => {
  vi.clearAllMocks();
  mocks.authorization.mockReturnValue({});
  mocks.router.mockReset();
  mocks.openPanel.mockReset();
  mocks.notificationSettings.mockReturnValue({ data: { push_enabled: true } });
  mocks.pushDevices.mockReturnValue({ data: { devices: [{ id: "phone" }] } });
  mocks.search.mockReturnValue({});
  mocks.setup.mockReturnValue({});
  window.history.replaceState({}, "", "/automations");
  mocks.settings.mockReturnValue({ data: { timezone: "Asia/Singapore" } });
  mocks.triggers.mockReturnValue({ data: { triggers: [] } });
  mocks.history.mockReset().mockReturnValue({ data: { pages: [{ runs: [] }] } });
  mocks.cancelHook.mockReset().mockReturnValue({ mutate: mocks.cancel, isPending: false });
  mocks.older.mockResolvedValue({ isFetchNextPageError: false });
  mocks.update.mockResolvedValue({ trigger });
  mocks.remove.mockResolvedValue({});
  mocks.run.mockResolvedValue({});
  mocks.preview.mockReturnValue({
    data: {
      description: "At 08:00 Monday–Friday, Asia/Singapore",
      next_runs: ["2026-10-02T08:00:00+08:00"],
    },
  });
  mocks.create.mockResolvedValue({
    trigger: { inbound_url: null },
    secret: null,
    delivery_signing_secret: null,
  });
});
afterEach(async () => {
  await appI18n.changeLanguage("en");
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function chooseOption(label: string, name: string) {
  fireEvent.keyDown(screen.getByLabelText(label), { key: "ArrowDown" });
  fireEvent.keyDown(screen.getByRole("option", { name }), { key: "Enter" });
}

it.each([
  { status: "disabled", schedule: { kind: "at", at: "2026-10-22T08:40:00Z" }, next: "2026-10-22T08:40:00Z" },
  { status: "disabled", schedule: { kind: "at", at: "2099-10-22T08:40:00Z" }, next: "2099-10-22T08:40:00Z" },
  { status: "disabled", schedule: { kind: "cron", expression: "0 8 * * *", timezone: "Asia/Singapore" }, next: "2099-10-22T00:00:00Z" },
  { status: "disabled", schedule: { kind: "every", amount: 1, unit: "hours", anchor: "2026-10-01T00:00:00Z" }, next: "2099-10-22T00:00:00Z" },
  { status: "active", schedule: { kind: "at", at: "2099-10-22T08:40:00Z" }, next: "2099-10-22T08:40:00Z" },
  { status: "active", schedule: { kind: "cron", expression: "0 8 * * *", timezone: "Asia/Singapore" }, next: "2099-10-22T00:00:00Z" },
  { status: "active", schedule: { kind: "every", amount: 1, unit: "hours", anchor: "2026-10-01T00:00:00Z" }, next: null },
] as const)("shows the effective next run on desktop and mobile: $status / $schedule.kind / $next", ({ status, schedule, next }) => {
  mocks.triggers.mockReturnValue({ data: { triggers: [{ ...trigger, status, schedule, next_run_at: next }] } });
  render(<AutomationsPage />);
  const expected = status !== "active"
    ? "Schedule paused"
    : next === null ? "No run scheduled" : `Next: ${formatAutomationTime(next, "Asia/Singapore")}`;
  const row = screen.getByRole("button", { name: trigger.label });
  expect(row).toHaveTextContent(expected);
  if (status !== "active") {
    expect(row).not.toHaveTextContent(formatAutomationTime(next, "Asia/Singapore"));
  }
  expect(mocks.update).not.toHaveBeenCalled();
});

it("preserves schedule drafts across segments and guards dismissal until discarded", async () => {
  const user = userEvent.setup();
  const close = vi.fn();
  render(<AutomationEditor onClose={close} onSecrets={vi.fn()} />);
  expect(
    screen.queryByRole("region", { name: "Unsaved changes" }),
  ).not.toBeInTheDocument();
  screen.getByRole("tab", { name: "Calendar" }).focus();
  await user.keyboard("{ArrowRight}");
  await waitFor(() =>
    expect(screen.getByRole("tab", { name: "Every" })).toHaveAttribute(
      "aria-selected",
      "true",
    ),
  );
  await user.clear(screen.getByRole("spinbutton", { name: "Interval amount" }));
  await user.type(
    screen.getByRole("spinbutton", { name: "Interval amount" }),
    "3",
  );
  await user.click(
    screen.getByRole("button", { name: "Start, end and run limits" }),
  );
  await user.type(screen.getByLabelText("Maximum occurrences"), "7");
  await user.click(screen.getByRole("tab", { name: "Once" }));
  expect(screen.getByLabelText("Run at time")).toBeInTheDocument();
  await user.click(screen.getByRole("tab", { name: "Webhook" }));
  expect(screen.getByLabelText("Inbound verification")).toBeInTheDocument();
  await user.click(screen.getByRole("tab", { name: "Schedule" }));
  await user.click(screen.getByRole("tab", { name: "Every" }));
  expect(
    screen.getByRole("spinbutton", { name: "Interval amount" }),
  ).toHaveValue(3);
  expect(screen.getByLabelText("Maximum occurrences")).toHaveValue(7);
  expect(
    screen.getAllByRole("region", { name: "Form actions" }),
  ).toHaveLength(1);
  await user.keyboard("{Escape}");
  const guard = await screen.findByRole("dialog", {
    name: "Discard unsaved changes?",
  });
  await user.click(within(guard).getByRole("button", { name: "Keep editing" }));
  expect(close).not.toHaveBeenCalled();
  expect(
    screen.getByRole("spinbutton", { name: "Interval amount" }),
  ).toHaveValue(3);
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  await user.click(within(await screen.findByRole("dialog", {
    name: "Discard unsaved changes?",
  })).getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(close).toHaveBeenCalledOnce());
  expect(mocks.create).not.toHaveBeenCalled();
});

it("previews calendar times after the debounce and cancels stale previews", async () => {
  vi.useFakeTimers();
  render(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  expect(mocks.preview).toHaveBeenLastCalledWith(undefined);
  await act(() => vi.advanceTimersByTimeAsync(349));
  expect(mocks.preview).toHaveBeenLastCalledWith(undefined);
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(mocks.preview).toHaveBeenLastCalledWith(
    expect.objectContaining({ kind: "cron", timezone: "Asia/Singapore" }),
  );
  expect(
    screen.getByText("At 08:00 Monday–Friday, Asia/Singapore"),
  ).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Cron expression"), {
    target: { value: "0 9 * * *" },
  });
  await act(() => vi.advanceTimersByTimeAsync(200));
  fireEvent.change(screen.getByLabelText("Cron expression"), {
    target: { value: "0 10 * * *" },
  });
  await act(() => vi.advanceTimersByTimeAsync(349));
  expect(mocks.preview).not.toHaveBeenLastCalledWith(
    expect.objectContaining({ expression: "0 9 * * *" }),
  );
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(mocks.preview).toHaveBeenLastCalledWith(
    expect.objectContaining({ expression: "0 10 * * *" }),
  );
});

it("creates an agent schedule with a chat result", async () => {
  const user = userEvent.setup();
  const close = vi.fn();
  render(<AutomationEditor onClose={close} onSecrets={vi.fn()} />);
  fireEvent.change(screen.getByLabelText("Label"), {
    target: { value: "GitHub summary" },
  });
  chooseOption("Target agent", "nyxbot");
  fireEvent.change(screen.getByLabelText("Instruction"), {
    target: { value: "Summarise GitHub notifications" },
  });
  chooseOption("Send result to", "Channel chat");
  chooseOption("Chat (posting must be allowed)", "My bot: Owner chat");
  await user.click(screen.getByRole("button", { name: "Save automation" }));
  await waitFor(() =>
    expect(mocks.create).toHaveBeenCalledWith(
      expect.objectContaining({
        source: "schedule",
        label: "GitHub summary",
        delivery: expect.objectContaining({
          agent_id: "nyxbot",
          instruction: "Summarise GitHub notifications",
          deliver_to: { type: "chat", chat_id: "telegram" },
        }),
      }),
    ),
  );
  expect(close).toHaveBeenCalled();
});
it("prefills a watched webhook and reveals its secret only to the page", async () => {
  mocks.create.mockResolvedValue({
    trigger: { inbound_url: "https://nyx.example/webhook" },
    secret: "nyx_trg_once",
    delivery_signing_secret: null,
  });
  const secrets = vi.fn();
  const user = userEvent.setup();
  render(
    <AutomationEditor
      onClose={vi.fn()}
      onSecrets={secrets}
      watchId="watch-123"
      prefill={{
        label: "Triage",
        instruction: "Review issues",
        agent_id: "nyxbot",
        confirmation_policy: "changes",
        thread_policy: "home",
      }}
    />,
  );
  expect(screen.getByLabelText("Instruction")).toHaveValue("Review issues");
  expect(screen.getByLabelText("Source")).toHaveTextContent("Webhook");
  expect(screen.getByLabelText("Thread")).toHaveTextContent("Home thread");
  expect(screen.getByText(/can influence later owner turns/)).toHaveTextContent(
    "private channel chats",
  );
  await user.click(screen.getByRole("button", { name: "Save automation" }));
  await waitFor(() =>
    expect(mocks.create).toHaveBeenCalledWith(
      expect.objectContaining({
        source: "webhook",
        watch_id: "watch-123",
        delivery: expect.objectContaining({ thread_policy: "home" }),
      }),
    ),
  );
  expect(secrets).toHaveBeenCalledWith([
    { label: "Inbound URL", value: "https://nyx.example/webhook" },
    { label: "Inbound secret", value: "nyx_trg_once" },
  ]);
});
it("shows invalid preview responses without hiding the form", () => {
  mocks.preview.mockReturnValue({
    error: new Error("Cron cadence is below the owner's minimum interval"),
  });
  render(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  expect(screen.getByRole("alert")).toHaveTextContent("minimum interval");
});
it("adopts a late-loaded owner timezone while preserving an edited timezone", async () => {
  // This case tests preference hydration, not the browser's complete zone inventory.
  vi.spyOn(Intl, "supportedValuesOf").mockReturnValue([
    "Asia/Singapore",
    "America/New_York",
    "America/Chicago",
  ]);
  const user = userEvent.setup();
  mocks.settings.mockReturnValue({ isPending: true });
  const editor = <AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />;
  const view = render(editor);
  mocks.settings.mockReturnValue({ data: { timezone: "Asia/Singapore" } });
  view.rerender(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  expect(screen.getByLabelText("IANA timezone")).toHaveTextContent(
    "Asia/Singapore",
  );
  await user.click(screen.getByLabelText("IANA timezone"));
  fireEvent.change(screen.getByLabelText("Search timezones"), {
    target: { value: "New_York" },
  });
  await user.click(screen.getByRole("option", { name: "America/New_York" }));
  mocks.settings.mockReturnValue({ data: { timezone: "America/Chicago" } });
  view.rerender(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  expect(screen.getByLabelText("IANA timezone")).toHaveTextContent(
    "America/New_York",
  );
});
it.each(["active", "disabled"] as const)(
  "%s automation supports pause or resume and run-now controls",
  async (status) => {
    const user = userEvent.setup();
    mocks.triggers.mockReturnValue({
      data: { triggers: [{ ...trigger, status }] },
    });
    render(<AutomationsPage />);
    await user.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
    const panel = screen.getByRole("dialog");
    if (status === "disabled") expect(within(panel).getByRole("button", { name: "Run now" })).toBeDisabled();
    await user.click(within(panel).getByRole("switch", { name: "Morning summary" }));
    expect(mocks.update).toHaveBeenCalledWith({
      id: trigger.id,
      data: { status: status === "active" ? "disabled" : "active" },
    });
    if (status === "active") {
      await user.click(within(panel).getByRole("button", { name: "Run now" }));
      expect(mocks.run).toHaveBeenCalledWith(trigger.id);
    }
  },
);
it("opens the personal ownership dialog from an eligible automation", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.authorization.mockReturnValue({ data: { can_transfer: true, resource: {
    id: trigger.id, owner_user_id: trigger.user_id, name: trigger.label,
  } } });
  render(<AutomationsPage />);
  await user.click(screen.getAllByRole("button", { name: trigger.label })[0]!);
  await user.click(screen.getByRole("button", { name: "Transfer ownership" }));
  expect(screen.getByRole("dialog", { name: "Transfer ownership" })).toBeVisible();
  const destination = screen.getByRole("combobox", { name: "Destination type" });
  expect(destination).toHaveTextContent("Person");
  expect(destination).toBeDisabled();
});

it("shows the previous status and missing setup on a transferred automation", () => {
  mocks.triggers.mockReturnValue({ data: { triggers: [{
    ...trigger, status: "disabled", pause_reason: "ownership_transferred",
    delivery: { ...trigger.delivery, agent_id: "" },
    transfer_setup: { reset_policies: ["confirmation_policy"], was_active: true, choose_delivery: true, rotate_webhook: false, connection_missing: true, connection_slug: "reports" },
  }] } });
  render(<AutomationsPage />);
  const note = screen.getByText(/Paused after transfer/);
  expect(note).toHaveTextContent("Previously on.");
  expect(note).toHaveTextContent("Webhook confirmations reset");
  expect(screen.queryByText(/Webhook thread reset/)).toBeNull();
  expect(note).toHaveTextContent("Choose one of your own agents.");
  expect(note).toHaveTextContent("Chat delivery was cleared.");
  expect(note).toHaveTextContent("reports");
  expect(screen.getByRole("switch", { name: trigger.label })).not.toBeChecked();
});

it("edits a schedule without changing its source", async () => {
  const user = userEvent.setup();
  render(
    <AutomationEditor row={trigger} onClose={vi.fn()} onSecrets={vi.fn()} />,
  );
  expect(screen.getByRole("tab", { name: "Schedule" })).toBeDisabled();
  expect(screen.getByRole("tab", { name: "Webhook" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("Instruction"), {
    target: { value: "Summarise unread notifications" },
  });
  await user.click(screen.getByRole("button", { name: "Save automation" }));
  await confirmChanges();
  await waitFor(() =>
    expect(mocks.update).toHaveBeenCalledWith({
      id: trigger.id,
      data: expect.objectContaining({
        delivery: expect.objectContaining({
          instruction: "Summarise unread notifications",
        }),
      }),
    }),
  );
});
it("shows history thread links, pages older runs and confirms deletion", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({
    data: {
      pages: [
        {
          runs: [
            {
              id: "b8abb8bb-30a0-4711-9000-010101010101",
              outcome: "completed",
              scheduled_at: trigger.created_at,
              started_at: new Date(
                Date.parse(trigger.created_at) + 23_000,
              ).toISOString(),
              capacity_wait_ms: 80_000,
              reason: null,
              duration_ms: 2000,
              thread_id: "thread-1",
            },
            {
              id: "summary",
              outcome: "skipped",
              scheduled_at: trigger.created_at,
              reason: "missed_window",
              duration_ms: null,
              thread_id: null,
              missed: {
                count: 864,
                from: "2026-09-28T00:00:00Z",
                through: "2026-09-30T23:55:00Z",
              },
            },
          ],
        },
      ],
    },
    hasNextPage: true,
    fetchNextPage: mocks.older,
  });
  render(<AutomationsPage />);
  await user.click(
    screen.getAllByRole("button", { name: "Morning summary" })[0]!,
  );
  expect(screen.getByRole("link", { name: "Open thread" })).toHaveAttribute(
    "href",
    "/assistant?c=thread-1&run=b8abb8bb-30a0-4711-9000-010101010101",
  );
  expect(
    screen.getByText("waited 1 minute 20 seconds for capacity"),
  ).toBeInTheDocument();
  expect(screen.getByText(/^Started /)).toBeInTheDocument();
  expect(
    screen.getByText(/Missed 864 occurrences between/),
  ).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Load older runs" }));
  expect(mocks.older).toHaveBeenCalled();
  await user.keyboard("{Escape}");
  await user.click(
    screen.getAllByRole("button", { name: "Morning summary" })[0]!,
  );
  await user.click(screen.getByRole("button", { name: "Delete" }));
  expect(mocks.remove).not.toHaveBeenCalled();
  await user.click(
    within(screen.getByRole("dialog")).getByRole("button", { name: "Delete" }),
  );
  expect(mocks.remove).toHaveBeenCalledWith(trigger.id);
});

it("shows the closed model failure in run history and preserves legacy reasons", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({
    data: {
      pages: [
        {
          runs: [
            {
              id: "failed",
              outcome: "failed",
              scheduled_at: trigger.created_at,
              reason: "assistant_unavailable",
              duration_ms: 9000,
              thread_id: "failed-thread",
              failure_reason: {
                source: "nyxid",
                stage: "model_proxy",
                code: "api_key_scope_forbidden",
                http_status: 403,
                nyxid_error_code: 9000,
              },
            },
            ...["permit", "shutdown"].map((stage) => ({
              id: stage,
              outcome: "failed",
              scheduled_at: trigger.created_at,
              reason: stage === "permit" ? "assistant_unavailable" : "turn_lost",
              failure_reason: {
                source: "nyxid", stage,
                code: stage === "permit" ? "assistant_unavailable" : "turn_lost",
              },
            })),
            {
              id: "legacy",
              outcome: "failed",
              scheduled_at: trigger.created_at,
              reason: "turn_lost",
              duration_ms: null,
              thread_id: null,
            },
          ],
        },
      ],
    },
  });
  render(<AutomationsPage />);
  await user.click(
    screen.getAllByRole("button", { name: "Morning summary" })[0]!,
  );
  expect(
    screen.getByText(
      "The access key lacks permission for this model request. (HTTP 403)",
    ),
  ).toBeInTheDocument();
  expect(screen.queryByText("assistant unavailable")).not.toBeInTheDocument();
  expect(screen.getByText("turn lost")).toBeInTheDocument();
  expect(screen.getByText("A temporary server problem interrupted this run. Check completed actions before starting another run.")).toBeInTheDocument();
  expect(screen.getByText("NyxID restarted during this run. Check completed actions before starting another run.")).toBeInTheDocument();
});
it("shows preference validation errors and keeps invalid timezones unsaved", async () => {
  mocks.settings.mockReturnValue({ data: { timezone: "Mars/Olympus" } });
  const user = userEvent.setup();
  render(<AutomationPreferences />);
  await user.click(
    screen.getByRole("button", { name: "Time zone and automation budgets" }),
  );

  await user.clear(screen.getByRole("spinbutton", { name: "Runs per hour" }));
  await user.type(
    screen.getByRole("spinbutton", { name: "Runs per hour" }),
    "4",
  );
  await user.click(screen.getByRole("button", { name: "Save preferences" }));
  await confirmChanges();
  expect(await screen.findByRole("alert")).toHaveTextContent("IANA timezone");
  expect(screen.getByRole("combobox", { name: "Timezone" })).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByRole("combobox", { name: "Timezone" })).toHaveAccessibleDescription(/IANA timezone/);
  expect(mocks.saveSettings).not.toHaveBeenCalled();
});

it("loads a private setup from the validated watch id and shows its warning", async () => {
  const user = userEvent.setup();
  const setup = "80c7e6d9-41d5-48c3-bfd7-2bf9c92fa288";
  mocks.search.mockReturnValue({ setup });
  mocks.setup.mockReturnValue({ isPending: true });
  const { rerender } = render(<AutomationsPage />);
  expect(mocks.setup).toHaveBeenCalledWith(setup);
  expect(screen.getByLabelText("Loading setup")).toBeInTheDocument();
  mocks.setup.mockReturnValue({
    data: {
      label: "Private webhook",
      instruction: "Read incoming issues",
      agent_id: "nyxbot",
      confirmation_policy: "changes",
    },
  });
  rerender(<AutomationsPage />);
  expect(screen.getByLabelText("Instruction")).toHaveValue(
    "Read incoming issues",
  );
  expect(screen.getByLabelText("Confirm webhook actions")).toHaveTextContent(
    "Every changing action",
  );
  expect(screen.getByLabelText("Thread")).toHaveTextContent(
    "Default (dedicated thread)",
  );
  expect(
    screen.queryByText(/can influence later owner turns/),
  ).not.toBeInTheDocument();
  await user.click(screen.getByLabelText("Thread"));
  await user.click(screen.getByRole("option", { name: "Home thread" }));
  expect(
    screen.getByText(/can influence later owner turns/),
  ).toBeInTheDocument();
  await user.click(screen.getByLabelText("Confirm webhook actions"));
  await user.click(
    screen.getByRole("option", { name: "Only destructive actions" }),
  );
  expect(screen.getByText(/account without confirmation/)).toBeInTheDocument();
});

it("keeps expired setup instructions unavailable", () => {
  mocks.search.mockReturnValue({
    setup: "80c7e6d9-41d5-48c3-bfd7-2bf9c92fa288",
  });
  mocks.setup.mockReturnValue({ error: new Error("Setup link expired") });
  render(<AutomationsPage />);
  expect(screen.getByText("Setup link expired")).toBeInTheDocument();
  expect(screen.queryByLabelText("Instruction")).not.toBeInTheDocument();
});


it("names webhook, paused and never-run states without placeholder dashes", () => {
  mocks.triggers.mockReturnValue({ data: { triggers: [
    { ...trigger, id: "webhook", source: "webhook", schedule: null, next_run_at: null, last_run: null },
    { ...trigger, id: "paused", status: "disabled", next_run_at: null, last_run: null },
    { ...trigger, id: "active", next_run_at: null, last_run: null },
  ] } });
  render(<AutomationsPage />);
  expect(screen.getByText(/Runs on webhook events/)).toHaveTextContent("Not run yet");
  expect(screen.getByText(/Schedule paused/)).toHaveTextContent("Not run yet");
  expect(screen.getByText(/No run scheduled/)).toHaveTextContent("Not run yet");
  expect(screen.queryByText(/Next: [—–-]/)).not.toBeInTheDocument();
});

it("shows a waiting coordinator deadline and sends exact run cancellation", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({
    data: {
      pages: [
        {
          runs: [
            {
              id: "waiting-run",
              outcome: "waiting",
              scheduled_at: trigger.created_at,
              duration_ms: null,
              coordinator_deadline: "2026-10-01T01:00:00Z",
              can_cancel: true,
              reason: "coordinator_pending",
              wait_kind: "coordinator",
            },
          ],
        },
      ],
    },
  });
  render(<AutomationsPage />);
  await user.click(
    screen.getAllByRole("button", { name: "Morning summary" })[0]!,
  );
  expect(screen.getByText(/Completion deadline/)).toBeInTheDocument();
  expect(screen.getByText("Waiting for delegated work to finish")).toBeInTheDocument();
  expect(screen.queryByText("coordinator pending")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Cancel run" }));
  expect(mocks.cancel).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Keep run" }));
  expect(mocks.cancel).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Cancel run" }));
  await user.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  expect(mocks.cancel).toHaveBeenCalledWith({
    triggerId: trigger.id,
    runId: "waiting-run",
  });
});

it("shows the coordinator timeout reason after expiry", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({
    data: {
      pages: [
        {
          runs: [
            {
              id: "timed-out",
              outcome: "failed",
              scheduled_at: trigger.created_at,
              duration_ms: null,
              reason: "coordinator_timeout",
              can_cancel: false,
            },
          ],
        },
      ],
    },
  });
  render(<AutomationsPage />);
  await user.click(
    screen.getAllByRole("button", { name: "Morning summary" })[0]!,
  );
  expect(
    screen.getByText("Coordinator deadline expired (coordinator_timeout)."),
  ).toBeInTheDocument();
  expect(screen.queryByText("coordinator timeout")).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Cancel run" }),
  ).not.toBeInTheDocument();
});


it.each(["cancelled", "continuation_limit_exceeded"])(
  "shows a terminal %s reason when coordinator wait metadata remains",
  async (reason) => {
    const user = userEvent.setup();
    mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
    mocks.history.mockReturnValue({
      data: {
        pages: [{
          runs: [{
            id: "finished-wait",
            outcome: "failed",
            scheduled_at: trigger.created_at,
            duration_ms: null,
            reason,
            wait_kind: "coordinator",
            coordinator_deadline: "2026-10-01T01:00:00Z",
            can_cancel: false,
          }],
        }],
      },
    });
    render(<AutomationsPage />);
    await user.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
    expect(screen.getByText(reason.replaceAll("_", " "))).toBeInTheDocument();
    expect(screen.queryByText("Waiting for delegated work to finish")).not.toBeInTheDocument();
    expect(screen.queryByText("Completion deadline")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
  },
);

it("separates task execution from actionable push failure, retry and acceptance", async () => {
  const user = userEvent.setup();
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({ data: { pages: [{ runs: [
    {
      id: "push-failed", outcome: "failed", execution_outcome: "completed",
      scheduled_at: trigger.created_at, reason: "push_disabled", duration_ms: 2000, thread_id: "saved-report",
      notification_delivery: { state: "failed", reason: "push_disabled", message: "Mobile push is disabled. Enable notifications in the NyxID app.", attempts: 0 },
    },
    {
      id: "push-pending", outcome: "started", execution_outcome: "completed",
      scheduled_at: trigger.created_at, reason: null, duration_ms: null, thread_id: "pending-report",
      notification_delivery: { state: "retrying", reason: "push_temporarily_refused", message: "NyxID will retry the saved report without running the task again.", attempts: 1, http_status: 429, retry_at: "2026-11-07T10:00:00Z" },
    },
    {
      id: "task-failed", outcome: "failed", execution_outcome: "failed",
      scheduled_at: trigger.created_at, reason: "model_unavailable", duration_ms: 2000, thread_id: "failed-task",
      notification_delivery: { state: "accepted", reason: null, message: null, attempts: 1 },
    },
  ] }] } });
  render(<AutomationsPage />);
  await user.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
  expect(screen.getAllByText("Task execution")).toHaveLength(3);
  expect(screen.getAllByText("Mobile push delivery")).toHaveLength(3);
  expect(screen.getByText(/Mobile push is disabled/)).toBeInTheDocument();
  expect(screen.queryByText("push disabled")).not.toBeInTheDocument();
  expect(screen.getByText("model unavailable")).toBeInTheDocument();
  expect(screen.getByText("Push accepted")).toBeInTheDocument();
  expect(screen.getByText(/without running the task again/)).toBeInTheDocument();
  expect(screen.getByText(/Next delivery attempt:/)).toBeInTheDocument();
  expect(screen.getByText(/Provider HTTP 429/)).toBeInTheDocument();
  expect(screen.getAllByRole("link", { name: "Open thread" })[0]).toHaveAttribute("href", expect.stringContaining("saved-report"));
});

it("locates the blocking run and uses its existing recovery controls", async () => {
  const user = userEvent.setup();
  const scheduledAt = trigger.created_at;
  const skipped = { outcome: "skipped", reason: "overlap_skip", scheduled_at: scheduledAt, duration_ms: null };
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({
    data: { pages: [{ runs: [
      { ...skipped, id: "skipped", blocking_run_id: "blocking" },
      { ...skipped, id: "older-blocker", blocking_run_id: "outside-page" },
      { ...skipped, id: "legacy", reason: "overlap" },
      {
        id: "blocking", outcome: "waiting", wait_kind: "coordinator",
        reason: "coordinator_pending", scheduled_at: scheduledAt, duration_ms: null,
        can_cancel: true, thread_id: "blocking-thread",
      },
    ] }] },
  });
  render(<AutomationsPage />);
  await user.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
  const blocker = screen.getByRole("region", { name: "waiting" });
  const scroll = vi.fn();
  Object.defineProperty(blocker, "scrollIntoView", { value: scroll });
  await user.click(screen.getByRole("button", { name: /Skipped because of the run scheduled for/ }));
  expect(blocker).toHaveFocus();
  expect(scroll).toHaveBeenCalledWith({ block: "nearest" });
  expect(screen.getByText("Skipped because of run outside-page. That run is unavailable in history.")).toBeInTheDocument();
  expect(screen.getByText("Skipped because another run was in progress. The blocking run was not recorded.")).toBeInTheDocument();
  expect(within(blocker).getByRole("link", { name: "Open thread" })).toHaveAttribute("href", "/assistant?c=blocking-thread&run=blocking");
  await user.click(within(blocker).getByRole("button", { name: "Cancel run" }));
  expect(mocks.cancel).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  expect(mocks.cancel).toHaveBeenCalledWith({ triggerId: trigger.id, runId: "blocking" });
});

const historyPath = `/api/v1/triggers/${trigger.id}/runs`;
const historyKey = ["triggers", trigger.id, "runs"];
const cursor = { before: trigger.created_at, before_id: "loaded-blocker" };
const runFields = {
  scheduled_at: trigger.created_at,
  started_at: null,
  finished_at: null,
  duration_ms: null,
  thread_id: null,
};
const loadedBlocker = {
  ...runFields,
  id: "loaded-blocker",
  outcome: "waiting",
  reason: "coordinator_pending",
  wait_kind: "coordinator",
  can_cancel: true,
  thread_id: "loaded-thread",
};

async function openHistory(transport: typeof fetch) {
  const actual = await vi.importActual<typeof import("@/hooks/use-automations")>("@/hooks/use-automations");
  mocks.history.mockImplementation(actual.useAutomationRuns);
  mocks.cancelHook.mockImplementation(actual.useCancelAutomationRun);
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  vi.stubGlobal("fetch", transport);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const user = userEvent.setup();
  render(<QueryClientProvider client={client}><AutomationsPage /></QueryClientProvider>);
  await user.click(screen.getAllByRole("button", { name: trigger.label })[0]!);
  return { client, user };
}

it("keeps loaded controls and retries the older cursor after paging and refresh failures", async () => {
  const recent = {
    runs: [
      { ...runFields, id: "skip", outcome: "skipped", reason: "overlap_skip", blocking_run_id: "older-run" },
      { ...runFields, id: "skip-missing", outcome: "skipped", reason: "overlap_skip", blocking_run_id: "expired-run" },
      { ...runFields, id: "legacy", outcome: "skipped", reason: "overlap" },
      loadedBlocker,
    ],
    next_cursor: cursor,
  };
  const olderBlocker = {
    ...loadedBlocker,
    id: "older-run",
    scheduled_at: "2026-09-30T23:00:00Z",
    thread_id: "older-thread",
  };
  const older = { runs: [olderBlocker], next_cursor: null };
  const olderPath = `${historyPath}?${new URLSearchParams(cursor)}`;
  const transport = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json(recent))
    .mockRejectedValueOnce(new TypeError("Network failure"))
    .mockResolvedValueOnce(Response.json({}, { status: 503 }))
    .mockResolvedValueOnce(Response.json(recent))
    .mockResolvedValueOnce(Response.json(older));
  const { client, user } = await openHistory(transport);

  expect(await screen.findByText("Skipped because of run older-run. Load older runs to look for it.")).toBeInTheDocument();
  const loaded = screen.getByRole("region", { name: "waiting" });
  await user.click(screen.getByRole("button", { name: "Load older runs" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not load older runs.");
  expect(screen.getByText("Skipped because of run older-run. Retry loading older runs to look for it.")).toBeInTheDocument();
  expect(screen.queryByText(/Load older runs to look for it/)).not.toBeInTheDocument();
  expect(screen.queryByText(/That run is unavailable/)).not.toBeInTheDocument();
  expect(within(loaded).getByRole("button", { name: "Cancel run" })).toBeEnabled();
  expect(within(loaded).getByRole("link", { name: "Open thread" })).toHaveAttribute("href", "/assistant?c=loaded-thread&run=loaded-blocker");

  await act(() => client.refetchQueries({ queryKey: historyKey }));
  expect(await screen.findByText("Could not refresh run history.")).toBeInTheDocument();
  expect(within(loaded).getByRole("button", { name: "Cancel run" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText("Could not refresh run history.")).not.toBeInTheDocument());
  expect(screen.getByRole("button", { name: "Retry loading older runs" })).toBeEnabled();
  expect(screen.getByText("Skipped because of run older-run. Retry loading older runs to look for it.")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Retry loading older runs" }));

  const skipped = await screen.findByRole("button", { name: /Skipped because of the run scheduled for/ });
  const blocker = screen.getAllByRole("region", { name: "waiting" })[1]!;
  Object.defineProperty(blocker, "scrollIntoView", { value: vi.fn() });
  await user.click(skipped);
  expect(blocker).toHaveFocus();
  expect(screen.getByText("Skipped because of run expired-run. That run is unavailable in history.")).toBeInTheDocument();
  expect(screen.getByText("Skipped because another run was in progress. The blocking run was not recorded.")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /loading older runs|load older runs/i })).not.toBeInTheDocument();
  expect(transport.mock.calls.map(([path]) => path)).toEqual([
    historyPath, olderPath, historyPath, historyPath, olderPath,
  ]);

  const cancelled = { ...olderBlocker, outcome: "failed", reason: "cancelled", can_cancel: false };
  transport
    .mockResolvedValueOnce(Response.json(cancelled))
    .mockResolvedValueOnce(Response.json(recent))
    .mockResolvedValueOnce(Response.json({ ...older, runs: [cancelled] }));
  await user.click(within(blocker).getByRole("button", { name: "Cancel run" }));
  expect(transport).toHaveBeenCalledTimes(5);
  await user.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  expect(transport).toHaveBeenNthCalledWith(6, `${historyPath}/older-run/cancel`, expect.objectContaining({
    method: "POST",
    credentials: "include",
  }));
  const finished = await screen.findByRole("region", { name: "failed" });
  expect(within(finished).queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
  expect(within(loaded).getByRole("button", { name: "Cancel run" })).toBeEnabled();
});

it("shows loading and retries a failed first history request", async () => {
  let respond!: (response: Response) => void;
  const initial = new Promise<Response>((resolve) => { respond = resolve; });
  const transport = vi.fn<typeof fetch>()
    .mockReturnValueOnce(initial)
    .mockResolvedValueOnce(Response.json({ runs: [], next_cursor: null }));
  const { user } = await openHistory(transport);
  expect(screen.getByLabelText("Loading runs")).toBeInTheDocument();
  respond(Response.json({}, { status: 503 }));
  expect(await screen.findByText("NyxID is temporarily unavailable. Try again in a moment.")).toBeInTheDocument();
  expect(screen.queryByText("No runs yet.")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("No runs yet.")).toBeInTheDocument();
});

it.each([401, 403, 404])("hides cached history and owner controls after HTTP %s", async (status) => {
  const transport = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(Response.json({ runs: [loadedBlocker], next_cursor: cursor }))
    .mockResolvedValueOnce(Response.json({ error: "history_unavailable", message: "History unavailable" }, { status }));
  if (status === 401) transport.mockResolvedValueOnce(Response.json({}));
  const { client, user } = await openHistory(transport);
  expect(await screen.findByRole("button", { name: "Cancel run" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "Load older runs" }));
  expect(await screen.findByText("History unavailable")).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "waiting" })).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Open thread" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /retry|load older runs/i })).not.toBeInTheDocument();

  transport.mockResolvedValueOnce(Response.json({}, { status: 503 }));
  await act(() => client.refetchQueries({ queryKey: historyKey }));
  expect(await screen.findByText("NyxID is temporarily unavailable. Try again in a moment.")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
});


it("shows model failures in run history without exposing raw codes", async () => {
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({ data: { pages: [{ runs: [
    { id: "silent", duration_ms: null, outcome: "failed", failure_reason: { source: "nyxagent", stage: "stream", code: "model_silent" } },
    { id: "lost", duration_ms: null, outcome: "failed", reason: "model_connection_lost" },
  ] }] } });
  render(<AutomationsPage />);
  await userEvent.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
  expect(screen.getByText("The AI model stopped answering.")).toBeVisible();
  expect(screen.getByText("The connection to the AI model was lost.")).toBeVisible();
});

it.each([
  ["en", "The reply was interrupted. The exact cause is unknown.", "Open the thread to see diagnostic details."],
  ["zh-CN", "生成回复时中断，具体原因未知。", "打开对话可查看诊断详情。"],
  ["zh-TW", "產生回覆時中斷，確切原因不明。", "開啟對話即可查看診斷詳細資料。"],
])("explains the streaming failure in %s and points to the selected run's diagnostics", async (language, reason, help) => {
  const { appI18n } = await import("@/i18n");
  await appI18n.changeLanguage(language);
  mocks.triggers.mockReturnValue({ data: { triggers: [trigger] } });
  mocks.history.mockReturnValue({ data: { pages: [{ runs: [{
    id: "run", duration_ms: null, thread_id: "thread", outcome: "failed",
    failure_reason: { source: "nyxagent", stage: "stream", code: "turn_failed" },
  }] }] } });
  const view = render(<AutomationsPage />);
  try {
    await userEvent.click(screen.getAllByRole("button", { name: "Morning summary" })[0]!);
    expect(screen.getByText(reason, { exact: false })).toHaveTextContent(help);
    expect(screen.queryByText(/turn_failed/)).toBeNull();
  } finally {
    view.unmount();
    await appI18n.changeLanguage("en");
  }
});

it.each([
  ["completed", "failed", "failed", "push_disabled", "Task completed · Push disabled"],
  ["completed", "completed", "accepted", null, "Task completed · Push accepted"],
  ["failed", "failed", "accepted", null, "Task failed · Push accepted"],
  ["completed", "started", "retrying", "push_temporarily_refused", "Task completed · Push retrying"],
  ["completed", "failed", "unknown", "push_delivery_unknown", "Task completed · Push status unknown"],
  ["completed", "failed", "failed", "push_no_devices", "Task completed · No registered device"],
] as const)("separates primary list and history states: %s / %s / %s / %s", async (execution, outcome, state, reason, expected) => {
  const run = {
    id: "run", execution_outcome: execution, outcome,
    scheduled_at: trigger.created_at, started_at: null, finished_at: null,
    reason, duration_ms: null, thread_id: "saved-report",
    notification_delivery: { state, reason, message: "Server delivery explanation", attempts: 0 },
  };
  mocks.triggers.mockReturnValue({ data: { triggers: [{ ...trigger, last_run: run }] } });
  mocks.history.mockReturnValue({ data: { pages: [{ runs: [run] }] } });
  render(<AutomationsPage />);
  const row = screen.getByRole("button", { name: trigger.label });
  expect(row).toHaveTextContent(`Last run: ${expected}`);
  expect(row).not.toHaveTextContent("Last run: failed");
  await userEvent.click(row);
  const historyRun = screen.getByRole("region", { name: expected });
  expect(within(historyRun).getByRole("link", { name: "Open thread" })).toHaveAttribute("href", "/assistant?c=saved-report&run=run");
  expect(mocks.run).not.toHaveBeenCalled();
});

it("preserves legacy overall status when execution metadata is absent", () => {
  mocks.triggers.mockReturnValue({ data: { triggers: [{ ...trigger, last_run: {
    id: "legacy", outcome: "failed", scheduled_at: trigger.created_at,
    started_at: null, finished_at: null, reason: "push_disabled", duration_ms: null, thread_id: null,
  } }] } });
  render(<AutomationsPage />);
  expect(screen.getByRole("button", { name: trigger.label })).toHaveTextContent("Last run: failed");
});

it.each([
  [false, [{ id: "phone" }], "Mobile push is disabled."],
  [true, [], "No mobile device is registered."],
] as const)("warns about push readiness without changing the saved destination: enabled=%s", async (enabled, devices, warning) => {
  mocks.notificationSettings.mockReturnValue({ data: { push_enabled: enabled } });
  mocks.pushDevices.mockReturnValue({ data: { devices } });
  const user = userEvent.setup();
  render(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  expect(screen.queryByText(new RegExp(warning))).not.toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "Report" } });
  chooseOption("Target agent", "nyxbot");
  fireEvent.change(screen.getByLabelText("Instruction"), { target: { value: "Research" } });
  chooseOption("Send result to", "Mobile push");
  expect(screen.getByRole("status")).toHaveTextContent(warning);
  const settingsButton = screen.getByRole("button", { name: "Notification settings" });
  await user.click(settingsButton);
  expect(mocks.openPanel).toHaveBeenCalledWith("settings", { panelTab: "notifications" }, settingsButton);
  expect(screen.getByLabelText("Label")).toHaveValue("Report");
  expect(screen.getByLabelText("Instruction")).toHaveValue("Research");
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(mocks.create).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Save automation" }));
  await waitFor(() => expect(mocks.create).toHaveBeenCalledWith(expect.objectContaining({
    delivery: expect.objectContaining({ deliver_to: { type: "notification" } }),
  })));
});


it.each([
  ["zh-CN", "任务已完成 · 推送未启用", "手机推送未启用。请在通知设置中启用推送通知，并允许 NyxID 手机应用发送通知。"],
  ["zh-TW", "任務已完成 · 推播未啟用", "手機推播未啟用。請在通知設定中啟用推播通知，並允許 NyxID 手機應用程式傳送通知。"],
])("localizes the primary status and fixed delivery reason in %s", async (language, summary, explanation) => {
  const run = {
    id: "push-disabled", execution_outcome: "completed", outcome: "failed",
    scheduled_at: trigger.created_at, reason: "push_disabled", duration_ms: null,
    thread_id: "saved-report", notification_delivery: { state: "failed", reason: "push_disabled", message: "Old server English message", attempts: 0 },
  };
  mocks.triggers.mockReturnValue({ data: { triggers: [{ ...trigger, last_run: run }] } });
  mocks.history.mockReturnValue({ data: { pages: [{ runs: [run] }] } });
  await appI18n.changeLanguage(language);
  render(<AutomationsPage />);
  const row = screen.getByRole("button", { name: trigger.label });
  expect(row).toHaveTextContent(summary);
  expect(row).toHaveTextContent(explanation);
  expect(row).not.toHaveTextContent("Old server English message");
  await userEvent.click(row);
  expect(within(screen.getByRole("region", { name: summary })).getByText(explanation)).toBeInTheDocument();
});

it.each(["loading", "error", "ready"])("shows push readiness honestly while %s", (state) => {
  mocks.notificationSettings.mockReturnValue(state === "loading" ? {} : state === "error" ? { error: new Error("Unavailable") } : { data: { push_enabled: true } });
  render(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
  chooseOption("Send result to", "Mobile push");
  if (state === "ready") expect(screen.queryByRole("status")).not.toBeInTheDocument();
  else expect(screen.getByRole("status")).toHaveTextContent(state === "loading" ? "Checking mobile push setup…" : "Could not check mobile push setup.");
});


it("retains the dirty editor across account-panel navigation and still guards closing", async () => {
  const { createMemoryHistory } = await vi.importActual<typeof import("@tanstack/react-router")>("@tanstack/react-router");
  const history = createMemoryHistory({ initialEntries: ["/assistant/automations"] });
  mocks.router.mockReturnValue({ history });
  mocks.notificationSettings.mockReturnValue({ data: { push_enabled: false } });
  mocks.openPanel.mockImplementation(() => history.push("/assistant/automations?panel=settings&panelTab=notifications"));
  try {
    render(<AutomationEditor onClose={vi.fn()} onSecrets={vi.fn()} />);
    fireEvent.change(screen.getByLabelText("Label"), { target: { value: "Keep this draft" } });
    chooseOption("Send result to", "Mobile push");
    await userEvent.click(screen.getByRole("button", { name: "Notification settings" }));
    await waitFor(() => expect(history.location.search).toBe("?panel=settings&panelTab=notifications"));
    expect(screen.queryByRole("dialog", { name: "Discard unsaved changes?" })).not.toBeInTheDocument();
    await act(async () => history.push("/assistant/automations"));
    expect(screen.getByLabelText("Label")).toHaveValue("Keep this draft");
    await userEvent.click(screen.getByRole("button", { name: /^Cancel$/ }));
    expect(await screen.findByRole("dialog", { name: "Discard unsaved changes?" })).toBeInTheDocument();
  } finally {
    history.destroy();
  }
});
