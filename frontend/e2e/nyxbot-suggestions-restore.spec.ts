import { expect, test, type Locator, type Page } from "@playwright/test";

const root = "/api/v1/assistant/nyxagent/onboarding";
const at = "2026-11-12T00:00:00Z";
const limits = {
  skip_destructive_confirmation: false, max_live_subagents: 2,
  max_concurrent_subagent_turns: 1, max_live_subagents_limit: 8,
  max_concurrent_subagent_turns_limit: 4,
};
const copy = {
  en: { hide: "Hide", undo: "Undo", show: "Show suggestions", hidden: "Suggestions are hidden." },
  "zh-CN": { hide: "隐藏", undo: "撤销", show: "显示推荐", hidden: "推荐目前已隐藏。" },
  "zh-TW": { hide: "隱藏", undo: "復原", show: "顯示推薦項目", hidden: "推薦項目目前已隱藏。" },
};

async function tabTo(page: Page, target: Locator) {
  for (let index = 0; index < 60; index++) {
    if (await target.evaluate(element => document.activeElement === element)) return;
    await page.keyboard.press("Tab");
  }
  await expect(target).toBeFocused();
}

async function startFocusWatch(page: Page) {
  await page.evaluate(() => {
    const state = { bodyFrames: 0, frame: 0 };
    Object.assign(window, { suggestionsFocusWatch: state });
    const sample = () => {
      if (document.activeElement === document.body) state.bodyFrames++;
      state.frame = requestAnimationFrame(sample);
    };
    sample();
  });
}

async function stopFocusWatch(page: Page) {
  expect(await page.evaluate(() => {
    const { suggestionsFocusWatch: state } = window as unknown as {
      suggestionsFocusWatch: { bodyFrames: number; frame: number };
    };
    cancelAnimationFrame(state.frame);
    return state.bodyFrames;
  })).toBe(0);
}

async function expectPendingFocus(page: Page, control: Locator, writes: string[], count: number) {
  await expect(control).toHaveAttribute("aria-disabled", "true");
  await expect(control).toBeFocused();
  expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false);
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await expect(control).toBeFocused();
  expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false);
  await expect.poll(() => writes.length).toBe(count);
}

