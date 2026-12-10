import { platformFixture, platformFixtures } from "@/test/fixtures/channel-platforms";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { authState, get, orgId, post, setup, useOrgs } from "./channel-bots.test.setup";

it("re-seeds scope when reopening Add Bot after changing the list scope", async () => {
  const user = userEvent.setup();
  await setup("/channel-bots");
  await user.click(screen.getByRole("button", { name: "Add Bot" }));
  let dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByRole("combobox", { name: "Scope" })).toHaveValue("");
  await user.click(dialog.getByRole("button", { name: /^Cancel$/ }));
  await user.selectOptions(
    screen.getByRole("combobox", { name: "Scope" }),
    orgId,
  );
  await user.click(screen.getByRole("button", { name: "Add Bot" }));
  dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByRole("combobox", { name: "Scope" })).toHaveValue(orgId);
  await user.type(dialog.getByLabelText("Label", { exact: true }), "Org bot");
  await user.type(
    dialog.getByLabelText("Bot token", { exact: true }),
    "fixture-token",
  );
  post.mockResolvedValue({ id: "org-bot", platform_bot_username: "OrgBot" });
  await user.click(
    dialog.getByRole("button", { name: /^Add Bot$/ }),
  );
  expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform: "telegram",
    label: "Org bot",
    target_org_id: orgId,
    bot_token: "fixture-token",
  }, { authorityGuard: expect.any(Function) });
});


it.each(["lark", "feishu"])("registers %s with app credentials and no bot token input", async (platform) => {
  post.mockResolvedValue({ id: "app-bot", platform, status: "active" });
  const user = userEvent.setup();
  await setup(`/channel-bots?connect=${platform}`);
  const dialog = within(await screen.findByRole("dialog"));
  await dialog.findByLabelText("app_id");
  expect(dialog.queryByLabelText("Bot token")).not.toBeInTheDocument();
  await user.type(dialog.getByLabelText("Label", { exact: true }), "Support");
  await user.type(dialog.getByLabelText("app_id"), "cli_test");
  await user.type(dialog.getByLabelText("app_secret"), "app-secret");
  const submit = dialog.getByRole("button", { name: "Add Bot" });
  expect(submit).toBeDisabled();
  await user.type(dialog.getByLabelText("verification_token"), "verification-token");
  await waitFor(() => expect(submit).toBeEnabled());
  await user.click(submit);
  await waitFor(() => expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform, label: "Support", target_org_id: undefined,
    app_id: "cli_test", app_secret: "app-secret", verification_token: "verification-token",
  }, { authorityGuard: expect.any(Function) }));
});

it("renders and validates required secret fields from the catalog, including new fields", async () => {
  const getDefault = get.getMockImplementation()!;
  get.mockImplementation(async (path: string) => {
    if (path === "/channel-platforms") return { platforms: [{
      ...platformFixtures[0], display_name: "Catalog-defined Telegram",
      registration: { ...platformFixtures[0]!.registration, setup_instructions: ["Enable your workspace before connecting."], fields: [{
        name: "future_secret", label: "Workspace credential", secret: true, required: true,
        hint: "Copy the credential from workspace settings.",
        patchable: false, clearable: false, storage: "future_secret_encrypted", webhook_secret: false, platform_fallback: null,
      }] },
    }] };
    return getDefault(path);
  });
  post.mockResolvedValue({ id: "new-bot", platform: "telegram", status: "active" });
  const user = userEvent.setup();
  await setup("/channel-bots?connect=telegram");
  const dialog = within(await screen.findByRole("dialog"));
  const secret = await dialog.findByLabelText("Workspace credential");
  expect(secret).toHaveAttribute("type", "password");
  expect(dialog.getByText("Copy the credential from workspace settings.")).toBeVisible();
  expect(dialog.getByText("Enable your workspace before connecting.")).toBeVisible();
  expect(dialog.queryByLabelText("Bot token")).not.toBeInTheDocument();
  const submit = dialog.getByRole("button", { name: "Add Bot" });
  await user.type(dialog.getByLabelText("Label", { exact: true }), "Catalog bot");
  expect(submit).toBeDisabled();
  await user.type(secret, "private-field");
  await waitFor(() => expect(submit).toBeEnabled());
  await user.click(submit);
  await waitFor(() => expect(post).toHaveBeenCalledWith("/channel-bots", expect.objectContaining({ future_secret: "private-field", label: "Catalog bot" }), { authorityGuard: expect.any(Function) }));
});

