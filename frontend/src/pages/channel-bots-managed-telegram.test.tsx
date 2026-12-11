import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { get, orgId, post, remove, request, root, setup, telegramSetup, useOrgs } from "./channel-bots.test.setup";

it("persists a draft from the shared modal fields with replacement navigation and restores it on remount", async () => {
  const user = userEvent.setup();
  const view = await setup();
  const dialog = within(await screen.findByRole("dialog"));
  const label = dialog.getByLabelText("Label", { exact: true });
  await waitFor(() => expect(label).toBeEnabled());
  await user.type(label, "Draft support");
  await user.selectOptions(
    dialog.getByRole("combobox", { name: "Scope" }),
    orgId,
  );
  await waitFor(() =>
    expect(view.router.state.location.search).toEqual({
      connect: "telegram-new",
      label: "Draft support",
      target_org_id: orgId,
    }),
  );
  expect(view.history.length).toBe(1);
  const url = view.router.state.location.href;
  view.unmount();
  view.client.clear();
  await setup(url);
  const resumed = within(await screen.findByRole("dialog"));
  expect(resumed.getByLabelText("Label", { exact: true })).toHaveValue(
    "Draft support",
  );
  expect(resumed.getByRole("combobox", { name: "Scope" })).toHaveValue(orgId);
  expect(
    screen.getByRole("heading", {
      name: "Channel Bots",
      hidden: true,
    }),
  ).toBeInTheDocument();
  expect(
    get.mock.calls.some(([path]) => path.includes("managed-onboarding")),
  ).toBe(false);
});

it.each([orgId, "actor-1"])(
  "restores request_id and locks the server-saved label and owner %s over URL drafts",
  async (owner) => {
    telegramSetup.saved = { ...request, owner_user_id: owner };
    const view = await setup(
      `/channel-bots?connect=telegram-new&label=Stale&target_org_id=${orgId}&request_id=${request.id}`,
    );
    const dialog = within(await screen.findByRole("dialog"));
    await waitFor(() =>
      expect(dialog.getByLabelText("Label", { exact: true })).toHaveValue(
        request.label,
      ),
    );
    expect(dialog.getByLabelText("Label", { exact: true })).toBeDisabled();
    expect(dialog.getByRole("combobox", { name: "Scope" })).toHaveValue(
      owner === orgId ? orgId : "",
    );
    expect(dialog.getByRole("combobox", { name: "Scope" })).toBeDisabled();
    expect(
      dialog.getByText(/To change them, choose Cancel setup/),
    ).toBeVisible();
    expect(get).toHaveBeenCalledWith(`${root}?request_id=${request.id}`);
    await waitFor(() =>
      expect(view.router.state.location.search).toEqual({
        connect: "telegram-new",
        label: request.label,
        target_org_id: owner === orgId ? orgId : undefined,
        request_id: request.id,
      }),
    );
    expect(post).not.toHaveBeenCalled();
  },
);

it("records a started request without putting its launch challenge in the URL", async () => {
  post.mockImplementation(async () => {
    telegramSetup.saved = request;
    return {
      request,
      launch_url: "https://t.me/NyxSetupBot?start=private-challenge",
    };
  });
  const user = userEvent.setup();
  const view = await setup(
    `/channel-bots?connect=telegram-new&label=Saved%20support&target_org_id=${orgId}`,
  );
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(
    await dialog.findByRole("button", { name: "Continue in Telegram" }),
  );
  await waitFor(() =>
    expect(view.router.state.location.search.request_id).toBe(request.id),
  );
  expect(post).toHaveBeenCalledExactlyOnceWith(root, {
    label: request.label,
    target_org_id: orgId,
    auto_connect: true,
  });
  expect(view.router.state.location.href).not.toContain("challenge");
  expect(dialog.getByLabelText("Label", { exact: true })).toBeDisabled();
});

it("dismisses without cancelling or reopening, then resumes through a later search change", async () => {
  telegramSetup.saved = request;
  const user = userEvent.setup();
  const view = await setup();
  await screen.findByText(/To change them, choose Cancel setup/);
  await user.click(
    within(screen.getByRole("dialog")).getByRole("button", { name: "Close" }),
  );
  await waitFor(() =>
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
  );
  expect(view.router.state.location.search.connect).toBeUndefined();
  expect(view.router.state.location.search.request_id).toBe(request.id);
  await act(() =>
    view.client.invalidateQueries({ queryKey: ["telegram-new"] }),
  );
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(remove).not.toHaveBeenCalled();
  await user.click(
    screen.getByRole("button", { name: "Resume Telegram setup" }),
  );
  const dialog = within(await screen.findByRole("dialog"));
  await waitFor(() =>
    expect(dialog.getByLabelText("Label", { exact: true })).toHaveValue(
      request.label,
    ),
  );
  expect(remove).not.toHaveBeenCalled();
  expect(post).not.toHaveBeenCalled();
});

