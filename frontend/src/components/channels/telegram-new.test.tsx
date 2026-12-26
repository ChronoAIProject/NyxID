import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { TelegramNew } from "./telegram-new";
import type { TelegramNewRequest } from "@/schemas/telegram-new";
import { ChannelConnectLinkContext } from "@/hooks/use-channel-connect-link";

const { mockGet, mockPost, mockDelete, mockActor } = vi.hoisted(() => ({
  mockGet: vi.fn(),
  mockPost: vi.fn(),
  mockDelete: vi.fn(),
  mockActor: { id: "actor-1" },
}));
vi.mock("@/lib/api-client", () => ({
  api: { get: mockGet, post: mockPost, delete: mockDelete },
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (selector: (state: { user: { id: string } }) => unknown) =>
    selector({ user: mockActor }),
}));

const request: TelegramNewRequest = {
  id: "3c638c7f-210a-44fc-9b67-f6c878d67c54",
  status: "waiting_telegram",
  revision: 1,
  owner_user_id: "actor-1",
  label: "Support",
  expires_at: "2026-09-15T10:00:00Z",
  telegram_bot_id: null,
  bot_username: null,
  channel_bot_id: null,
  auto_connect: true,
};
const ready: TelegramNewRequest = {
  ...request,
  status: "ready",
  revision: 6,
  telegram_bot_id: "900",
  bot_username: "SupportBot",
};
const configuration = (value: TelegramNewRequest | null) => ({
  available: true,
  manager_username: "NyxSetupBot",
  request: value,
});
const replace = vi.fn();
const close = vi.fn();

function setup(requestId?: string, expectedOwnerId?: string) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const onConnected = vi.fn();
  const onStarted = vi.fn();
  const onCancelled = vi.fn();
  const view = render(
    <QueryClientProvider client={client}>
      <TelegramNew
        label="Support"
        orgId={expectedOwnerId ?? null}
        expectedOwnerId={expectedOwnerId}
        requestId={requestId}
        onStarted={onStarted}
        onCancelled={onCancelled}
        onConnected={onConnected}
      />
    </QueryClientProvider>,
  );
  return { ...view, client, onConnected, onStarted, onCancelled };
}

beforeEach(() => {
  vi.resetAllMocks();
  mockActor.id = "actor-1";
  vi.spyOn(window, "open").mockReturnValue({
    opener: null,
    closed: false,
    location: { replace },
    close,
  } as unknown as Window);
});

it("starts a tracked request without adopting an unrelated active Telegram request", async () => {
  mockGet.mockResolvedValue(configuration(request));
  mockPost.mockResolvedValue({ request, launch_url: "https://t.me/NyxSetupBot?start=challenge" });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const refresh = vi.fn().mockResolvedValue(undefined);
  render(<QueryClientProvider client={client}><ChannelConnectLinkContext.Provider value={{ token: "nyx_bcl_tracked", id: "tracked", refresh }}><TelegramNew label="Fixed name" orgId={null} fullPage onConnected={vi.fn()} /></ChannelConnectLinkContext.Provider></QueryClientProvider>);
  fireEvent.click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  await waitFor(() => expect(mockPost).toHaveBeenCalledWith("/channel-connect-links/telegram/start", { token: "nyx_bcl_tracked" }));
  expect(mockPost).toHaveBeenCalledTimes(1);
  expect(refresh).toHaveBeenCalled();
});

it("saves and opens Telegram with one click, then completes from server status without a Connect request", async () => {
  const user = userEvent.setup();
  mockGet.mockResolvedValue(configuration(null));
  mockPost.mockImplementation(async () => {
    mockGet.mockResolvedValue(configuration(request));
    return { request, launch_url: "https://t.me/NyxSetupBot?start=challenge" };
  });
  const view = setup();
  await user.click(
    await screen.findByRole("button", { name: "Continue in Telegram" }),
  );
  await waitFor(() =>
    expect(replace).toHaveBeenCalledWith(
      "https://t.me/NyxSetupBot?start=challenge",
    ),
  );
  expect(mockPost).toHaveBeenCalledExactlyOnceWith(
    "/channel-bots/telegram-new",
    { label: "Support", auto_connect: true },
  );
  expect(view.onStarted).toHaveBeenCalledWith(request.id);
  expect(
    within(
      screen.getByRole("list", { name: "Telegram setup steps" }),
    ).getAllByRole("listitem"),
  ).toHaveLength(2);
  expect(
    screen.queryByRole("button", { name: "Connect bot" }),
  ).not.toBeInTheDocument();
  mockGet.mockResolvedValue(
    configuration({
      ...ready,
      status: "connected",
      channel_bot_id: request.id,
    }),
  );
  await act(() =>
    view.client.invalidateQueries({ queryKey: ["telegram-new"] }),
  );
  await waitFor(() =>
    expect(view.onConnected).toHaveBeenCalledExactlyOnceWith(request.id, ready.bot_username),
  );
  expect(mockPost).toHaveBeenCalledTimes(1);
});