it("generates shareable setup links for enabled catalog entries, including new platforms", async () => {
  const future = { ...platformFixture("future-chat"), display_name: "Future Chat" };
  get.mockResolvedValue({ platforms: [...platformFixtures, future, { ...platformFixture("disabled-chat"), enabled: false }] });
  const user = userEvent.setup();
  const clipboard = vi.spyOn(navigator.clipboard, "writeText");
  await setup("/channel-bots/connect");
  for (const platform of [...platformFixtures, future]) {
    expect(await screen.findByRole("link", { name: `Set up ${platform.display_name}` }))
      .toHaveAttribute("href", `/channel-bots/connect/${platform.platform}`);
  }
  expect(screen.queryByText("disabled-chat")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Copy Future Chat setup link" }));
  expect(clipboard).toHaveBeenCalledWith(`${window.location.origin}/channel-bots/connect/future-chat`);
  expect(post).not.toHaveBeenCalled();
});

it.each(platformFixtures)("opens a full setup page for $platform without a dialog or platform picker", async (platform) => {
  await setup(`/channel-bots/connect/${platform.platform}`);
  const title = platform.platform === "telegram"
    ? "Connect your Telegram bot"
    : `Create your ${platform.platform === "telegram-new" ? "Telegram" : platform.display_name} channel bot`;
  expect(await screen.findByRole("heading", { name: title })).toBeVisible();
  expect(await screen.findByLabelText("Bot name", { exact: true })).toBeVisible();
  expect(screen.getByRole("img", { name: /^NyxID connects to/ })).toBeVisible();
  expect(screen.queryByRole("list", { name: "Connection progress" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Cancel/ })).not.toBeInTheDocument();
  expect(screen.queryByText("How setup works")).not.toBeInTheDocument();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(screen.queryByRole("combobox", { name: "Platform" })).not.toBeInTheDocument();
  expect(post).not.toHaveBeenCalled();
});

it("does not render the connection page or fetch its catalog before sign-in", async () => {
  authState.isAuthenticated = false;
  await setup("/channel-bots/connect/telegram");
  expect(screen.queryByRole("main")).not.toBeInTheDocument();
  expect(get).not.toHaveBeenCalled();
});

it.each([[], [{ id: orgId, your_role: "member" }], [{ id: orgId, your_role: "viewer" }]])("hides ownership when Personal is the only eligible scope (%j)", async (...orgs) => {
  useOrgs.mockReturnValue({ data: orgs, isError: false });
  const user = userEvent.setup();
  post.mockResolvedValue({ id: "personal-bot", platform: "telegram", status: "active" });
  await setup("/channel-bots/connect/telegram?bot_token=fixture-token");
  expect(await screen.findByLabelText("Bot name")).toHaveValue("");
  expect(screen.queryByRole("combobox", { name: "Create for" })).not.toBeInTheDocument();
  const submit = screen.getByRole("button", { name: "Connect bot" });
  await waitFor(() => expect(submit).toBeEnabled());
  await user.click(submit);
  expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform: "telegram", label: "", bot_token: "fixture-token", target_org_id: undefined,
  }, { authorityGuard: expect.any(Function) });
});

it("shows ownership when an admin organization is available and preserves its prefill", async () => {
  await setup(`/channel-bots/connect/telegram?target_org_id=${orgId}`);
  expect(await screen.findByRole("combobox", { name: "Create for" })).toHaveValue(orgId);
});