async function stubHome(page: Page, { initiallyHidden = false, failShowOnce = false, holdWrite, firstRun = false, titles = ["Research a topic"], agents = [] }: {
  initiallyHidden?: boolean;
  failShowOnce?: boolean;
  holdWrite?: Promise<void>;
  firstRun?: boolean;
  titles?: readonly string[];
  agents?: readonly { readonly id: string }[];
} = {}) {
  // Test mode installs an in-memory assistant transport even without ?mock=1.
  // Keep these checks on the real HTTP client and page.route boundary instead.
  await page.addInitScript(() => {
    Object.defineProperty(globalThis, "__nyxidAssistantHttpMock", {
      get: () => undefined,
      set: () => {},
    });
  });
  const unexpected: string[] = [];
  const writes: string[] = [];
  const recommendations = firstRun ? [{
    id: "sample_meeting_notes", title: "Turn sample notes into a to-do list", icon: "file-text", connect: false,
    description: "Try it with a sample meeting note. No apps to connect.",
    prompt: "Turn this sample meeting note into a to-do list here in chat. Include who is responsible and when each task is due. Maya will send the draft by Thursday. Leo will review it by Friday. We still need someone to book a room.",
  }] : titles.map((title, index) => (
    { id: index ? `suggestion-${index}` : "research", title, description: "Learn about something new", prompt: title, icon: "search" }
  ));
  let hidden = initiallyHidden;
  await page.route("**/api/**", route => {
    const path = new URL(route.request().url()).pathname.replace("/api/v1", "");
    const fixtures: Record<string, unknown> = {
      "/users/me": {
        id: "suggestions-owner", email: "reader@example.test", display_name: "Reader Lee", social_provider: "google",
        email_verified: true, is_admin: false, is_active: true, onboarding_completed: true, created_at: at,
        capabilities: { billing_available: false, enabled_features: ["experimental:ai-assistant", "assistant:nyxagent-engine"] },
      },
      "/public/config": {}, "/orgs": { orgs: [], organizations: [] },
      "/assistant/nyxagent/agents": { agents, limits },
      ...Object.fromEntries(agents.map(agent => [`/assistant/nyxagent/agents/${agent.id}`, { agent }])),
      "/assistant/nyxagent/credit-notice": null,
      "/assistant/nyxagent/settings": limits,
      "/assistant/nyxagent/groups": { groups: [] },
      "/assistant/nyxagent/conversations": { conversations: [], total: 0 },
      "/assistant/nyxagent/channels": { channel_agents: [] },
      "/assistant/nyxagent/models": [{ id: "fixture/chat", label: "Example model", available: true }],
      "/assistant/nyxagent/platform-models": { models: [], has_more: false, next_after: null },
      "/assistant/nyxagent/machines": [],
      "/assistant/nyxagent/cma-sessions": { sessions: [] },
      "/assistant/nyxagent/action-cards": { cards: [], next_cursor: null },
      "/approvals/requests": { requests: [], total: 0 },
      "/triggers": { triggers: [] },
      "/platform-personal-bindings": { bindings: [], next_before_id: null },
      "/onboarding/bindings": { bindings: [] },
      "/keys": { keys: [] }, "/catalog": { entries: [] },
    };
    if (path === "/assistant/nyxagent/live") return route.fulfill({ status: 404, json: {} });
    if (path in fixtures && route.request().method() === "GET") return route.fulfill({ json: fixtures[path] });
    unexpected.push(`${route.request().method()} ${path}`);
    return route.fulfill({ status: 500, json: { message: "Unconfigured fixture request blocked locally" } });
  });
  await page.route(`**${root}**`, async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === "PUT") {
      firstRun = false;
    } else if (request.method() === "POST") {
      expect([`${root}/suggestions/hide`, `${root}/suggestions/show`]).toContain(path);
      writes.push(path);
      await (holdWrite ?? new Promise(resolve => setTimeout(resolve, 600)));
      if (failShowOnce && path.endsWith("/show")) {
        failShowOnce = false;
        return route.fulfill({ status: 500, json: { message: "Could not show suggestions" } });
      }
      hidden = path.endsWith("/hide");
    } else expect(request.method()).toBe("GET");
    return route.fulfill({ json: {
      show_intro: firstRun, suggestions_hidden: hidden, intro_version: 1,
      profile: firstRun ? null : { outcome: "completed", topics: ["research"], work_style: "solo", intro_version: 1, updated_at: at },
      topics: [], work_styles: [], recommendations,
    } });
  });
  return { unexpected, writes };
}

test("welcome takes focus, keeps Tab and Shift+Tab inside and returns focus to Home", async ({ page }) => {
  await stubHome(page, { firstRun: true });
  await page.goto("/assistant");
  const dialog = page.getByRole("dialog", { name: "Welcome, Reader" });
  await expect(dialog).toBeVisible();
  const focused = dialog.locator(":focus");
  await expect(focused).toHaveJSProperty("tabIndex", 0);
  const editor = page.locator("[data-composer-textbox]");
  await editor.evaluate(element => (element as HTMLElement).focus());
  await expect(focused).toHaveCount(1);
  for (const key of ["Tab", "Shift+Tab"]) {
    for (let i = 0; i < 6; i++) {
      await page.keyboard.press(key);
      await expect(focused).toHaveCount(1);
    }
  }
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(editor).toBeFocused();
  await page.keyboard.type("Draft");
  await expect(editor).toHaveText("Draft");
});

test("skipping the optional name greets the person exactly as previewed", async ({ page }) => {
  await stubHome(page, { firstRun: true });
  await page.goto("/register?confirm_name=empty");
  await expect(page.getByLabel("Display name", { exact: true })).toHaveValue("");
  await expect(page.getByText(/optional.*Reader Lee.*Welcome, Reader/)).toBeVisible();
  await page.getByRole("button", { name: "Skip", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "Welcome, Reader" })).toBeVisible();
});