it("shows a fallback link when a browser blocks the Telegram tab", async () => {
  vi.mocked(window.open).mockReturnValue(null);
  mockGet.mockResolvedValue(configuration(null));
  mockPost.mockImplementation(async () => {
    mockGet.mockResolvedValue(configuration(request));
    return { request, launch_url: "https://t.me/NyxSetupBot?start=challenge" };
  });
  setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  expect(
    await screen.findByRole("link", { name: "Open Telegram" }),
  ).toHaveAttribute("href", "https://t.me/NyxSetupBot?start=challenge");
});

it("reads the saved request after reload even when it is already completed", async () => {
  mockGet.mockResolvedValue(
    configuration({
      ...ready,
      status: "connected",
      channel_bot_id: request.id,
    }),
  );
  const view = setup(request.id);
  await waitFor(() =>
    expect(view.onConnected).toHaveBeenCalledWith(request.id, ready.bot_username),
  );
  expect(mockGet).toHaveBeenCalledWith(
    `/channel-bots/telegram-new?request_id=${request.id}`,
  );
  expect(mockPost).not.toHaveBeenCalled();
});

it("leaves interrupted provisioning to server retries without asking for another connection click", async () => {
  mockGet.mockResolvedValue(
    configuration({
      ...ready,
      status: "provisioning",
      channel_bot_id: request.id,
      connection_error:
        "Telegram setup is taking longer than usual. We are retrying automatically.",
    }),
  );
  setup();
  expect(
    await screen.findByText("Connecting @SupportBot…"),
  ).toBeInTheDocument();
  expect(screen.getByText(/retrying automatically/)).toBeInTheDocument();
  expect(
    screen.queryByRole("button", {
      name: /Connect bot|Retry connection|Finish saved/,
    }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Cancel setup" }),
  ).not.toBeInTheDocument();
  expect(mockPost).not.toHaveBeenCalled();
});

it("reopens the existing handoff without starting a second creation", async () => {
  mockGet.mockResolvedValue(configuration(request));
  mockPost.mockResolvedValue({
    request,
    launch_url: "https://t.me/NyxSetupBot?start=fresh",
  });
  setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Reopen Telegram" }));
  await waitFor(() =>
    expect(replace).toHaveBeenCalledWith(
      "https://t.me/NyxSetupBot?start=fresh",
    ),
  );
  expect(mockPost).toHaveBeenCalledExactlyOnceWith(
    `/channel-bots/telegram-new/requests/${request.id}/launch`,
  );
});

it("closes the blank tab on a failed start and shows the error", async () => {
  mockGet.mockResolvedValue(configuration(null));
  mockPost.mockRejectedValue(new Error("Setup unavailable"));
  setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  expect(await screen.findByText("Setup unavailable")).toBeInTheDocument();
  expect(close).toHaveBeenCalledOnce();
  expect(replace).not.toHaveBeenCalled();
});

it("does not launch a completed response after the setup page was closed", async () => {
  mockGet.mockResolvedValue(configuration(null));
  let resolveStart: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(
    new Promise((resolve) => {
      resolveStart = resolve;
    }),
  );
  const view = setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  view.unmount();
  await act(async () =>
    resolveStart({
      request,
      launch_url: "https://t.me/NyxSetupBot?start=challenge",
    }),
  );
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});

it("discards an outstanding handoff when the signed-in account changes", async () => {
  mockGet.mockResolvedValue(configuration(null));
  let resolveStart: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(
    new Promise((resolve) => {
      resolveStart = resolve;
    }),
  );
  const view = setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  mockActor.id = "actor-2";
  view.rerender(
    <QueryClientProvider client={view.client}>
      <TelegramNew
        label="Support"
        orgId={null}
        onStarted={view.onStarted}
        onConnected={view.onConnected}
      />
    </QueryClientProvider>,
  );
  await act(async () =>
    resolveStart({
      request,
      launch_url: "https://t.me/NyxSetupBot?start=challenge",
    }),
  );
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
  expect(view.onStarted).not.toHaveBeenCalled();
});

it("cancels an unprovisioned request and clears its saved page reference", async () => {
  mockGet.mockResolvedValue(configuration(request));
  mockDelete.mockImplementation(async () => {
    mockGet.mockResolvedValue(configuration(null));
  });
  const view = setup();
  await userEvent
    .setup()
    .click(await screen.findByRole("button", { name: "Cancel setup" }));
  await waitFor(() => expect(view.onCancelled).toHaveBeenCalledOnce());
  expect(mockDelete).toHaveBeenCalledWith(
    `/channel-bots/telegram-new/requests/${request.id}`,
  );
});

it("can finish a request created by the previous explicit approval flow", async () => {
  mockGet.mockResolvedValue(configuration({ ...ready, auto_connect: false }));
  mockPost.mockResolvedValue({
    ...ready,
    auto_connect: false,
    status: "connected",
    channel_bot_id: request.id,
  });
  const view = setup();
  await userEvent
    .setup()
    .click(
      await screen.findByRole("button", { name: "Finish saved connection" }),
    );
  await waitFor(() =>
    expect(view.onConnected).toHaveBeenCalledWith(request.id, ready.bot_username),
  );
  expect(mockPost).toHaveBeenCalledWith(
    `/channel-bots/telegram-new/requests/${request.id}/connect`,
    { telegram_bot_id: "900", revision: 6 },
  );
});

it("does not offer creation until a manager is configured", async () => {
  mockGet.mockResolvedValue({
    ...configuration(null),
    available: false,
    manager_username: null,
  });
  setup();
  expect(
    await screen.findByText(/administrator needs to configure a manager/),
  ).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Continue in Telegram" }),
  ).not.toBeInTheDocument();
});

