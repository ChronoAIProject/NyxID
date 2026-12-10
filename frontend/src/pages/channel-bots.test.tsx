import { platformFixtures } from "@/test/fixtures/channel-platforms";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { get, orgId, remove, setup } from "./channel-bots.test.setup";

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

const cardBots = [
  { id: "alerts-bot", label: "Alerts bot", openBy: "click", deleteBy: "click" },
  { id: "research-bot", label: "Research bot", openBy: "Enter", deleteBy: "Space" },
];

async function selectGridView(user: ReturnType<typeof userEvent.setup>) {
  const gridToggle = screen.queryByRole("button", { name: "Grid view", pressed: false });
  if (gridToggle) await user.click(gridToggle);
}

async function setupBotCards() {
  const user = userEvent.setup();
  const fallbackGet = get.getMockImplementation()!;
  get.mockImplementation(async (path: string) => {
    if (path === "/channel-bots?scope=all") {
      return {
        bots: cardBots.map(({ id, label }) => ({
          id,
          label,
          user_id: "actor-1",
          platform: "telegram",
          platform_bot_username: id,
          credential_source: "user",
          status: "active",
          is_active: true,
          webhook_registered: true,
          created_at: "2026-09-16T10:00:00Z",
        })),
        total: cardBots.length,
      };
    }
    return fallbackGet(path);
  });
  const view = await setup("/channel-bots");
  await screen.findAllByText(cardBots[0]!.label);
  await selectGridView(user);
  return { ...view, user };
}

it("gives bot cards named details links independent of delete buttons", async () => {
  await setupBotCards();
  const interactive = 'a[href], button, input, select, textarea, [role="button"], [role="link"], [tabindex]';
  for (const bot of cardBots) {
    const links = screen.getAllByRole("link", { name: `View details for ${bot.label}` });
    expect(links).toHaveLength(2);
    for (const link of links) {
      expect(link).toHaveAttribute("href", `/channel-bots/${bot.id}`);
      expect(within(link).getByText(bot.label)).toBeInTheDocument();
      expect(link.querySelector(interactive)).toBeNull();

      const card = link.parentElement!;
      const deleteButton = within(card).getByRole("button", { name: `Delete ${bot.label}` });
      expect(deleteButton.parentElement).toBe(card);
      expect(link.nextElementSibling).toBe(deleteButton);
      expect(card.closest(interactive)).toBeNull();
    }
  }
});

it.each(cardBots)(
  "opens the selected bot from its card details link by $openBy",
  async (bot) => {
    const { router, user } = await setupBotCards();
    const link = screen.getAllByRole("link", { name: `View details for ${bot.label}` })[0]!;
    if (bot.openBy === "click") {
      await user.click(within(link).getByText(bot.label));
    } else {
      link.focus();
      await user.keyboard("{Enter}");
    }
    expect(await screen.findByRole("heading", { name: "Bot details" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe(`/channel-bots/${bot.id}`);
    expect(screen.queryByRole("dialog", { name: "Delete Channel Bot" })).not.toBeInTheDocument();
    expect(remove).not.toHaveBeenCalled();
  },
);

it.each(cardBots)(
  "opens only delete confirmation from the separate card delete control by $deleteBy",
  async (bot) => {
    const { router, user } = await setupBotCards();
    remove.mockResolvedValue(undefined);
    const deleteButton = screen.getAllByRole("button", { name: `Delete ${bot.label}` })[0]!;
    if (bot.deleteBy === "click") {
      await user.click(deleteButton);
    } else {
      const link = screen.getAllByRole("link", { name: `View details for ${bot.label}` })[0]!;
      link.focus();
      await user.tab();
      expect(deleteButton).toHaveFocus();
      await user.keyboard(" ");
    }
    const dialog = await screen.findByRole("dialog", { name: "Delete Channel Bot" });
    expect(router.state.location.pathname).toBe("/channel-bots");
    expect(remove).not.toHaveBeenCalled();

    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(dialog).not.toBeInTheDocument());
    expect(router.state.location.pathname).toBe("/channel-bots");
    expect(remove).not.toHaveBeenCalled();

    await user.click(deleteButton);
    const confirmation = await screen.findByRole("dialog", { name: "Delete Channel Bot" });
    await user.click(within(confirmation).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(confirmation).not.toBeInTheDocument());
    expect(remove).toHaveBeenCalledExactlyOnceWith(`/channel-bots/${bot.id}`);
    expect(router.state.location.pathname).toBe("/channel-bots");
  },
);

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
  await selectGridView(user);
  for (const bot of discordBots) {
    for (const link of screen.getAllByRole("link", { name: `View details for ${bot.label}` })) {
      const card = within(link);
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
