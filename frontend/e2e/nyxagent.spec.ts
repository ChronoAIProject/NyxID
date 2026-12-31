import { test, expect, type Page } from "@playwright/test";
import {
  openAgentDetails,
  openAssistant,
  openThreads,
  sendMessage,
  stopButton,
  composerInput,
  conversationRow,
} from "./helpers";

// The Stop reset note (`contextResetCopy("stopped")` in nyxagent-transport.ts).
const RESET_NOTICE =
  "The turn was stopped, so the assistant continues in a fresh context with a recap. Check what the stopped turn finished before rerunning it.";
const GREETING = /^Good (morning|afternoon|evening), Dannick\. Here is what got done\.$/;

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [], connections: [], next_cursor: null } }));
});

function homeHeading(page: Page) {
  return page.getByRole("heading", { level: 1, name: GREETING });
}

function nav(page: Page) {
  return page.getByRole("navigation", { name: "Agents and conversations" });
}

async function saveAgentDetails(page: Page) {
  const sheet = page.getByRole("dialog", { name: "Agent details" });
  await sheet.getByRole("button", { name: "Save changes", exact: true }).click();
  const review = page.getByRole("dialog", { name: "Review changes" });
  await review.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(review).toHaveCount(0);
  await expect(sheet.getByRole("region", { name: "Unsaved changes" })).toHaveCount(0);
}

test("organization limit deep links focus the group and retain an at-cap creation draft", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.evaluate(async () => {
    const { authStore, router } = window.__nyxApp!;
    const user = authStore.getState().user!;
    authStore.getState().setUser({ ...user, capabilities: {
      ...user.capabilities!,
      enabled_features: [...user.capabilities!.enabled_features, "assistant:org-agents"],
    } });
    const client = window.__nyxQueryClient!;
    client.setQueryDefaults(["orgs"], { staleTime: Infinity });
    client.setQueryData(["orgs", "list"], [{ id: "org-0001", slug: "chronoai", display_name: "ChronoAI", your_role: "admin" }]);
    await router.navigate({ to: "/assistant", search: { mock: 1, panel: "nyxbot", panelTab: "tasks/organizations" } });
  });
  const panel = page.getByRole("dialog", { name: "Organization agents", exact: true });
  const heading = panel.getByRole("heading", { name: "Organization agents", exact: true });
  await expect(heading).toBeFocused();
  const limit = panel.getByRole("spinbutton", { name: "ChronoAI: Maximum live specialists", exact: true });
  await limit.fill("0");
  await panel.getByRole("button", { name: "Save changes", exact: true }).click();
  const review = page.getByRole("dialog", { name: "Review changes", exact: true });
  await expect(review).toContainText("ChronoAI");
  await review.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(review).toHaveCount(0);
  await expect(limit).toHaveValue("0");
  await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);

  await page.getByRole("button", { name: "Create new agent", exact: true }).click();
  await page.getByRole("menuitem", { name: "Organization agent", exact: true }).click();
  const creation = page.getByRole("dialog", { name: "New agent", exact: true });
  const name = creation.getByRole("textbox", { name: "Name", exact: true });
  const role = creation.getByRole("textbox", { name: "Role", exact: true });
  await name.fill("org-researcher");
  await role.fill("Research public issues");
  await expect(creation.getByText("Live specialists: 0 of 0", { exact: true })).toBeVisible();
  await expect(creation.getByRole("button", { name: "Create agent", exact: true })).toBeDisabled();
  const change = creation.getByRole("button", { name: "Change limit", exact: true });
  await change.click();
  await expect(heading).toBeFocused();
  await expect(limit).toHaveValue("0");
  const layers = await page.locator('[role="dialog"]').evaluateAll(elements => elements.map(element => ({
    name: element.getAttribute("aria-labelledby")?.split(" ").map(id => document.getElementById(id)?.textContent).join(" "),
    layer: Number(getComputedStyle(element).zIndex),
  })));
  expect(layers.find(layer => layer.name === "Organization agents")!.layer).toBeGreaterThan(layers.find(layer => layer.name === "New agent")!.layer);
  await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);
  await expect(change).toBeFocused();
  await expect(name).toHaveValue("org-researcher");
  await expect(role).toHaveValue("Research public issues");
  await expect(creation.getByRole("button", { name: "Create agent", exact: true })).toBeDisabled();
});