it("uses dialog copy for an in-place handoff", async () => {
  mockGet.mockResolvedValue(configuration({ ...request, status: "provisioning" }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><TelegramNew label="Support" orgId={null} stayInPlace onConnected={vi.fn()} /></QueryClientProvider>);
  expect(await screen.findByText(/You can close this dialog/)).toBeVisible();
  expect(screen.queryByText(/You can close this page/)).toBeNull();
});

const recoverable: TelegramNewRequest = {
  ...request, status: "waiting_bot", can_open_creation_form: true, expires_at: "2099-10-27T02:00:00Z",
  prompt_delivery: {
    attempt_id: "43cd44db-fc22-4f8d-aa8c-c835f8f568b2", phase: "keyboard", outcome: "rejected",
    attempted_at: "2026-10-27T01:00:00Z", completed_at: "2026-10-27T01:00:01Z",
    failure: "http_rejected", reason: "bad_request", http_status: 400, error_code: 400, retry_after: null,
  },
};
const creationUrl = "https://t.me/newbot/NyxSetupBot/support_bot?name=Support";

it.each([
  ["rejected", "Telegram rejected the creation message"],
  ["unknown", "Delivery of the Create bot message is unconfirmed"],
  ["accepted", "Telegram accepted the Create bot message"],
  ["sending", "Sending the creation instructions and button"],
] as const)("explains %s delivery without claiming rendering or creation", async (outcome, text) => {
  mockGet.mockResolvedValue(configuration({ ...recoverable, prompt_delivery: { ...recoverable.prompt_delivery!, outcome } }));
  setup();
  expect(await screen.findByText(new RegExp(text))).toHaveAttribute("role", "status");
  expect(screen.getByRole("button", { name: "Open creation form" })).toBeEnabled();
  expect(screen.queryByText(/Waiting for you to create your bot/)).not.toBeInTheDocument();
  expect(screen.queryByText(/Your bot has not been created/)).not.toBeInTheDocument();
  if (outcome === "accepted") expect(screen.getByText(/does not confirm the button appeared/)).toBeInTheDocument();
});

it("opens recovery for the exact saved request and keeps a popup fallback", async () => {
  vi.spyOn(window, "open").mockReturnValue(null);
  mockGet.mockResolvedValue(configuration(recoverable));
  mockPost.mockResolvedValue({ request: recoverable, creation_url: creationUrl });
  const view = setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toHaveAttribute("href", creationUrl);
  expect(mockPost).toHaveBeenCalledExactlyOnceWith(`/channel-bots/telegram-new/requests/${request.id}/creation-link`);
  expect(view.onStarted).not.toHaveBeenCalled();
  mockGet.mockResolvedValue(configuration(ready));
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  await waitFor(() => expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument());
});

it("refuses stale recovery when polling observes creation during issuance", async () => {
  mockGet.mockResolvedValue(configuration(recoverable));
  let settle: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(new Promise((resolve) => { settle = resolve; }));
  const view = setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(screen.getByRole("button", { name: "Open creation form" })).toBeDisabled();
  mockGet.mockResolvedValue(configuration(ready));
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  await act(async () => settle({ request: recoverable, creation_url: creationUrl }));
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});

it("keeps the existing handoff usable when recovery is unavailable", async () => {
  mockGet.mockResolvedValue(configuration(recoverable));
  mockPost.mockRejectedValue(new Error("This setup cannot open the creation form"));
  setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByText("This setup cannot open the creation form")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Reopen Telegram" })).toBeEnabled();
  expect(close).toHaveBeenCalledOnce();
  expect(replace).not.toHaveBeenCalled();
});

it.each(["unmount", "account switch"])("discards recovery after %s", async (change) => {
  mockGet.mockResolvedValue(configuration(recoverable));
  let settle: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(new Promise((resolve) => { settle = resolve; }));
  const view = setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  if (change === "unmount") view.unmount();
  else {
    mockActor.id = "actor-2";
    view.rerender(<QueryClientProvider client={view.client}><TelegramNew label="Support" orgId={null} onConnected={view.onConnected} /></QueryClientProvider>);
  }
  await act(async () => settle({ request: recoverable, creation_url: creationUrl }));
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});

it("legacy metadata absence preserves handoff and never grants recovery", async () => {
  mockGet.mockResolvedValue(configuration({ ...request, status: "waiting_bot" }));
  setup();
  expect(await screen.findByText(/Delivery details were not recorded for this setup/)).toBeInTheDocument();
  expect(screen.queryByText(/Delivery of the Create bot message is unconfirmed/)).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Open creation form" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Reopen Telegram" })).toBeEnabled();
});