test("the sample task stays available from First steps through Suggested for you", async ({ page }) => {
  await stubHome(page, { firstRun: true });
  await page.goto("/assistant");
  const dialog = page.getByRole("dialog", { name: "Welcome, Reader" });
  await dialog.getByRole("button", { name: "Let's get started" }).click();
  await page.getByRole("button", { name: /First steps/ }).click();
  const task = /Turn sample notes into a to-do list/;
  await expect(page.getByRole("dialog").getByRole("button", { name: task })).toBeVisible();
  await page.getByRole("button", { name: "Explore on my own" }).click();
  const suggestions = page.getByRole("region", { name: "Suggested for you" });
  await expect(suggestions.getByRole("button", { name: task })).toBeVisible();
  await expect(page.locator("[data-composer-textbox]")).toBeFocused();
});

for (const width of [1440, 390])
  for (const theme of ["light", "dark"])
    for (const language of ["en", "zh-CN", "zh-TW"] as const) {
      test(`suggestions restore with keyboard (${width}, ${theme}, ${language})`, async ({ page }, testInfo) => {
        await page.setViewportSize({ width, height: 900 });
        await page.addInitScript(({ theme, language }) => {
          localStorage.setItem("nyxid.language", language);
          localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode: theme, motion: "reduce" } }));
        }, { theme, language });
        const fixture = await stubHome(page);
        const errors: string[] = [];
        page.on("pageerror", error => errors.push(error.message));
        await page.goto("/assistant", { waitUntil: "domcontentloaded" });
        const labels = copy[language];
        const hide = page.getByRole("button", { name: labels.hide, exact: true });
        await expect(hide).toBeVisible();
        await expect(page.locator("html")).toHaveClass(new RegExp(`theme-${theme}`));
        const editor = page.locator("[data-composer-textbox]");
        await editor.fill("Keep this draft 保留草稿");
        await tabTo(page, hide);
        await startFocusWatch(page);
        await page.keyboard.press("Enter");
        const undo = page.getByRole("button", { name: labels.undo, exact: true });
        await expectPendingFocus(page, undo, fixture.writes, 1);
        await expect(undo).toHaveAttribute("aria-disabled", "false");
        await expect(undo).toBeFocused();
        await expect(undo).toBeEnabled();
        await page.screenshot({ path: testInfo.outputPath(`hidden-undo-${width}-${theme}-${language}.png`) });
        await page.keyboard.press("Enter");
        await expectPendingFocus(page, hide, fixture.writes, 2);
        await expect(hide).toHaveAttribute("aria-disabled", "false");
        await expect(page.getByText("Research a topic", { exact: true })).toBeVisible();
        await expect(hide).toBeFocused();
        await expect(editor).toHaveText("Keep this draft 保留草稿");
        await page.keyboard.press("Enter");
        await expectPendingFocus(page, undo, fixture.writes, 3);
        await expect(undo).toHaveAttribute("aria-disabled", "false");
        await expect(undo).toBeFocused();
        await stopFocusWatch(page);
        await page.reload({ waitUntil: "domcontentloaded" });
        const show = page.getByRole("button", { name: labels.show, exact: true });
        await expect(show).toBeVisible();
        await expect(page.getByText(labels.hidden, { exact: true })).toBeVisible();
        await page.screenshot({ path: testInfo.outputPath(`hidden-reload-${width}-${theme}-${language}.png`) });
        await tabTo(page, show);
        await startFocusWatch(page);
        await page.keyboard.press("Enter");
        await expectPendingFocus(page, hide, fixture.writes, 4);
        await expect(hide).toHaveAttribute("aria-disabled", "false");
        await expect(page.getByText("Research a topic", { exact: true })).toBeVisible();
        await expect(hide).toBeFocused();
        await stopFocusWatch(page);
        await page.screenshot({ path: testInfo.outputPath(`restored-${width}-${theme}-${language}.png`) });
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        expect(fixture.writes).toEqual([`${root}/suggestions/hide`, `${root}/suggestions/show`, `${root}/suggestions/hide`, `${root}/suggestions/show`]);
        expect(fixture.unexpected).toEqual([]);
        expect(errors).toEqual([]);
      });
    }