test("the home composer starts a NyxBot thread: durable reload, connect link, rename and delete", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(homeHeading(page)).toBeVisible();
  // Model routing is server-side: no profile selector.
  await expect(page.getByRole("combobox", { name: "Profile" })).toHaveCount(0);
  await expect(composerInput(page)).toHaveAttribute("data-placeholder", "Ask NyxBot to get something done");
  await sendMessage(page, "List connected services");
  await expect(page).toHaveURL(/c=nyxa-[a-f0-9]{32}/);
  await expect(page.getByLabel("Conversation controls").getByRole("heading", { name: "NyxBot", exact: true })).toBeVisible();
  const connect = page.getByRole("link", { name: "Connect GitHub" });
  await expect(connect).toBeVisible();
  await page.reload();
  await expect(connect).toHaveAttribute("rel", "noopener noreferrer");
  await openThreads(page);
  await conversationRow(page, "List connected services").hover();
  await page.getByRole("button", { name: "Options for List connected services" }).click();
  await page.getByRole("menuitem", { name: "Rename" }).click();
  await expect(page.getByRole("menu", { includeHidden: true })).toHaveCount(0);
  const rename = page.getByRole("form", { name: "Rename chat", exact: true });
  await rename.getByRole("textbox", { name: "Title", exact: true }).fill("Services overview");
  await rename.getByRole("button", { name: "Save", exact: true }).click();
  await expect(rename).toHaveCount(0);
  await expect(conversationRow(page, "Services overview")).toBeVisible();
  await conversationRow(page, "Services overview").hover();
  await page.getByRole("button", { name: "Options for Services overview" }).click();
  await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
  await expect(page.getByRole("menu", { includeHidden: true })).toHaveCount(0);
  await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
  await expect(page.getByRole("dialog", { includeHidden: true })).toHaveCount(0);
  await expect(conversationRow(page, "Services overview")).toHaveCount(0);
  // Deleting the open NyxBot thread returns to the home.
  await expect(homeHeading(page)).toBeVisible();
});

test("Stop and reload retain one inline reset note between the failed reply and next user message", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true, progressStallMs: 4000 } });
  await sendMessage(page, "Inspect my services");
  await expect(page).toHaveURL(/c=nyxa-/);
  await page.reload();
  await expect(stopButton(page)).toBeVisible();
  await stopButton(page).click();
  await expect(stopButton(page)).not.toBeVisible({ timeout: 6000 });
  const partial = page.getByText("Your connected services", { exact: true });
  const note = page.getByRole("note", { name: "Conversation context reset" });
  await expect(partial).toBeVisible();
  await expect(note).toHaveText(RESET_NOTICE);
  await expect(note).toHaveCount(1);
  await expect(composerInput(page)).toBeEnabled();
  await sendMessage(page, "Continue the inspection");
  await expect(note).toHaveCount(1);
  await expect(page.getByRole("link", { name: "Connect GitHub" })).toBeVisible({ timeout: 8000 });
  await page.reload();
  await expect(note).toHaveCount(1);
  // DOM order proves this is a transcript note, rather than a permanent top banner.
  await expect
    .poll(async () =>
      page.evaluate(() => {
        const note = document.querySelector(
          '[role="note"][aria-label="Conversation context reset"]',
        );
        const leaves = [...document.querySelectorAll("p, div")].filter(
          (element) => element.childElementCount === 0,
        );
        const failed = leaves.find((element) => element.textContent === "Your connected services");
        const next = leaves.find((element) => element.textContent === "Continue the inspection");
        return Boolean(
          note &&
          failed &&
          next &&
          failed.compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING &&
          note.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING,
        );
      }),
    )
    .toBe(true);
});