it("discards a successful recovery result that arrives after its deadline", async () => {
  const expires = Date.now() + 60_000;
  const saved = { ...recoverable, expires_at: new Date(expires).toISOString() };
  mockGet.mockResolvedValue(configuration(saved));
  let settle: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(new Promise((resolve) => { settle = resolve; }));
  setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  vi.spyOn(Date, "now").mockReturnValue(expires + 1);
  await act(async () => settle({ request: saved, creation_url: creationUrl }));
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
  vi.restoreAllMocks();
});

it("checks the remaining time when the recovery timer wakes early", async () => {
  vi.useFakeTimers();
  try {
    vi.spyOn(window, "open").mockReturnValue(null);
    const deadline = Date.now() + 1000;
    const saved = { ...recoverable, expires_at: new Date(deadline).toISOString() };
    mockGet.mockResolvedValue(configuration(saved));
    mockPost.mockResolvedValue({ request: saved, creation_url: creationUrl });
    const view = setup();
    await act(() => vi.advanceTimersByTimeAsync(10));
    fireEvent.click(screen.getByRole("button", { name: "Open creation form" }));
    await act(() => vi.advanceTimersByTimeAsync(10));
    const link = screen.getByRole("link", { name: "Open Telegram creation form" });

    // The timer queue reaches its wakeup before the wall clock reaches expiry.
    vi.setSystemTime(Date.now() - 10);
    act(() => { vi.advanceTimersByTime(deadline - Date.now() - 9); });
    expect(Date.now()).toBe(deadline - 9);
    expect(link).toBeInTheDocument();
    act(() => { vi.advanceTimersByTime(9); });
    expect(link).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open creation form" })).not.toBeInTheDocument();
    view.unmount();
    view.client.clear();
  } finally {
    vi.useRealTimers();
  }
});

it("removes the cached recovery anchor when its deadline passes with stale polling data", async () => {
  vi.spyOn(window, "open").mockReturnValue(null);
  const saved = { ...recoverable, expires_at: new Date(Date.now() + 1000).toISOString() };
  mockGet.mockResolvedValue(configuration(saved));
  mockPost.mockResolvedValue({ request: saved, creation_url: creationUrl });
  setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toBeInTheDocument();
  await waitFor(() => expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument(), { timeout: 2000 });
  expect(screen.queryByRole("button", { name: "Open creation form" })).not.toBeInTheDocument();
});