it.each(["", "%20%20"])("leaves the Telegram bot name blank for label=%s", async (label) => {
  await setup(`/channel-bots/connect/telegram?label=${label}`);
  expect(await screen.findByLabelText("Bot name")).toHaveValue("");
  expect(screen.getByText("Optional. Leave blank to use the name from your bot token.")).toBeVisible();
});

const botFatherToken = "123456789:AAHfiqksKZ8WmR2zSjiQ7_v4TMAKdiHm9T0";

function mockTelegramProfile(label: string | null) {
  post.mockImplementation(async (path: string) => {
    if (path === "/channel-bots/telegram/profile")
      return { username: "acme_support_bot", display_name: label, label };
    return { id: "telegram-bot", platform: "telegram", status: "active", label: label ?? "Named bot" };
  });
}

it("fills a blank Telegram bot name from the pasted BotFather token", async () => {
  useOrgs.mockReturnValue({ data: [], isError: false });
  mockTelegramProfile("Acme Support");
  const user = userEvent.setup();
  await setup("/channel-bots/connect/telegram");
  await user.click(await screen.findByLabelText("Bot token"));
  await user.paste(botFatherToken);
  await waitFor(() => expect(screen.getByLabelText("Bot name")).toHaveValue("Acme Support"));
  expect(post).toHaveBeenCalledWith("/channel-bots/telegram/profile", { bot_token: botFatherToken });
  await user.click(screen.getByRole("button", { name: "Connect bot" }));
  await waitFor(() => expect(post).toHaveBeenLastCalledWith("/channel-bots", {
    platform: "telegram", label: "Acme Support", bot_token: botFatherToken, target_org_id: undefined,
  }, { authorityGuard: expect.any(Function) }));
});

it("never replaces a Telegram bot name supplied by the link or typed by the user", async () => {
  useOrgs.mockReturnValue({ data: [], isError: false });
  mockTelegramProfile("Acme Support");
  const user = userEvent.setup();
  await setup("/channel-bots/connect/telegram?label=Support%20desk");
  const name = await screen.findByLabelText("Bot name");
  expect(name).toHaveValue("Support desk");
  await user.click(screen.getByLabelText("Bot token"));
  await user.paste(botFatherToken);
  await waitFor(() => expect(post).toHaveBeenCalledWith("/channel-bots/telegram/profile", { bot_token: botFatherToken }));
  expect(name).toHaveValue("Support desk");
  await user.clear(name);
  await user.type(name, "Typed name");
  await user.click(screen.getByRole("button", { name: "Connect bot" }));
  await waitFor(() => expect(post).toHaveBeenLastCalledWith("/channel-bots", expect.objectContaining({ label: "Typed name" }), { authorityGuard: expect.any(Function) }));
});

it("does not look up partial Telegram tokens", async () => {
  useOrgs.mockReturnValue({ data: [], isError: false });
  mockTelegramProfile("Acme Support");
  const user = userEvent.setup();
  await setup("/channel-bots/connect/telegram");
  await user.type(await screen.findByLabelText("Bot token"), "12345");
  await new Promise((resolve) => setTimeout(resolve, 500));
  expect(post).not.toHaveBeenCalled();
});

it("keeps an explicitly selected organization visible when membership cannot be confirmed", async () => {
  useOrgs.mockReturnValue({ data: [], isError: true });
  await setup(`/channel-bots/connect/telegram?target_org_id=${orgId}`);
  expect(await screen.findByRole("combobox", { name: "Create for" })).toHaveValue(orgId);
});