test("legacy chats are no longer listed with NyxAgent enabled", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(homeHeading(page)).toBeVisible();
  // The sidebar starts new NyxBot chats without listing retired conversations.
  await expect(nav(page).getByText("Chats", { exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New chat", exact: true })).toBeVisible();
  await expect(nav(page).getByRole("button", { name: "NyxBot — your personal agent" })).toBeVisible();

  // The workspace pages use the same NyxAgent sidebar.
  await page.getByRole("link", { name: "Plugins" }).click();
  await expect.poll(() => new URL(page.url()).pathname).toBe("/assistant/plugins");
  await expect(nav(page).getByRole("button", { name: /^researcher, specialist/ })).toBeVisible();
  await expect(nav(page).getByText("Chats", { exact: true })).toHaveCount(0);
});

test("images a tool returns show under the reply during the turn and after reload", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true, progressStallMs: 4000 } });
  await sendMessage(page, "Show the lobby camera");
  const image = page.getByRole("img", { name: "Image from lobby-camera__snapshot" });
  // The polled live turn carries the attachment before the reply settles.
  await expect(image).toBeVisible({ timeout: 6000 });
  await expect(page.getByText("Here is the latest lobby snapshot.")).toBeVisible({
    timeout: 8000,
  });
  await expect(image).toHaveJSProperty("naturalWidth", 1);
  await page.reload();
  await expect(page.getByText("Here is the latest lobby snapshot.")).toBeVisible();
  await expect(image).toBeVisible();
  await expect(image).toHaveJSProperty("naturalWidth", 1);
});

test("Home is the composer, what happened and what is next; the rest opens from the sidebar", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(homeHeading(page)).toBeVisible();
  const newChat = page.getByRole("button", { name: "New chat", exact: true });
  await expect(newChat).toHaveAttribute("aria-current", "page");
  const main = page.getByRole("main");
  await expect(main.getByRole("heading", { level: 2 })).toHaveText(["While you were away", "What's next"]);
  await expect(main.locator("[data-home-dither]")).toHaveCount(1);
  const away = page.getByRole("region", { name: "While you were away" });
  await expect(away).toContainText("researcher");
  await expect(away).toContainText("Found 3 urgent issues: #12, #15 and #18.");
  await expect(page.getByRole("region", { name: "What's next" }).getByRole("link", { name: "All" })).toHaveAttribute("href", "/assistant/automations");

  // What NyxBot remembers is in its details, from its sidebar row.
  await sendMessage(page, "Remember I prefer short answers");
  await expect(page.getByText("Noted. I will remember that.")).toBeVisible();
  const details = await openAgentDetails(page, "NyxBot");
  await details.getByRole("tab", { name: "Memory", exact: true }).click();
  await expect(details.getByRole("list", { name: "NyxBot memory" })).toContainText("I prefer short answers");
  await page.keyboard.press("Escape");
  await expect(details).toHaveCount(0);

  // Crews are made and listed in the sidebar.
  await createGroup(page, "Standup", []);
  await newChat.click();
  await expect(homeHeading(page)).toBeVisible();
  await nav(page).getByRole("button", { name: /^Standup/ }).click();
  await expect(page).toHaveURL(/g=nyxg-[a-f0-9]{32}/);

  // An agent's row opens its latest thread, as its reply on Home does.
  await nav(page).getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect(page).toHaveURL(/c=nyxa-[a-f0-9]{32}/);
  await expect(composerInput(page)).toHaveAttribute("data-placeholder", "Message researcher");
  await newChat.click();
  await away.getByRole("button", { name: "Open researcher" }).click();
  await expect(page.getByLabel("Conversation controls").getByRole("heading", { name: "researcher", exact: true })).toBeVisible();

  // Deep links still work: ?draft opens a fresh NyxBot thread, not the home.
  await page.goto("/assistant?mock=1&draft=true");
  await expect(page.getByLabel("Conversation controls").getByRole("heading", { name: "NyxBot", exact: true })).toBeVisible();
  await expect(homeHeading(page)).toHaveCount(0);
});