test("suggestions that do not fit page with arrows beside the row, never over Hide", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 900 });
  await page.addInitScript(() => {
    localStorage.setItem("nyxid.language", "en");
    localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode: "light", motion: "reduce" } }));
  });
  const titles = ["Research a topic", "Plan my week", "Draft an email"];
  const fixture = await stubHome(page, { titles });
  await page.goto("/assistant", { waitUntil: "domcontentloaded" });
  const row = page.getByRole("list", { name: "Suggested next steps" });
  const chip = (title: string) => row.getByRole("button", { name: title, exact: true });
  const previous = page.getByRole("button", { name: "Previous suggestions", exact: true });
  const more = page.getByRole("button", { name: "More suggestions", exact: true });
  const hide = page.getByRole("button", { name: "Hide", exact: true });

  // Only the edge that hides chips fades, and the arrow toward it works.
  await expect(row).toHaveAttribute("data-scroll-edges", "right");
  await expect(previous).toHaveAttribute("aria-disabled", "true");
  await expect(more).toHaveAttribute("aria-disabled", "false");
  const boxes = await Promise.all([row, previous, more, hide].map(control => control.boundingBox()));
  for (let index = 1; index < boxes.length; index++)
    expect(boxes[index - 1]!.x + boxes[index - 1]!.width).toBeLessThanOrEqual(boxes[index]!.x + 0.5);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

  // The end of the row is reachable, and the arrow there keeps focus.
  await more.focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => row.evaluate(element => element.scrollLeft)).toBeGreaterThan(0);
  await expect(previous).toHaveAttribute("aria-disabled", "false");
  // One press may already reach the end; there, more presses do nothing.
  for (let press = 0; press < titles.length; press++) await page.keyboard.press("Enter");
  await expect(more).toHaveAttribute("aria-disabled", "true");
  await expect(more).toBeFocused();
  await expect(row).toHaveAttribute("data-scroll-edges", "left");
  await expect(chip("Draft an email")).toBeInViewport({ ratio: 0.99 });

  // Tab alone brings a hidden chip back into view.
  await previous.focus();
  for (const title of [...titles].reverse()) {
    await page.keyboard.press("Shift+Tab");
    await expect(chip(title)).toBeFocused();
    await expect(chip(title)).toBeInViewport({ ratio: 0.99 });
  }

  // With room for every chip there is nothing to page through or fade.
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(more).toHaveCount(0);
  await expect(previous).toHaveCount(0);
  await expect(row).toHaveAttribute("data-scroll-edges", "");
  await expect(hide).toBeVisible();
  expect(fixture.unexpected).toEqual([]);
});