it("shows the server setup reason and recovery actions instead of stale creation instructions", async () => {
  mockGet.mockResolvedValue(configuration({
    ...request,
    status: "waiting_bot",
    setup_notice: {
      reason: "superseded",
      message: "This setup link was replaced or its destination changed.",
      status_url: "https://app.nyxid.test/channel-bots?connect=telegram-new&request_id=old",
      new_setup_url: "https://app.nyxid.test/channel-bots?connect=telegram-new",
      agent_url: "https://app.nyxid.test/assistant?agent=original",
    },
  }));
  setup();
  expect(await screen.findByText("This setup link was replaced or its destination changed.")).toHaveAttribute("role", "status");
  expect(screen.getByRole("link", { name: "Check status" })).toHaveAttribute("href", expect.stringContaining("request_id=old"));
  expect(screen.getByRole("link", { name: "Open the agent" })).toHaveAttribute("href", "https://app.nyxid.test/assistant?agent=original");
  expect(screen.getByRole("link", { name: "Start a new setup" })).toHaveAttribute("href", "https://app.nyxid.test/channel-bots?connect=telegram-new");
  expect(screen.queryByRole("button", { name: "Reopen Telegram" })).not.toBeInTheDocument();
  expect(screen.queryByText(/Waiting for a verified bot creation/)).not.toBeInTheDocument();
  expect(screen.queryByText(/Saved until/)).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Cancel setup" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Check progress" })).toBeEnabled();
  expect(mockPost).not.toHaveBeenCalled();
});

it("keeps saved setup recovery visible when the manager is unavailable", async () => {
  mockGet.mockResolvedValue({
    ...configuration({
      ...request,
      setup_notice: {
        reason: "manager_changed",
        message: "The Telegram setup manager changed. Check status in NyxID.",
        status_url: "https://app.nyxid.test/channel-bots?connect=telegram-new&request_id=old",
        new_setup_url: "https://app.nyxid.test/channel-bots?connect=telegram-new",
        agent_url: null,
      },
    }),
    available: false,
    manager_username: null,
  });
  setup();
  expect(await screen.findByText("The Telegram setup manager changed. Check status in NyxID.")).toHaveAttribute("role", "status");
  expect(screen.getByRole("link", { name: "Check status" })).toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Open the agent" })).not.toBeInTheDocument();
  expect(screen.queryByText(/An administrator needs to configure a manager/)).not.toBeInTheDocument();
  expect(mockPost).not.toHaveBeenCalled();
});


const usernames = ["support_a12340_bot", "support_a12341_bot", "support_a12342_bot"];
const suggestionResponse = (saved: TelegramNewRequest) => ({
  request: saved,
  creation_url: `https://t.me/newbot/NyxSetupBot/${saved.username_suggestions![0]}?name=Support`,
  username_suggestions: saved.username_suggestions!.map((username) => ({
    username, creation_url: `https://t.me/newbot/NyxSetupBot/${username}?name=Support`,
  })),
});

it("opens an alternative username for the saved request with unchanged bot name", async () => {
  const saved = { ...recoverable, username_suggestions: usernames };
  mockGet.mockResolvedValue(configuration(saved));
  mockPost.mockResolvedValue(suggestionResponse(saved));
  const view = setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: `Use ${usernames[1]}` }));
  expect(replace).toHaveBeenCalledWith(`https://t.me/newbot/NyxSetupBot/${usernames[1]}?name=Support`);
  expect(mockPost).toHaveBeenCalledExactlyOnceWith(`/channel-bots/telegram-new/requests/${request.id}/creation-link`);
  expect(view.onStarted).not.toHaveBeenCalled();
  expect(screen.getByText(/these suggestions have not been checked/)).toBeInTheDocument();
});

it("regenerates usernames in place and removes the old creation link", async () => {
  vi.mocked(window.open).mockReturnValue(null);
  const saved = { ...recoverable, username_suggestions: usernames };
  const renewed = { ...saved, username_suggestions: usernames.map((name) => name.replace("a1234", "b1234")) };
  mockGet.mockResolvedValue(configuration(saved));
  mockPost.mockImplementation(async (path: string) => {
    if (path.endsWith("regenerate-username")) {
      mockGet.mockResolvedValue(configuration(renewed));
      return renewed;
    }
    return suggestionResponse(saved);
  });
  const view = setup();
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Regenerate username" }));
  expect(await screen.findByRole("button", { name: `Use ${renewed.username_suggestions[1]}` })).toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument();
  expect(mockPost).toHaveBeenCalledWith(`/channel-bots/telegram-new/requests/${request.id}/regenerate-username`);
  expect(view.onStarted).not.toHaveBeenCalled();
  expect(view.onCancelled).not.toHaveBeenCalled();
  expect(screen.getByText("Support", { selector: "strong" })).toBeInTheDocument();
});