test("New chat clears only Home's message and focuses it; the logo keeps the message", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(homeHeading(page)).toBeVisible();
  const input = composerInput(page);
  const newChat = page.getByRole("button", { name: "New chat", exact: true });
  // Opening the page takes no focus.
  await expect(input).toBeVisible();
  await expect(input).not.toBeFocused();

  await nav(page).getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect(input).toHaveAttribute("data-placeholder", "Message researcher");
  await input.fill("Draft for researcher");
  await newChat.click();
  await expect(homeHeading(page)).toBeVisible();
  await expect(input).toHaveText("");
  await expect(input).toBeFocused();

  await page.keyboard.type("Draft on Home");
  await page.getByRole("link", { name: "Plugins", exact: true }).click();
  await expect(page).toHaveURL(/\/assistant\/plugins/);
  await page.getByRole("link", { name: "Assistant home", exact: true }).click();
  await expect(input).toHaveText("Draft on Home");
  await expect(input).toBeFocused();

  // Again on Home, then back from another page: cancelled each time, and for good.
  await newChat.click();
  await expect(input).toHaveText("");
  await expect(input).toBeFocused();
  await page.keyboard.type("Second draft");
  await page.getByRole("link", { name: "Plugins", exact: true }).click();
  await expect(page).toHaveURL(/\/assistant\/plugins/);
  await newChat.click();
  await expect(input).toHaveText("");
  await expect(input).toBeFocused();
  // A fresh load; the links above dropped the address's fixture switch.
  await page.goto("/assistant?mock=1");
  await expect(homeHeading(page)).toBeVisible();
  await expect(input).toHaveText("");

  await nav(page).getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect(input).toHaveText("Draft for researcher");
});

