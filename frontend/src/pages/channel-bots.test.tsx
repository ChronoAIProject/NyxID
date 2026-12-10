import { platformFixtures } from "@/test/fixtures/channel-platforms";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { get, orgId, setup } from "./channel-bots.test.setup";

it("defaults to all bots, narrows by owner, and creates personal bots from View all", async () => {
  const user = userEvent.setup();
  await setup("/channel-bots");
  const scope = screen.getByRole("combobox", { name: "Scope" });
  expect(scope).toHaveValue("all");
  await waitFor(() => expect(get).toHaveBeenCalledWith("/channel-bots?scope=all"));
  await user.selectOptions(scope, "");
  expect(within(scope).getByRole("option", { selected: true })).toHaveTextContent("User");
  await waitFor(() => expect(get).toHaveBeenCalledWith("/channel-bots?scope=user"));
  await user.selectOptions(scope, orgId);
  await waitFor(() => expect(get).toHaveBeenCalledWith(`/channel-bots?org_id=${orgId}`));
  await user.selectOptions(scope, "all");
  const deviceScope = screen.getByRole("combobox", { name: "Device channel scope" });
  expect(deviceScope).toHaveValue("");
  await user.selectOptions(deviceScope, orgId);
  await waitFor(() => expect(get).toHaveBeenCalledWith(`/channel-conversations?org_id=${orgId}`));
  expect(scope).toHaveValue("all");
  await user.click(screen.getByRole("button", { name: "Add Bot" }));
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByRole("combobox", { name: "Scope" })).toHaveValue("");
  expect(dialog.queryByRole("option", { name: "View all" })).not.toBeInTheDocument();
});

it("identifies personal and organization owners in the combined list", async () => {
  const user = userEvent.setup();
  const fallbackGet = get.getMockImplementation()!;
  get.mockImplementation(async (path: string) => {
    if (path === "/channel-bots?scope=all") return {
      bots: [
        { id: "personal-bot", label: "Personal bot", user_id: "actor-1" },
        { id: "org-bot", label: "Support bot", user_id: orgId },
      ].map((bot) => ({
        ...bot,
        platform: "telegram",
        platform_bot_username: "bot",
        credential_source: "user",
        status: "active",
        is_active: true,
        webhook_registered: true,
        created_at: "2026-09-16T10:00:00Z",
      })),
      total: 2,
    };
    return fallbackGet(path);
  });
  await setup("/channel-bots");
  await screen.findAllByText("Support bot");
  await user.click(screen.getByRole("button", { name: "Table view" }));
  expect(within(screen.getByRole("row", { name: /Personal bot/ }))
    .getByRole("cell", { name: "User" })).toBeInTheDocument();
  expect(within(screen.getByRole("row", { name: /Support bot/ }))
    .getByRole("cell", { name: "Support team" })).toBeInTheDocument();
});

it("shows Discord Gateway states in rows and cards while preserving webhook and polling labels", async () => {
  const user = userEvent.setup();
  const fallbackGet = get.getMockImplementation()!;
  const states = ["connected", "connecting", "disconnected", "waiting_capacity", undefined];
  const discordBots = states.map((gateway_state) => ({
    id: `discord-${gateway_state ?? "unknown"}`, platform: "discord",
    label: `Discord ${gateway_state ?? "unknown"} bot`, gateway_state,
    webhook_registered: false,
  }));
  get.mockImplementation(async (path: string) => {
    if (path === "/channel-platforms") return {
      platforms: platformFixtures.map((platform) => platform.platform === "x" ? {
        ...platform, registration: { ...platform.registration, webhook_ingestion: false },
      } : platform),
    };
    if (path === "/channel-bots?scope=all") return {
      bots: [
        ...discordBots,
        { id: "registered", platform: "telegram", label: "Registered Telegram bot", webhook_registered: true },
        { id: "unregistered", platform: "telegram", label: "Unregistered Telegram bot", webhook_registered: false },
        { id: "polling", platform: "x", label: "Polling X bot", webhook_registered: false },
      ].map((bot) => ({
        ...bot, user_id: "actor-1", platform_bot_username: "bot", status: "active",
        is_active: true, created_at: "2026-09-16T10:00:00Z",
      })), total: 8,
    };
    return fallbackGet(path);
  });
  await setup("/channel-bots");
  await screen.findAllByText("Discord connected bot");
  await user.click(screen.getByRole("button", { name: "Grid view" }));
  for (const bot of discordBots) {
    for (const label of screen.getAllByText(bot.label)) {
      const card = within(label.closest('[role="button"]') as HTMLElement);
      expect(card.getByText(bot.gateway_state ? `Gateway ${bot.gateway_state}` : "Gateway")).toBeInTheDocument();
      expect(card.queryByText("No webhook")).not.toBeInTheDocument();
    }
  }
  expect(screen.getAllByText("Webhook registered").length).toBeGreaterThan(0);
  expect(screen.getAllByText("No webhook").length).toBeGreaterThan(0);
  await user.click(screen.getByRole("button", { name: "Table view" }));
  expect(screen.getByRole("columnheader", { name: "Ingestion" })).toBeInTheDocument();
  for (const bot of discordBots) {
    const row = screen.getByRole("row", { name: new RegExp(bot.label) });
    expect(within(row).getByText(bot.gateway_state ? `Gateway ${bot.gateway_state}` : "Gateway")).toBeInTheDocument();
    expect(within(row).queryByText("Not registered")).not.toBeInTheDocument();
    expect(Boolean(row.querySelector("svg.text-success"))).toBe(bot.gateway_state === "connected");
  }
  expect(within(screen.getByRole("row", { name: /Registered Telegram bot/ })).getByText("Registered")).toBeInTheDocument();
  expect(within(screen.getByRole("row", { name: /Unregistered Telegram bot/ })).getByText("Not registered")).toBeInTheDocument();
  expect(within(screen.getByRole("row", { name: /Polling X bot/ })).getByText("Polling")).toBeInTheDocument();
});