it("only Cancel setup cancels the request, removes request_id, and unlocks the shared fields", async () => {
  telegramSetup.saved = request;
  remove.mockImplementation(async () => {
    telegramSetup.saved = null;
  });
  const user = userEvent.setup();
  const view = await setup(
    `/channel-bots?connect=telegram-new&request_id=${request.id}`,
  );
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(await dialog.findByRole("button", { name: "Cancel setup" }));
  await waitFor(() =>
    expect(dialog.getByLabelText("Label", { exact: true })).toBeEnabled(),
  );
  expect(dialog.getByRole("combobox", { name: "Scope" })).toBeEnabled();
  expect(dialog.getByLabelText("Label", { exact: true })).toHaveValue(
    request.label,
  );
  await waitFor(() =>
    expect(view.router.state.location.search.request_id).toBeUndefined(),
  );
  expect(view.router.state.location.search.connect).toBe("telegram-new");
  expect(remove).toHaveBeenCalledExactlyOnceWith(
    `${root}/requests/${request.id}`,
  );
});

it("follows a completed request_id to bot details and closes the modal", async () => {
  telegramSetup.saved = {
    ...request,
    status: "connected",
    channel_bot_id: "connected-bot",
    bot_username: "SupportBot",
    telegram_bot_id: "900",
  };
  const view = await setup(
    `/channel-bots?connect=telegram-new&request_id=${request.id}`,
  );
  await screen.findByRole("heading", { name: "Bot details" });
  expect(view.router.state.location.pathname).toBe(
    "/channel-bots/connected-bot",
  );
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(get).toHaveBeenCalledWith(`${root}?request_id=${request.id}`);
  expect(post).not.toHaveBeenCalled();
});

it("shows the manager configuration message inside the modal without managed onboarding", async () => {
  telegramSetup.available = false;
  await setup();
  const dialog = within(await screen.findByRole("dialog"));
  expect(
    await dialog.findByText(
      /An administrator needs to configure a manager bot/,
    ),
  ).toBeVisible();
  expect(
    get.mock.calls.some(([path]) => path.includes("managed-onboarding")),
  ).toBe(false);
  expect(dialog.queryByLabelText("Bot token")).not.toBeInTheDocument();
});

it("locks the destination and label while the start request is still being saved", async () => {
  let finish!: () => void;
  post.mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = () => {
          telegramSetup.saved = request;
          resolve({
            request,
            launch_url: "https://t.me/NyxSetupBot?start=private-challenge",
          });
        };
      }),
  );
  const user = userEvent.setup();
  await setup(
    `/channel-bots?connect=telegram-new&label=Saved&target_org_id=${orgId}`,
  );
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(
    await dialog.findByRole("button", { name: "Continue in Telegram" }),
  );
  try {
    expect(dialog.getByLabelText("Label", { exact: true })).toBeDisabled();
    expect(dialog.getByRole("combobox", { name: "Scope" })).toBeDisabled();
  } finally {
    await act(async () => finish());
  }
});

it("does not reopen a dismissed modal when a slow cancellation completes", async () => {
  telegramSetup.saved = request;
  let finish!: () => void;
  remove.mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = () => {
          telegramSetup.saved = null;
          resolve({});
        };
      }),
  );
  const user = userEvent.setup();
  const view = await setup(
    `/channel-bots?connect=telegram-new&request_id=${request.id}`,
  );
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(await dialog.findByRole("button", { name: "Cancel setup" }));
  await user.click(dialog.getByRole("button", { name: "Close" }));
  await waitFor(() =>
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
  );
  await act(async () => finish());
  await waitFor(() => expect(view.client.isMutating()).toBe(0));
  expect(view.router.state.location.search.connect).toBeUndefined();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(remove).toHaveBeenCalledExactlyOnceWith(
    `${root}/requests/${request.id}`,
  );
});

it("honors a later Telegram entry while the Add Bot dialog is already open", async () => {
  const user = userEvent.setup();
  const view = await setup("/channel-bots");
  await user.click(screen.getByRole("button", { name: "Add Bot" }));
  expect(
    within(await screen.findByRole("dialog")).getByLabelText("Bot token"),
  ).toBeVisible();
  await act(() =>
    view.router.navigate({
      to: "/channel-bots",
      search: {
        connect: "telegram-new",
        label: "Incoming draft",
        target_org_id: orgId,
      },
    }),
  );
  const dialog = within(screen.getByRole("dialog"));
  expect(
    await dialog.findByRole("button", { name: "Continue in Telegram" }),
  ).toBeVisible();
  expect(dialog.getByLabelText("Label", { exact: true })).toHaveValue(
    "Incoming draft",
  );
  expect(dialog.getByRole("combobox", { name: "Scope" })).toHaveValue(orgId);
});