async function createGroup(page: Page, name: string, extra: string[]) {
  await nav(page).getByRole("button", { name: "Create new agent" }).click();
  await page.getByRole("menuitem", { name: "Personal crew", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New crew" });
  // NyxBot is preselected.
  await expect(dialog.getByRole("checkbox", { name: /NyxBot/ })).toBeChecked();
  await dialog.getByRole("textbox", { name: "Name", exact: true }).fill(name);
  for (const agent of extra) {
    await dialog.getByRole("checkbox", { name: new RegExp(agent) }).click();
  }
  await dialog.getByRole("button", { name: "Create crew" }).click();
  await expect(page).toHaveURL(/g=nyxg-[a-f0-9]{32}/);
  await expect(page.getByRole("heading", { name, exact: true })).toBeVisible();
}

/** A crew's settings open from the Members menu in its header. */
async function openGroupSettings(page: Page, crew: string) {
  await page.getByRole("button", { name: `Members of ${crew}`, exact: true }).click();
  await page
    .getByRole("dialog", { name: `Members of ${crew}`, exact: true })
    .getByRole("button", { name: "Group settings", exact: true })
    .click();
  const settings = page.getByRole("dialog", { name: "Group settings", exact: true });
  await expect(settings).toBeVisible();
  return settings;
}

test("a group routes @mentions, shows who is working, and can be renamed, pruned and deleted", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await createGroup(page, "Launch crew", ["researcher"]);
  await expect(page.getByRole("note", { name: "Group notice" })).toHaveText(
    "Group created with NyxBot, researcher.",
  );
  const input = composerInput(page);
  await expect(input).toHaveAttribute("data-placeholder", "Message Launch crew. Type @ to ask one agent");

  // Typing @ lists members; Tab inserts the mention.
  await input.fill("@res");
  const mentions = page.getByRole("listbox", { name: "Mention an agent" });
  await expect(mentions.getByRole("option")).toHaveText([/researcher/]);
  await input.press("Tab");
  await expect(input.locator("[data-mention-handle=researcher]")).toBeVisible();
  await expect(mentions).toHaveCount(0);
  await input.pressSequentially("find something");
  await input.press("Enter");

  // Only the mentioned member answers, and the group shows it working meanwhile.
  await expect(page.getByRole("status", { name: "Agents working" })).toContainText(
    "researcher is working…",
  );
  await expect(page.getByText("1 working", { exact: true })).toBeVisible();
  await expect(page.getByRole("article", { name: "Message from researcher" })).toContainText(
    "Working on it: find something",
  );
  await expect(page.getByRole("status", { name: "Agents working" })).toHaveCount(0);
  await expect(page.getByRole("article", { name: "Message from NyxBot" })).toHaveCount(0);

  // No mention: the lead (NyxBot) answers, and hands the work on with @researcher.
  await input.fill("Find the urgent issues");
  await input.press("Enter");
  await expect(page.getByRole("article", { name: "Message from NyxBot" })).toContainText(
    "@researcher can you find the urgent issues?",
  );
  await expect(
    page.getByRole("article", { name: "Message from researcher" }).last(),
  ).toContainText("Found 3 urgent issues: #12, #15 and #18.", { timeout: 10_000 });

  // Member avatars open the agent's details; memory remains in its dedicated tab.
  await page
    .getByRole("group", { name: "Members" })
    .getByRole("button", { name: "researcher — agent details" })
    .click();
  await page.getByRole("dialog", { name: "Agent details" }).getByRole("tab", { name: "Memory", exact: true }).click();
  await expect(
    page.getByRole("dialog", { name: "Agent details" }).getByRole("list", {
      name: "researcher memory",
    }),
  ).toBeVisible();
  await page.keyboard.press("Escape");

  // Rename and remove a member.
  const settings = await openGroupSettings(page, "Launch crew");
  await settings.getByRole("textbox", { name: "Name", exact: true }).fill("Release crew");
  await settings.getByRole("checkbox", { name: /researcher/ }).click();
  await settings.getByRole("button", { name: "Save", exact: true }).click();
  const review = page.getByRole("dialog", { name: "Review changes" });
  await expect(review).toContainText("Release crew");
  await expect(review).toContainText("researcher");
  await review.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(page.getByRole("dialog", { includeHidden: true })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Release crew", exact: true })).toBeVisible();
  await expect(
    page.getByRole("note", { name: "Group notice" }).filter({ hasText: "researcher left." }),
  ).toBeVisible();
  await expect(
    page.getByRole("group", { name: "Members" }).getByRole("button"),
  ).toHaveCount(1);
  await expect(nav(page).getByRole("button", { name: /^Release crew, group with NyxBot$/ })).toBeVisible();
  await input.fill("@");
  await expect(mentions.getByRole("option")).toHaveText([/NyxBot/]);
  await input.fill("");

  // Delete (confirmed) returns to the home.
  await (await openGroupSettings(page, "Release crew")).getByRole("button", { name: "Delete", exact: true }).click();
  await page
    .getByRole("dialog", { name: "Delete Release crew?" })
    .getByRole("button", { name: "Delete group" })
    .click();
  await expect(homeHeading(page)).toBeVisible();
  await expect(nav(page).getByRole("button", { name: /^Release crew/ })).toHaveCount(0);
});

test("a destroyed member stays visible, cannot be mentioned, and leaves on the next save", async ({
  page,
}) => {
  // Destroy's dialog closes once everything has refetched; without an answer
  // here that waits for the request's retries.
  await page.route("**/api/v1/assistant/nyxagent/action-cards**", (route) => route.fulfill({ json: { cards: [], next_cursor: null } }));
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await createGroup(page, "Research desk", ["researcher"]);
  const members = page.getByRole("group", { name: "Members" });
  await members.getByRole("button", { name: "researcher — agent details" }).click();
  const details = page.getByRole("dialog", { name: "Agent details" });
  await details.getByRole("region", { name: "Danger zone" }).getByRole("button", { name: "Destroy" }).click();
  await page.getByRole("dialog", { name: "Destroy researcher?" }).getByRole("button", { name: "Destroy" }).click();
  await expect(details.getByRole("button", { name: "Delete permanently" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(
    members.getByRole("button", { name: "researcher (destroyed) — agent details" }),
  ).toBeVisible();

  // Only live members are offered, and a message for the destroyed one goes to the lead.
  const input = composerInput(page);
  await input.fill("@");
  await expect(
    page.getByRole("listbox", { name: "Mention an agent" }).getByRole("option"),
  ).toHaveText([/NyxBot/]);
  await input.fill("@researcher are you there?");
  await input.press("Enter");
  await expect(page.getByRole("article", { name: "Message from NyxBot" })).toContainText(
    "Noted: are you there?",
  );

  // The server refuses destroyed agents in a member list, so settings drop it on save.
  const settings = await openGroupSettings(page, "Research desk");
  const researcher = settings.getByRole("checkbox", { name: /researcher/ });
  await expect(researcher).not.toBeChecked();
  await expect(researcher).toBeDisabled();
  await settings.getByRole("button", { name: "Remove unavailable agents", exact: true }).click();
  await page.getByRole("dialog", { name: "Review changes" }).getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(page.getByRole("dialog", { includeHidden: true })).toHaveCount(0);
  await expect(members.getByRole("button")).toHaveCount(1);
  await expect(
    page.getByRole("note", { name: "Group notice" }).filter({ hasText: "researcher left." }),
  ).toBeVisible();
});

test("a thread that came from a chat app shows its source, bot and platform", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  const nyxbot = nav(page).getByRole("button", { name: /^NyxBot —/ });
  await nyxbot.focus();
  await nyxbot.press("Enter");
  const threads = await openThreads(page);
  const section = threads.getByRole("button", { name: "Private Telegram chat on Telegram, 1 thread", exact: true });
  await expect(section).toHaveAttribute("aria-expanded", "true");
  await expect(threads.getByText("Telegram · Bot: Telegram bot", { exact: true })).toBeVisible();
  const row = conversationRow(page, "Morning briefing");
  await row.click();
  await expect(page).toHaveURL(/c=nyxa-[a-f0-9]{32}/);
  const main = page.getByRole("main");
  await expect(main.getByText("via Telegram")).toHaveCount(2);
  await expect(main.getByText("What is on my calendar today?")).toBeVisible();
  await expect(composerInput(page)).toHaveAttribute("data-placeholder", "Message NyxBot");
});

test("mobile drawer: a crew created from the drawer's Create new agent menu opens", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.getByRole("button", { name: "Open chats" }).click();
  await nav(page).last().getByRole("button", { name: "Create new agent" }).click();
  await page.getByRole("menuitem", { name: "Personal crew", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New crew" });
  await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("Pocket crew");
  // Clicks inside the dialog must not close the drawer that owns it.
  await dialog.getByRole("button", { name: "Create crew" }).click();
  await expect(page).toHaveURL(/g=nyxg-[a-f0-9]{32}/);
  await expect(page.getByRole("heading", { name: "Pocket crew", exact: true })).toBeVisible();
});

test("agents get a display name and persona, shown with their @handle everywhere", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await nav(page).getByRole("button", { name: "Create new agent" }).click();
  await page.getByRole("menuitem", { name: "Personal agent" }).click();
  const dialog = page.getByRole("dialog", { name: "New agent" });
  await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("writer");
  await dialog.getByRole("textbox", { name: /Display name/ }).fill("Luna");
  await dialog.getByRole("textbox", { name: "Role" }).fill("Drafts release notes.");
  await dialog.getByRole("textbox", { name: /Persona/ }).fill("Warm, concise.");
  await dialog.getByRole("button", { name: "Create agent" }).click();
  await expect(page).toHaveURL(/c=nyxa-[a-f0-9]{32}/);
  await expect(page.getByRole("group", { name: "Conversation controls" }).getByRole("heading", { name: "Luna", exact: true })).toBeVisible();
  await expect(page.getByRole("main").getByText("@writer", { exact: true })).toBeVisible();
  await expect(composerInput(page)).toHaveAttribute("data-placeholder", "Message Luna");
  await expect(nav(page).getByRole("button", { name: "Luna (@writer), specialist, Idle" })).toBeVisible();

  await expect(dialog).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => document.body.style.pointerEvents)).not.toBe("none");
  await expect(nav(page).getByRole("button", { name: "Create new agent", exact: true })).not.toBeFocused();

  // The drawer edits both; they persist.
  await page.getByRole("button", { name: "Agent details", exact: true }).and(page.getByTitle("Agent details", { exact: true })).click();
  const profile = page.getByRole("dialog", { name: "Agent details" }).getByRole("form", { name: "Profile" });
  await expect(profile.getByRole("textbox", { name: "Tone and style" })).toHaveValue("Warm, concise.");
  await profile.getByRole("textbox", { name: "Tone and style" }).fill("Playful.");
  await saveAgentDetails(page);
  if (await page.getByRole("dialog", { name: "Agent details" }).isVisible())
    await page.getByRole("dialog", { name: "Agent details" }).getByRole("button", { name: "Close agent details" }).click();
  await expect(page.getByRole("dialog", { name: "Agent details" })).toHaveCount(0);
  await page.reload();
  await page.getByRole("button", { name: "Agent details", exact: true }).and(page.getByTitle("Agent details", { exact: true })).click();
  await expect(
    page.getByRole("dialog", { name: "Agent details" }).getByRole("textbox", { name: "Tone and style" }),
  ).toHaveValue("Playful.");
  if (await page.getByRole("dialog", { name: "Agent details" }).isVisible())
    await page.getByRole("dialog", { name: "Agent details" }).getByRole("button", { name: "Close agent details" }).click();
  await expect(page.getByRole("dialog", { name: "Agent details" })).toHaveCount(0);

  // NyxBot can have one too (its @handle stays NyxBot).
  const nyxProfile = (await openAgentDetails(page, "NyxBot")).getByRole("form", { name: "Profile" });
  await nyxProfile.getByRole("textbox", { name: "Display name" }).fill("Nyx");
  await saveAgentDetails(page);
  if (await page.getByRole("dialog", { name: "Agent details" }).isVisible())
    await page.getByRole("dialog", { name: "Agent details" }).getByRole("button", { name: "Close agent details" }).click();
  await expect(page.getByRole("dialog", { name: "Agent details" })).toHaveCount(0);
  await expect(nav(page).getByRole("button", { name: "Nyx (@NyxBot) — your personal agent" })).toBeVisible();
  await expect(nav(page).getByRole("button", { name: "Luna (@writer), specialist, Idle" })).toBeVisible();

  // Groups show display names and still mention by @handle.
  await createGroup(page, "Docs", ["Luna"]);
  const input = composerInput(page);
  await input.fill("@lu");
  const option = page.getByRole("listbox", { name: "Mention an agent" }).getByRole("option");
  await expect(option).toHaveText([/Luna@writer/]);
  await input.press("Enter");
  await expect(input.locator("[data-mention-handle=writer]")).toBeVisible();
  await input.pressSequentially("hello");
  await input.press("Enter");
  await expect(page.getByRole("article", { name: "Message from Luna" })).toContainText(
    "Working on it: hello",
  );
});

test("a thread shows what it is waiting for and resumes by itself when it happens", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await sendMessage(page, "Set up a Telegram bot");
  await expect(page.getByText(/to create your bot/)).toBeVisible();
  const waiting = page.getByRole("status", { name: "Waiting" });
  await expect(waiting).toContainText("Waiting for your Telegram bot to be created");
  await expect(waiting).toContainText("NyxBot continues here by itself");
  await page.getByRole("link", { name: "Telegram bot setup" }).click();
  const setup = page.getByRole("dialog");
  await setup.getByLabel("Bot token", { exact: true }).fill("demo-bot-token");
  await setup.getByRole("button", { name: "Add Bot", exact: true }).click();
  await setup.getByRole("button", { name: "Done", exact: true }).click();
  // NyxID notices the bot and resumes the thread; the user never replied.
  await expect(page.getByText(/Your Telegram bot @helper_bot is linked/)).toBeVisible({
    timeout: 15_000,
  });
  await expect(waiting).toHaveCount(0);
});

test("the transcript never shows through around or below the composer", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  for (const text of ["List connected services", "Use GitHub", "Manage my account"]) {
    await sendMessage(page, text);
    await expect(page.getByRole("button", { name: "Stop" })).toHaveCount(0, { timeout: 15_000 });
  }
  // Scroll the transcript up so its text sits behind the composer.
  await page.mouse.move(400, 300);
  await page.mouse.wheel(0, -200);
  const band = page.locator("[data-composer-band]");
  const background = await band.evaluate((element) => getComputedStyle(element).backgroundColor);
  expect(background).not.toBe("rgba(0, 0, 0, 0)");
  expect(background).not.toBe("transparent");
  await expect(band.locator("[data-composer-fade]")).toHaveCount(1);
});

test("with NyxID's live stream a waiting thread resumes as soon as it happens, not on a poll", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true, nyxagentLive: true } });
  await sendMessage(page, "Set up a Telegram bot");
  const waiting = page.getByRole("status", { name: "Waiting" });
  await expect(waiting).toContainText("Waiting for your Telegram bot to be created");
  await page.getByRole("link", { name: "Telegram bot setup" }).click();
  const setup = page.getByRole("dialog");
  await setup.getByLabel("Bot token", { exact: true }).fill("demo-bot-token");
  await setup.getByRole("button", { name: "Add Bot", exact: true }).click();
  await setup.getByRole("button", { name: "Done", exact: true }).click();
  // Only the user's submission creates the bot. The live stream resumes the
  // thread before the ten-second waiting poll would observe that mutation.
  await expect(page.getByText(/Your Telegram bot @helper_bot is linked/)).toBeVisible({
    timeout: 7000,
  });
  await expect(waiting).toHaveCount(0);
});