it("discards an alternative form response after another client regenerates suggestions", async () => {
  const saved = { ...recoverable, username_suggestions: usernames };
  mockGet.mockResolvedValue(configuration(saved));
  let settle: (value: unknown) => void = () => {};
  mockPost.mockReturnValue(new Promise((resolve) => { settle = resolve; }));
  const view = setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: `Use ${usernames[1]}` }));
  mockGet.mockResolvedValue(configuration({ ...saved, username_suggestions: usernames.map((name) => name.replace("a1234", "b1234")) }));
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  await act(async () => settle(suggestionResponse(saved)));
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});


it("keeps the primary form usable when an older replica omits username alternatives", async () => {
  mockGet.mockResolvedValue(configuration({ ...recoverable, username_suggestions: usernames }));
  mockPost.mockResolvedValue({ request: recoverable, creation_url: creationUrl });
  setup();
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(replace).toHaveBeenCalledWith(creationUrl);
});

it.each(["waiting_telegram", "waiting_bot", "ready", "connected"] as const)("refuses another owner's %s request in organization registration", async (status) => {
  mockGet.mockResolvedValue(configuration({ ...ready, status, channel_bot_id: status === "connected" ? "wrong-bot" : null }));
  const view = setup(undefined, "org-a");
  expect(await screen.findByText(/belongs to a different account or organization/)).toHaveAttribute("role", "status");
  expect(screen.getByRole("link", { name: "Open existing Telegram setup" })).toHaveAttribute("href", "/channel-bots?connect=telegram-new");
  expect(screen.queryByRole("button", { name: /Reopen Telegram|Continue in Telegram|Cancel setup|Finish saved connection/ })).toBeNull();
  expect(mockPost).not.toHaveBeenCalled();
  expect(mockDelete).not.toHaveBeenCalled();
  expect(view.onConnected).not.toHaveBeenCalled();
});

it("resumes a matching organization request without creating another request", async () => {
  const owned = { ...request, owner_user_id: "org-a" };
  mockGet.mockResolvedValue(configuration(owned));
  mockPost.mockResolvedValue({ request: owned, launch_url: "https://t.me/NyxSetupBot?start=matching" });
  setup(undefined, "org-a");
  fireEvent.click(await screen.findByRole("button", { name: "Reopen Telegram" }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith("https://t.me/NyxSetupBot?start=matching"));
  expect(mockPost.mock.calls[0]?.[0]).toContain(`${request.id}/launch`);
});

it("rejects a mismatched owner returned by a new request before handoff or completion", async () => {
  mockGet.mockResolvedValue(configuration(null));
  mockPost.mockResolvedValue({ request, launch_url: "https://t.me/NyxSetupBot?start=wrong" });
  const orgId = "11111111-1111-4111-8111-111111111111";
  const view = setup(undefined, orgId);
  fireEvent.click(await screen.findByRole("button", { name: "Continue in Telegram" }));
  await screen.findByText(/belongs to a different account or organization/);
  expect(mockPost).toHaveBeenCalledWith("/channel-bots/telegram-new", { label: "Support", target_org_id: orgId, auto_connect: true });
  expect(replace).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalled();
  expect(view.onStarted).not.toHaveBeenCalled();
  expect(view.onConnected).not.toHaveBeenCalled();
});

const closedSetup = {
  reason: "context_changed",
  message: "Review this saved setup in NyxID.",
  status_url: "https://app.nyxid.test/channel-bots?request_id=saved",
  new_setup_url: "https://app.nyxid.test/channel-bots",
  agent_url: null,
};

it("hides a foreign setup notice and recovery links in organization registration", async () => {
  mockGet.mockResolvedValue(configuration({ ...recoverable, setup_notice: closedSetup }));
  setup(request.id, "org-a");
  expect(await screen.findByText(/belongs to a different account or organization/)).toHaveAttribute("role", "status");
  expect(screen.queryByText(closedSetup.message)).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Check status" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Open creation form" })).not.toBeInTheDocument();
});

it("blocks starting organization setup when a foreign request enters an invalidated cache before render", async () => {
  mockGet.mockResolvedValue(configuration(null));
  const view = setup(undefined, "org-a");
  const start = await screen.findByRole("button", { name: "Continue in Telegram" });
  act(() => {
    view.client.setQueryData(["telegram-new", mockActor.id, undefined, undefined], configuration(request));
    void view.client.invalidateQueries({ queryKey: ["telegram-new"], refetchType: "none" });
    fireEvent.click(start);
  });
  expect(window.open).not.toHaveBeenCalled();
  expect(mockPost).not.toHaveBeenCalled();
});