it("a slow start finishing after dismissal stays saved without reopening or cancelling", async () => {
  let finish!: () => void;
  post.mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = () => {
          telegramSetup.saved = request;
          resolve({
            request,
            launch_url: "https://t.me/NyxSetupBot?start=private-challenge",
          });
        };
      }),
  );
  const user = userEvent.setup();
  const view = await setup(
    `/channel-bots?connect=telegram-new&label=Saved&target_org_id=${orgId}`,
  );
  const dialog = within(await screen.findByRole("dialog"));
  await user.click(
    await dialog.findByRole("button", { name: "Continue in Telegram" }),
  );
  await user.keyboard("{Escape}");
  await waitFor(() =>
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
  );
  await act(async () => finish());
  await waitFor(() => expect(view.client.isMutating()).toBe(0));
  expect(view.router.state.location.search.connect).toBeUndefined();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(remove).not.toHaveBeenCalled();
  await user.click(
    await screen.findByRole("button", { name: "Resume Telegram setup" }),
  );
  expect(
    within(await screen.findByRole("dialog")).getByLabelText("Label", {
      exact: true,
    }),
  ).toHaveValue(request.label);
  expect(post).toHaveBeenCalledTimes(1);
});

it("starts managed Telegram from a plain link with one click and no required edits", async () => {
  useOrgs.mockReturnValue({ data: [], isError: false });
  post.mockImplementation(async () => {
    telegramSetup.saved = { ...request, owner_user_id: "actor-1", label: "Telegram bot" };
    return { request: telegramSetup.saved, launch_url: "https://t.me/NyxSetupBot?start=fixture" };
  });
  const user = userEvent.setup();
  const view = await setup("/channel-bots/connect/telegram-new");
  const submit = await screen.findByRole("button", { name: "Continue in Telegram" });
  expect(submit).toBeEnabled();
  expect(screen.queryByRole("list", { name: "Telegram setup steps" })).not.toBeInTheDocument();
  await user.click(submit);
  await waitFor(() => expect(post).toHaveBeenCalledExactlyOnceWith(root, {
    label: "Telegram bot", target_org_id: undefined, auto_connect: true,
  }));
  expect(await screen.findByRole("button", { name: "Reopen Telegram" })).toBeVisible();
  expect(screen.queryByRole("button", { name: /Cancel/ })).not.toBeInTheDocument();
  expect(view.router.state.location.search.request_id).toBe(request.id);
});

it("keeps Telegram drafts on the dedicated page across reloads", async () => {
  const user = userEvent.setup();
  const view = await setup("/channel-bots/connect/telegram-new");
  const label = await screen.findByLabelText("Bot name", { exact: true });
  await waitFor(() => expect(label).toBeEnabled());
  await user.clear(label);
  await user.type(label, "Draft support");
  await user.selectOptions(screen.getByRole("combobox", { name: "Create for" }), orgId);
  await waitFor(() => expect(view.router.state.location.search).toEqual({ label: "Draft support", target_org_id: orgId }));
  expect(view.router.state.location.pathname).toBe("/channel-bots/connect/telegram-new");
  expect(view.history.length).toBe(1);
  const url = view.router.state.location.href;
  view.unmount();
  await setup(url);
  expect(await screen.findByLabelText("Bot name", { exact: true })).toHaveValue("Draft support");
  expect(screen.getByRole("combobox", { name: "Create for" })).toHaveValue(orgId);
});

it("restores a saved Telegram request on its dedicated page", async () => {
  telegramSetup.saved = { ...request };
  const view = await setup(`/channel-bots/connect/telegram-new?request_id=${request.id}`);
  const label = await screen.findByLabelText("Bot name", { exact: true });
  await waitFor(() => expect(label).toHaveValue(request.label));
  expect(label).toBeDisabled();
  expect(screen.getByRole("combobox", { name: "Create for" })).toHaveValue(orgId);
  expect(view.router.state.location.pathname).toBe("/channel-bots/connect/telegram-new");
  expect(view.router.state.location.search.request_id).toBe(request.id);
});

it("keeps managed Telegram completion in the connection wizard until the user continues", async () => {
  telegramSetup.saved = { ...request, status: "connected", channel_bot_id: "created-telegram", bot_username: "SupportBot" };
  const user = userEvent.setup();
  const view = await setup(`/channel-bots/connect/telegram-new?request_id=${request.id}`);
  expect(await screen.findByRole("heading", { name: "Your Telegram channel bot is created" })).toBeVisible();
  expect(view.router.state.location.pathname).toBe("/channel-bots/connect/telegram-new");
  expect(screen.queryByLabelText("Bot name")).not.toBeInTheDocument();

  await user.click(screen.getByRole("button", { name: "Open channel bot" }));
  await screen.findByRole("heading", { name: "Bot details" });
  expect(view.router.state.location.pathname).toBe("/channel-bots/created-telegram");
});