// Two columns leave the tile alone after an even number of specialists; one column always does.
for (const { width, specialists, alone } of [
  { width: 1580, specialists: 2, alone: true },
  { width: 390, specialists: 2, alone: true },
  { width: 1580, specialists: 1, alone: false },
]) {
  test(`Create new agent is as tall as a card ${alone ? "alone on its row" : "beside one"} (${width})`, async ({ page }) => {
    await page.setViewportSize({ width, height: 1000 });
    await page.addInitScript(() => localStorage.setItem("nyxid.language", "en"));
    const agent = (id: string, kind: "nyxbot" | "specialist") => ({
      id, kind, name: kind === "nyxbot" ? "NyxBot" : id, status: "idle",
      owner_id: "suggestions-owner", owner_kind: "person", created_at: at, last_active_at: at,
    });
    const fixture = await stubHome(page, {
      agents: [agent("nyxbot", "nyxbot"), ...["scout", "writer"].slice(0, specialists).map(id => agent(id, "specialist"))],
    });
    await page.goto("/assistant", { waitUntil: "domcontentloaded" });
    const tile = page.getByRole("main").getByRole("button", { name: "Create new agent", exact: true });
    await expect(tile).toBeVisible();
    const cards = page.getByRole("main").getByRole("listitem")
      .filter({ has: page.getByRole("button", { name: /^Chat with / }) });
    await expect(cards).toHaveCount(specialists + 1);
    const box = (await tile.boundingBox())!;
    const last = (await cards.last().boundingBox())!;
    if (alone) {
      expect(box.y).toBeGreaterThan(last.y + last.height);
      expect(box.height).toBeGreaterThanOrEqual(158);
    } else {
      expect(box.y).toBeCloseTo(last.y, 0);
      expect(box.height).toBeCloseTo(last.height, 0);
    }
    expect(box.width).toBeCloseTo(last.width, 0);
    expect(fixture.unexpected).toEqual([]);
  });
}

test("failed Show keeps focus and retries once (390, dark, en)", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 900 });
  await page.addInitScript(() => {
    localStorage.setItem("nyxid.language", "en");
    localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode: "dark", motion: "reduce" } }));
  });
  const fixture = await stubHome(page, { initiallyHidden: true, failShowOnce: true });
  await page.goto("/assistant", { waitUntil: "domcontentloaded" });
  const show = page.getByRole("button", { name: "Show suggestions", exact: true });
  const hide = page.getByRole("button", { name: "Hide", exact: true });
  await tabTo(page, show);
  await startFocusWatch(page);
  await page.keyboard.press("Enter");
  await expectPendingFocus(page, hide, fixture.writes, 1);
  const retry = page.getByRole("button", { name: "Retry", exact: true });
  await expect(retry).toBeVisible();
  await expect(show).toBeFocused();
  expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false);
  await expect(show).toHaveAttribute("aria-disabled", "false");
  await expect(page.getByRole("status")).toBeEmpty();
  expect(fixture.writes).toEqual([`${root}/suggestions/show`]);
  await tabTo(page, retry);
  await page.keyboard.press("Enter");
  await expectPendingFocus(page, hide, fixture.writes, 2);
  await expect(hide).toHaveAttribute("aria-disabled", "false");
  await expect(hide).toBeFocused();
  await expect(page.getByText("Research a topic", { exact: true })).toBeVisible();
  await expect(page.getByRole("status")).toHaveText("Suggestions shown.");
  await expect(retry).toHaveCount(0);
  await stopFocusWatch(page);
  expect(fixture.writes).toEqual([`${root}/suggestions/show`, `${root}/suggestions/show`]);
  expect(fixture.unexpected).toEqual([]);
});

test("a completed Hide keeps the keyboard user's new focus", async ({ page }) => {
  let release!: () => void;
  const holdWrite = new Promise<void>(resolve => { release = resolve; });
  await stubHome(page, { holdWrite });
  await page.goto("/assistant", { waitUntil: "domcontentloaded" });
  const hide = page.getByRole("button", { name: "Hide", exact: true });
  await tabTo(page, hide);
  await page.keyboard.press("Enter");
  const undo = page.getByRole("button", { name: "Undo", exact: true });
  await expect(undo).toBeFocused();
  await expect(undo).toHaveAttribute("aria-disabled", "true");
  await page.keyboard.press("Tab");
  await expect(undo).not.toBeFocused();
  const nextControl = await page.evaluateHandle(() => document.activeElement);
  try {
    expect(await nextControl.evaluate(element => !!element && element !== document.body)).toBe(true);
    release();
    await expect(undo).toHaveAttribute("aria-disabled", "false");
    expect(await nextControl.evaluate(element => element === document.activeElement)).toBe(true);
  } finally {
    release();
    await nextControl.dispose();
  }
});