it.each(["cancel", "connect"])("permits %s on a matching organization request while recovery configuration is invalidated", async (action) => {
  const owned = { ...ready, owner_user_id: "org-a", auto_connect: false };
  mockGet.mockResolvedValue(configuration(owned));
  mockDelete.mockResolvedValue(undefined);
  mockPost.mockResolvedValue({ ...owned, status: "connected", channel_bot_id: "saved-bot" });
  const view = setup(undefined, "org-a");
  const button = await screen.findByRole("button", { name: action === "cancel" ? "Cancel setup" : "Finish saved connection" });
  act(() => {
    void view.client.invalidateQueries({ queryKey: ["telegram-new"], refetchType: "none" });
    fireEvent.click(button);
  });
  if (action === "cancel") {
    await waitFor(() => expect(mockDelete).toHaveBeenCalledWith(`/channel-bots/telegram-new/requests/${request.id}`));
    await waitFor(() => expect(view.onCancelled).toHaveBeenCalledOnce());
  } else {
    await waitFor(() => expect(mockPost).toHaveBeenCalledWith(`/channel-bots/telegram-new/requests/${request.id}/connect`, {
      telegram_bot_id: owned.telegram_bot_id, revision: owned.revision,
    }));
    await waitFor(() => expect(view.onConnected).toHaveBeenCalledWith("saved-bot", owned.bot_username));
  }
});

it.each(["polled notice", "returned notice", "returned refusal", "failed refresh", "different request", "polled destination", "returned destination", "returned request", "returned revision", "returned expiry", "returned status"])(
  "suppresses an outstanding creation form after %s",
  async (change) => {
    mockGet.mockResolvedValue(configuration(recoverable));
    let settle: (value: unknown) => void = () => {};
    mockPost.mockReturnValue(new Promise((resolve) => { settle = resolve; }));
    const view = setup(request.id);
    await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
    if (change === "polled notice") {
      mockGet.mockResolvedValue(configuration({ ...recoverable, setup_notice: closedSetup }));
      await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
    } else if (change === "polled destination") {
      mockGet.mockResolvedValue(configuration({ ...recoverable, owner_user_id: "different-owner" }));
      await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
    } else if (change === "failed refresh") {
      mockGet.mockRejectedValue(new Error("Progress unavailable"));
    } else if (change === "different request") {
      const other = { ...recoverable, id: "c7235ce6-7b7b-409a-b13a-7b6b5d6c3a9a" };
      mockGet.mockResolvedValue(configuration(other));
      view.rerender(<QueryClientProvider client={view.client}><TelegramNew label="Other setup" orgId={null} requestId={other.id} onConnected={view.onConnected} /></QueryClientProvider>);
      await waitFor(() => expect(mockGet).toHaveBeenCalledWith(`/channel-bots/telegram-new?request_id=${other.id}`));
    }
    await act(async () => settle({
      request: {
        ...recoverable,
        ...(change === "returned notice" ? { setup_notice: closedSetup } : {}),
        ...(change === "returned refusal" ? { can_open_creation_form: false } : {}),
        ...(change === "returned destination" ? { owner_user_id: "different-owner" } : {}),
        ...(change === "returned request" ? { id: "c7235ce6-7b7b-409a-b13a-7b6b5d6c3a9a" } : {}),
        ...(change === "returned revision" ? { revision: recoverable.revision + 1 } : {}),
        ...(change === "returned expiry" ? { expires_at: new Date(Date.now() - 1000).toISOString() } : {}),
        ...(change === "returned status" ? { status: "ready" } : {}),
      },
      creation_url: creationUrl,
    }));
    expect(replace).not.toHaveBeenCalled();
    expect(close).toHaveBeenCalledOnce();
    expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument();
    expect(mockPost).toHaveBeenCalledExactlyOnceWith(`/channel-bots/telegram-new/requests/${request.id}/creation-link`);
    expect(view.onStarted).not.toHaveBeenCalled();
  },
);

it("discards a cached form after failed progress and requires fresh issuance after reads recover", async () => {
  vi.mocked(window.open).mockReturnValue(null);
  mockGet.mockResolvedValue(configuration(recoverable));
  mockPost.mockResolvedValue({ request: recoverable, creation_url: creationUrl });
  const view = setup(request.id);
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toBeVisible();
  mockGet.mockRejectedValue(new Error("Progress unavailable"));
  await user.click(screen.getByRole("button", { name: "Check progress" }));
  expect(await screen.findByText("Progress unavailable")).toBeVisible();
  expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument();
  mockGet.mockResolvedValue(configuration(recoverable));
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toBeVisible();
  expect(mockPost.mock.calls).toEqual(Array(2).fill([`/channel-bots/telegram-new/requests/${request.id}/creation-link`]));
  expect(view.onStarted).not.toHaveBeenCalled();
});