it("registers a newly described platform on its dedicated page using catalog fields and instructions", async () => {
  const future = platformFixture("future-chat");
  get.mockResolvedValue({ platforms: [{ ...future, registration: { ...future.registration, setup_instructions: ["Enable your workspace before connecting."] } }] });
  post.mockResolvedValue({ id: "future-bot", platform: "future-chat", status: "active" });
  const user = userEvent.setup();
  const view = await setup(`/channel-bots/connect/future-chat?label=Team%20bot&target_org_id=${orgId}`);
  const secret = await screen.findByLabelText("Bot token");
  await user.click(screen.getByText("Setup instructions"));
  expect(screen.getByText("Enable your workspace before connecting.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Create channel bot" })).toBeDisabled();
  await user.type(secret, "fixture-token");
  await user.click(screen.getByRole("button", { name: "Create channel bot" }));
  expect(await screen.findByRole("heading", { name: "Your future-chat channel bot is created" })).toBeVisible();
  expect(view.router.state.location.pathname).toBe("/channel-bots/connect/future-chat");
  await user.click(screen.getByRole("button", { name: "Open channel bot" }));
  await screen.findByRole("heading", { name: "Bot details" });
  expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform: "future-chat", label: "Team bot", target_org_id: orgId, bot_token: "fixture-token",
  }, { authorityGuard: expect.any(Function) });
  expect(view.history.length).toBe(2);
});

it("shows one-time verification secrets on the full page until the user continues", async () => {
  post.mockResolvedValue({ id: "created-bot", platform: "telegram", webhook_url: "https://example.test/webhook", webhook_secret: "one-time-secret", webhook_secret_label: "Verify Token", setup_instructions: ["Save this token in the platform console."] });
  const user = userEvent.setup();
  const view = await setup("/channel-bots/connect/telegram?label=Support");
  await user.type(await screen.findByLabelText("Bot token"), "fixture-token");
  await user.click(screen.getByRole("button", { name: "Connect bot" }));
  expect(await screen.findByText("one-time-secret")).toBeVisible();
  expect(screen.getByText("Save this token in the platform console.")).toBeVisible();
  expect(view.router.state.location.pathname).toBe("/channel-bots/connect/telegram");
  expect(screen.queryByLabelText("Bot token")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Open channel bot" }));
  await screen.findByRole("heading", { name: "Bot details" });
  expect(view.router.state.location.pathname).toBe("/channel-bots/created-bot");
  expect(view.history.length).toBe(2);
});

it.each(["unknown-chat", "disabled-chat"])("does not offer creation for %s", async (platform) => {
  get.mockResolvedValue({ platforms: [{ ...platformFixture("disabled-chat"), enabled: false }] });
  await setup(`/channel-bots/connect/${platform}`);
  expect(await screen.findByRole("link", { name: "Choose another channel" })).toBeVisible();
  expect(screen.queryByLabelText("Bot name", { exact: true })).not.toBeInTheDocument();
  expect(post).not.toHaveBeenCalled();
});

it("retries catalog failures before displaying a setup form", async () => {
  get.mockRejectedValueOnce(new Error("Unavailable"));
  const user = userEvent.setup();
  await setup("/channel-bots/connect/discord");
  expect(await screen.findByText("Unable to load channel setup.")).toBeVisible();
  expect(screen.queryByLabelText("Bot name", { exact: true })).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByLabelText("public_key")).toBeVisible();
});

