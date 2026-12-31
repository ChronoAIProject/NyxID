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

async function stubHome(page: Page, { initiallyHidden = false, failShowOnce = false, holdWrite, firstRun = false, titles = ["Research a topic"] }: {
  initiallyHidden?: boolean;
  failShowOnce?: boolean;
  holdWrite?: Promise<void>;
  firstRun?: boolean;
  titles?: readonly string[];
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
      "/assistant/nyxagent/agents": { agents: [], limits },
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

test("suggestions that do not fit page with arrows on a line under the row, never over Hide", async ({ page }) => {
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
  const [list, ...controls] = await Promise.all([row, previous, more, hide].map(control => control.boundingBox()));
  for (const [index, box] of controls.entries()) {
    expect(box!.y).toBeGreaterThanOrEqual(list!.y + list!.height);
    expect(box!.y).toBeCloseTo(controls[0]!.y, 0);
    expect(box!.height).toBeCloseTo(28, 0);
    if (index) expect(controls[index - 1]!.x + controls[index - 1]!.width).toBeLessThanOrEqual(box!.x + 0.5);
  }
  expect(controls[2]!.x + controls[2]!.width).toBeCloseTo(list!.x + list!.width - 4, 0);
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

test("Hide moves under the row when it alone does not fit, without arrows or jitter", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.addInitScript(() => {
    localStorage.setItem("nyxid.language", "en");
    localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode: "light", motion: "reduce" } }));
  });
  const fixture = await stubHome(page, { titles: ["Research a topic", "Plan my week", "Draft an email"] });
  await page.goto("/assistant", { waitUntil: "domcontentloaded" });
  const row = page.getByRole("list", { name: "Suggested next steps" });
  const hide = page.getByRole("button", { name: "Hide", exact: true });
  const arrows = page.getByRole("button", { name: /^(Previous|More) suggestions$/ });
  await expect(hide).toBeVisible();
  await page.evaluate(() => document.fonts.ready);
  // Reduced motion passes the page's text size down one element a frame, and the chips' icons are sized in em.
  await expect.poll(() => row.locator("svg").evaluateAll(icons =>
    icons.length > 0 && icons.every(icon => getComputedStyle(icon).fontSize === getComputedStyle(document.body).fontSize))).toBe(true);
  const chips = await row.evaluate(list =>
    list.lastElementChild!.getBoundingClientRect().right - list.firstElementChild!.getBoundingClientRect().left);
  const button = (await hide.boundingBox())!.width;

  // Narrows the column around the exact widths at which each line stops fitting.
  const setLine = (width: number) => row.evaluate((list, width) => { list.parentElement!.style.width = `${width}px`; }, width);
  const layout = async () => {
    const [list, control] = [(await row.boundingBox())!, (await hide.boundingBox())!];
    return { under: control.y >= list.y + list.height, right: list.x + list.width, end: control.x + control.width, arrows: await arrows.count() };
  };
  // Chips, 8px around them, then a 6px gap, Hide and its 4px end.
  const together = Math.ceil(chips + 8 + button + 10);
  const alone = Math.ceil(chips + 8);
  for (const [line, under, count] of [
    [together + 1, false, 0], [together - 2, true, 0], [alone + 1, true, 0], [alone - 4, true, 2],
    [alone + 1, true, 0], [together + 1, false, 0],
  ] as const) {
    await setLine(line);
    await expect.poll(async () => { const { under, arrows } = await layout(); return { under, arrows }; }, { message: `${line}px` }).toEqual({ under, arrows: count });
    // The answer is final: the next frames keep it.
    const changes = await row.evaluate(async list => {
      let changes = 0;
      const observer = new MutationObserver(records => { changes += records.length; });
      observer.observe(list.parentElement!, { attributes: true, childList: true, subtree: true });
      for (let frame = 0; frame < 20; frame++) await new Promise(requestAnimationFrame);
      observer.disconnect();
      return changes;
    });
    expect(changes, `${line}px`).toBe(0);
    if (!count) expect(await row.evaluate(list => list.scrollWidth <= list.clientWidth)).toBe(true);
  }
  // On one line Hide ends it, level with the chips.
  const box = (await hide.boundingBox())!, list = (await row.boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(list.x + list.width);
  expect(box.y + box.height / 2).toBeCloseTo(list.y + list.height / 2, 0);
  expect(fixture.unexpected).toEqual([]);
});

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