it("does not restore a cached form after switching away from and back to the saved request", async () => {
  vi.mocked(window.open).mockReturnValue(null);
  mockGet.mockImplementation(async (path: string) => configuration({ ...recoverable,
    id: new URL(`https://app.nyxid.test${path}`).searchParams.get("request_id") ?? request.id,
  }));
  mockPost.mockResolvedValue({ request: recoverable, creation_url: creationUrl });
  const view = setup(request.id);
  await userEvent.setup().click(await screen.findByRole("button", { name: "Open creation form" }));
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toBeVisible();
  for (const id of ["c7235ce6-7b7b-409a-b13a-7b6b5d6c3a9a", request.id]) {
    view.rerender(<QueryClientProvider client={view.client}><TelegramNew label="Support" orgId={null} requestId={id} onConnected={view.onConnected} /></QueryClientProvider>);
    await screen.findByRole("button", { name: "Open creation form" });
    expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument();
  }
  expect(mockPost).toHaveBeenCalledTimes(1);
});

it("uses the current manager after a same-request rename, preserving the selected username and encoded label", async () => {
  vi.mocked(window.open).mockReturnValue(null);
  const saved = { ...recoverable, label: "Support & 你好 /?#", username_suggestions: usernames };
  const response = {
    request: saved,
    creation_url: `https://t.me/newbot/NyxSetupBot/${usernames[0]}?name=${encodeURIComponent(saved.label)}`,
    username_suggestions: usernames.map((username) => ({ username,
      creation_url: `https://t.me/newbot/NyxSetupBot/${username}?name=${encodeURIComponent(saved.label)}`,
    })),
  };
  mockGet.mockResolvedValue(configuration(saved));
  mockPost.mockResolvedValue(response);
  const view = setup(request.id);
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: `Use ${usernames[1]}` }));
  const oldUrl = response.username_suggestions[1]!.creation_url;
  expect(await screen.findByRole("link", { name: "Open Telegram creation form" })).toHaveAttribute("href", oldUrl);

  mockGet.mockResolvedValue({ ...configuration(saved), manager_username: "RenamedSetupBot" });
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  const currentUrl = oldUrl.replace("/NyxSetupBot/", "/RenamedSetupBot/");
  await waitFor(() => expect(screen.getByRole("link", { name: "Open Telegram creation form" })).toHaveAttribute("href", currentUrl));
  expect(new URL(currentUrl).searchParams.get("name")).toBe(saved.label);
  vi.mocked(window.open).mockReturnValue({ opener: null, closed: false, location: { replace }, close } as unknown as Window);
  // Even an issuance response produced before the rename uses the current config.
  await user.click(screen.getByRole("button", { name: `Use ${usernames[1]}` }));
  expect(replace).toHaveBeenCalledExactlyOnceWith(currentUrl);
  expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toHaveAttribute("href", oldUrl);

  mockGet.mockResolvedValue({ ...configuration(saved), manager_username: null });
  await act(() => view.client.invalidateQueries({ queryKey: ["telegram-new"] }));
  await waitFor(() => expect(screen.queryByRole("link", { name: "Open Telegram creation form" })).not.toBeInTheDocument());
  expect(screen.getByRole("button", { name: "Open creation form" })).toBeDisabled();
  expect(view.onStarted).not.toHaveBeenCalled();
  expect(view.onCancelled).not.toHaveBeenCalled();
  expect(mockPost.mock.calls).toEqual(Array(2).fill([`/channel-bots/telegram-new/requests/${request.id}/creation-link`]));
});

it.each(["waiting_telegram", "waiting_consent", "ready", "provisioning", "connected", "cancelled", "expired", "suspended", "notice", "not allowed", "deadline"])(
  "does not offer alternate-client recovery for %s",
  async (state) => {
    const saved = {
      ...recoverable,
      ...(state === "notice" ? { setup_notice: closedSetup }
        : state === "not allowed" ? { can_open_creation_form: false }
          : state === "deadline" ? { expires_at: new Date(Date.now() - 1000).toISOString() }
            : { status: state as TelegramNewRequest["status"] }),
    };
    mockGet.mockResolvedValue(configuration(saved));
    setup(request.id);
    await waitFor(() => expect(screen.queryByText("Checking Telegram setup…")).not.toBeInTheDocument());
    expect(screen.queryByText(/same Telegram account on an up-to-date/)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open creation form" })).not.toBeInTheDocument();
    expect(mockPost).not.toHaveBeenCalled();
  },
);
