import { expect, test, type Page } from "@playwright/test";
import { join } from "node:path";

const workspace = "wsp_00000000000000000000000000";
async function open(page: Page, theme: string, language = "en") {
  await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
  await page.route("**/api/v1/assistant/nyxagent/**", route => route.fulfill({ json: null }));
  await page.addInitScript(({ theme, language }) => {
    localStorage.setItem("nyxid.language", language);
    localStorage.setItem("nyxid.theme", JSON.stringify({ state: { mode: theme, motion: "reduce" }, version: 2 }));
    globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true };
  }, { theme, language });
  await page.goto("/assistant/workspaces?mock=1&workflows=1&workspace=" + workspace, { waitUntil: "domcontentloaded" });
  await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
  await page.evaluate(workspace => {
    const { authStore } = window.__nyxApp!;
    const user = authStore.getState().user!;
    const original = globalThis.__nyxidAssistantHttpMock!;
    const place = { id: workspace, name: "Publishing room", state: "active", role: "owner", entered: true,
      revision: 1, owner: { type: "person", id: user.id } };
    globalThis.__nyxidAssistantHttpMock = request => {
      const url = new URL(request.endpoint, location.origin);
      if (!url.pathname.endsWith("/workspaces")) return original(request);
      switch (url.searchParams.get("view")) {
        case "mine": return Response.json({ workspaces: [place], organizations: {}, can_create_for: [] });
        case "workspace": return Response.json(place);
        case "identity": return Response.json("mem_00000000000000000000000001");
        default: return Response.json({ items: [], as_of: "0000000000000000001" });
      }
    };
    authStore.setState({ user: { ...user, display_name: "Workspace owner", email: "owner@example.org", capabilities: { ...user.capabilities,
      enabled_features: ["assistant:workspaces", "assistant:workspace-contracts"],
    } } });
  }, workspace);
}

for (const width of [1440, 390]) test.describe(width + "px", () => {
  test.use({ viewport: { width, height: width === 390 ? 844 : 990 }, isMobile: width === 390, hasTouch: width === 390 });
  for (const theme of ["light", "dark"]) test("workflow pages in " + theme, async ({ page }) => {
    await open(page, theme);
    const button = (name: string | RegExp) => page.getByRole("button", { name, exact: typeof name === "string" });
    const screen = async (name: string) => {
      await page.evaluate(() => document.fonts.ready);
      const map = page.getByRole("region", { name: "Map", exact: true });
      if (await map.count()) {
        await expect.poll(() => map.evaluate(el => el.clientHeight)).toBeGreaterThan(100);
        const buttons = map.getByRole("button");
        const boxes = await buttons.evaluateAll(nodes => nodes.map(node => node.getBoundingClientRect()));
        for (const box of boxes) expect(box.height).toBeGreaterThan(60);
        if (name === "parallel" && width > 1000) {
          expect(boxes[2]!.top).toBe(boxes[3]!.top);
          expect(boxes[3]!.right).toBeLessThan(boxes[4]!.left);
        }
      }
      await expect(page.getByText(/Guild/)).toHaveCount(0);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      if (process.env.NYX_REVIEW_SHOTS) {
        await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, `${name}-${width}-${theme}.png`), animations: "disabled" });
      }
    };
    await expect(button(/Write a text.*approved/)).toBeVisible();
    const nav = page.getByRole("navigation", { name: "Workspace view" });
    await expect(nav.getByRole("link")).toHaveCount(5);
    expect(await nav.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    await screen("list");
    await button(/Write a text.*approved/).click();
    await expect(page.getByText("Proven", { exact: true })).toBeVisible();
    await screen("workflow");
    await button("One revision").click();
    await expect(button(/Revise the draft/)).toBeVisible();
    await screen("revision");
    await button("Step list").click();
    await screen("steps");
    await button("Start workflow").click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await screen("start");
    await page.keyboard.press("Escape");
    await button("Workflows").click();
    await button(/Code change.*Not approved/).click();
    await expect(button(/Run tests/)).toBeVisible();
    await screen("parallel");
    await button("Approve").click();
    const form = page.getByRole("dialog");
    await expect(form.getByRole("combobox")).toHaveCount(5);
    for (const [i, name] of ["Builder", "Editor", "Second reader", "Project lead", "Test runner"].entries()) {
      const input = form.getByRole("combobox").nth(i);
      const value = await input.locator("option").filter({ hasText: name }).first().getAttribute("value");
      await input.selectOption(value!);
    }
    await screen("approval");
    await page.keyboard.press("Escape");
    await button("Workflows").click();
    await button(/Prepare a brief/).click();
    await expect(page.getByText(/Missing step/)).toBeVisible();
    await screen("refused");
    await button("Workflows").click();
    await button(/Reading room guide/).click();
    await expect(button(/Waiting for a decision/)).toBeVisible();
    await screen("run");
    await button(/Review the draft.*Superseded/).press("Enter");
    await expect(page.getByText("Add the opening hours.")).toBeVisible();
    await screen("evidence");
    await page.keyboard.press("Escape");
    await button("Verify").click();
    await expect(page.getByText(/Hash differs/)).toBeVisible();
    await screen("verification");
    for (const [title, scene] of [["Welcome note", "failed"], ["Project update", "canceled"], ["Search page", "completed"]] as const) {
      await button("Write a text").click();
      await button("Workflows").click();
      await button(new RegExp(title)).click();
      await expect(button("Verify")).toBeVisible();
      await screen(scene);
    }
    await button(/Run tests/).click();
    await expect(page.getByText("Output hash", { exact: false })).toBeVisible();
    await screen("check");
    await page.keyboard.press("Escape");
    await button("Code change").click();
    await button("Workflows").click();
    await button(/Code change.*Plan a change/).last().click();
    await expect(button("Add to workspace")).toBeVisible();
    await screen("builtin");
  });
});

for (const [language, title, proof] of [["zh-CN", "撰写文本", "已证明"], ["zh-TW", "撰寫文章", "已證明"]] as const) {
  test("localizes the workflow and promises in " + language, async ({ page }) => {
    await open(page, "light", language);
    await page.getByRole("button", { name: new RegExp(title) }).first().click();
    await expect(page.getByText(proof, { exact: true })).toBeVisible();
    await expect(page.getByText("Each new draft gets a fresh review.")).toHaveCount(0);
  });
}