it("opens the selected channel's full page from the existing dialog", async () => {
  const user = userEvent.setup();
  const view = await setup(`/channel-bots?connect=discord&label=Support&target_org_id=${orgId}`);
  const dialog = within(await screen.findByRole("dialog"));
  await user.type(await dialog.findByLabelText("Bot token"), "private-token");
  await user.click(dialog.getByRole("link", { name: "Open full setup page" }));
  await screen.findByRole("heading", { name: "Create your discord channel bot" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(view.router.state.location.search).toEqual({ label: "Support", target_org_id: orgId });
  expect(screen.getByLabelText("Bot token")).toHaveValue("");
});

it("prefills credential fields from a URL, removes secrets from the address, and waits for submission", async () => {
  const user = userEvent.setup();
  post.mockResolvedValue({ id: "prefilled-bot", platform: "lark", status: "active" });
  const query = new URLSearchParams({ label: "Support", app_id: "90071992547409931234", app_secret: "secret+/=&value", verification_token: "verify-token", bot_token: "not-a-lark-field" });
  const view = await setup(`/channel-bots/connect/lark?${query}`);
  await waitFor(() => expect(screen.getByLabelText("app_secret")).toHaveValue("secret+/=&value"));
  expect(screen.getByLabelText("app_id")).toHaveValue("90071992547409931234");
  expect(screen.getByLabelText("verification_token")).toHaveValue("verify-token");
  expect(screen.getByLabelText("app_secret")).toHaveAttribute("type", "password");
  expect(post).not.toHaveBeenCalled();
  await waitFor(() => expect(view.router.state.location.search.app_secret).toBeUndefined());
  expect(view.router.state.location.search.verification_token).toBeUndefined();
  expect(view.history.length).toBe(1);
  const submit = screen.getByRole("button", { name: "Create channel bot" });
  await waitFor(() => expect(submit).toBeEnabled());
  await user.click(submit);
  await waitFor(() => expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform: "lark", label: "Support", target_org_id: undefined,
    app_id: "90071992547409931234", app_secret: "secret+/=&value", verification_token: "verify-token",
  }, { authorityGuard: expect.any(Function) }));
});

it("prefills future catalog fields without hardcoding query parameter names", async () => {
  const future = platformFixture("future-chat");
  get.mockResolvedValue({ platforms: [{ ...future, registration: { ...future.registration, fields: [
    { ...future.registration.fields[0]!, name: "field1", label: "Workspace", secret: false },
    { ...future.registration.fields[0]!, name: "field2", label: "Credential", secret: true },
  ] } }] });
  const user = userEvent.setup();
  post.mockResolvedValue({ id: "future-bot", platform: "future-chat", status: "active" });
  await setup("/channel-bots/connect/future-chat?label=Future&field1=team&field2=fixture-secret");
  await waitFor(() => expect(screen.getByLabelText("Workspace")).toHaveValue("team"));
  expect(screen.getByLabelText("Credential")).toHaveValue("fixture-secret");
  await user.click(screen.getByRole("button", { name: "Create channel bot" }));
  expect(post).toHaveBeenCalledExactlyOnceWith("/channel-bots", {
    platform: "future-chat", label: "Future", target_org_id: undefined, field1: "team", field2: "fixture-secret",
  }, { authorityGuard: expect.any(Function) });
});

it("validates invalid prefills and allows corrections before registration", async () => {
  const user = userEvent.setup();
  await setup("/channel-bots/connect/whatsapp?label=Support&bot_token=fixture-token&app_secret=fixture-secret&phone_number_id=not-numeric");
  await waitFor(() => expect(screen.getByLabelText("phone_number_id")).toHaveValue("not-numeric"));
  expect(screen.getByRole("button", { name: "Create channel bot" })).toBeDisabled();
  expect(post).not.toHaveBeenCalled();
  await user.clear(screen.getByLabelText("phone_number_id"));
  await user.type(screen.getByLabelText("phone_number_id"), "1234567");
  await waitFor(() => expect(screen.getByRole("button", { name: "Create channel bot" })).toBeEnabled());
});

it("shows prefilled manual credentials alongside an available managed connection", async () => {
  const getDefault = get.getMockImplementation()!;
  get.mockImplementation((path: string) => path.includes("managed-onboarding/whatsapp")
    ? Promise.resolve({ available: true, flow: "oauth_connection", provider_slug: "example" })
    : path === "/channel-platforms"
      ? Promise.resolve({ platforms: [{ ...platformFixtures.find((entry) => entry.platform === "whatsapp")!, managed_onboarding: { flow: "oauth_connection", provider: "example", bootstrap_fields: [], completion_fields: [] } }] })
      : getDefault(path));
  await setup("/channel-bots/connect/whatsapp?label=Support&bot_token=prefilled-token");
  expect(await screen.findByRole("button", { name: "Connect whatsapp account" })).toBeVisible();
  expect(screen.getByLabelText("Bot token")).toHaveValue("prefilled-token");
});
