import { expect, test } from "@playwright/test";
import { composerInput, sendButton } from "./helpers";
import { fixture, research, threadId } from "./support/skill-template";
import packages from "../../shared/nyxbot-skill-templates.json" with { type: "json" };

test.describe.configure({ timeout: 90_000 });
test("an empty public DB catalog has an honest empty state and no compiled fallback", async ({ page }) => {
  const state = await fixture(page, { signedIn: false, catalogStatus: "empty" });
  await page.goto("/testing");
  await expect(page.getByText("No templates are available yet", { exact: true })).toBeVisible();
  await expect(page.getByRole("link", { name: /Try this/ })).toHaveCount(0);
  expect(state.launches).toHaveLength(0); expect(state.previewRequests).toHaveLength(0);
});
test("Learn handles a catalog 503 with Retry while its guides remain useful", async ({ page }) => {
  const state = await fixture(page, { catalogStatus: "unavailable" });
  await page.goto("/assistant/learn");
  await expect(page.getByRole("alert")).toContainText("Templates are unavailable right now");
  await expect(page.getByRole("link", { name: /Usage guides/ })).toBeVisible();
  await expect(page.getByRole("link", { name: "Try this", exact: true })).toHaveCount(0);
  state.restoreCatalog(); await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.getByRole("link", { name: "Try this", exact: true })).toHaveCount(8);
  expect(state.launches).toHaveLength(0); expect(state.previewRequests).toHaveLength(0);
});
test.describe("fixture skillset journeys (controlled HTTP, no live Ornn or model)", () => {
  for (const [slug, template] of Object.entries(packages)) {
    test(`Learn previews the complete skillset for ${slug} without writes`, async ({ page }) => {
      const state = await fixture(page, { skillset: true }); await page.goto("/assistant/learn");
      const card = page.getByRole("heading", { name: template.title, exact: true }).last().locator("..");
      await card.getByRole("link", { name: "Try this", exact: true }).click();
      await expect(page).toHaveURL(new RegExp(`skill=${slug}`));
      await expect(page.getByRole("region", { name: "Skillset overview" })).toContainText("Fixture author-written overview");
      await expect(page.getByText("Keep this final author section visible.")).toBeVisible();
      await expect(page.getByRole("heading", { name: "Members", exact: true })).toBeVisible();
      expect(state.launches).toHaveLength(0); expect(state.attachments()).toBe(0); expect(state.turns).toHaveLength(0);
      await page.getByRole("link", { name: "Back", exact: true }).click(); await expect(page).toHaveURL(/\/assistant\/learn$/);
      expect(state.attachments()).toBe(0); expect(state.launches).toHaveLength(0);
    });
  }
  test("Learn starts once, delivers and restores the pinned thread; the logo keeps Home's draft and New chat clears it", async ({ page }) => {
    const state = await fixture(page, { skillset: true }); await page.goto("/assistant");
    await composerInput(page).fill("Home draft remains private and unchanged.");
    await page.getByRole("link", { name: "Learn", exact: true }).click();
    const category = page.getByRole("region", { name: "Research", exact: true });
    await category.getByRole("link", { name: "Try this", exact: true }).first().click();
    await page.getByRole("button", { name: "Load & start", exact: true }).click();
    await expect(page).toHaveURL(new RegExp(`c=${threadId}`));
    await expect(page.getByText("Please share the source for this fixture workflow.")).toBeVisible();
    await expect(composerInput(page)).toBeEmpty(); expect(state.attachments()).toBe(1); expect(state.launches).toHaveLength(1);
    await composerInput(page).fill("Fixture input: review the attached research excerpt."); await sendButton(page).click();
    await expect(page.getByText("Fixture delivered review.")).toBeVisible(); await page.reload();
    await expect(page.getByText("Fixture delivered review.")).toBeVisible();
    await page.getByText("Workflow overview", { exact: true }).click();
    await expect(page.getByText("Keep this final author section visible.")).toBeVisible();
    expect(state.attachments()).toBe(1); expect(state.launches).toHaveLength(1);
    await page.getByRole("link", { name: "Assistant home", exact: true }).click();
    await expect(composerInput(page)).toHaveText("Home draft remains private and unchanged."); await expect(composerInput(page)).toBeFocused();
    await page.getByRole("link", { name: "Learn", exact: true }).click(); await expect(page).toHaveURL(/\/assistant\/learn$/);
    await page.getByRole("button", { name: "New chat", exact: true }).click();
    await expect(composerInput(page)).toBeEmpty(); await expect(composerInput(page)).toBeFocused();
    await page.reload(); await expect(composerInput(page)).toBeEmpty();
  });
  for (const attachment of ["different_pin", "capacity_full"] as const) {
    test(`${attachment} offers management and performs no Start`, async ({ page }) => {
      const state = await fixture(page, { skillset: true, attachment }); await page.goto(`/assistant?skill=${research.slug}&from=learn`);
      await expect(page.getByRole("link", { name: "Manage NyxBot skills" })).toBeVisible(); await expect(page.getByRole("button", { name: "Load & start" })).toHaveCount(0);
      expect(state.launches).toHaveLength(0); expect(state.attachments()).toBe(0);
    });
  }
  test("an identical attachment is reused", async ({ page }) => {
    const state = await fixture(page, { skillset: true, attachment: "attached" }); await page.goto(`/assistant?skill=${research.slug}&from=learn`);
    await page.getByRole("button", { name: "Start", exact: true }).click(); await expect(page).toHaveURL(new RegExp(`c=${threadId}`)); expect(state.attachments()).toBe(0); expect(state.skillsets).toHaveLength(1);
  });
  test("readiness 503 stays retryable and never claims attachment", async ({ page }) => {
    const state = await fixture(page, { skillset: true, startReadiness: true }); await page.goto(`/assistant?skill=${research.slug}&from=learn`);
    await page.getByRole("button", { name: "Load & start" }).click(); await expect(page.getByRole("alert")).toContainText("temporarily unavailable"); await expect(page.getByRole("button", { name: "Retry", exact: true })).toBeVisible(); expect(state.attachments()).toBe(0);
  });
  test("Cancel stops waiting for Start and readback opens its admitted thread", async ({ page }) => {
    let finish!: () => void; const gate = new Promise<void>((resolve) => { finish = resolve; });
    const state = await fixture(page, { skillset: true, startGate: gate });
    try {
      await page.goto(`/assistant?skill=${research.slug}&from=learn`); await page.getByRole("button", { name: "Load & start" }).click();
      await expect.poll(() => state.launches.length).toBe(1); await page.getByRole("button", { name: "Cancel", exact: true }).click(); await expect(page).toHaveURL(new RegExp(`c=${threadId}`)); expect(state.attachments()).toBe(1); expect(state.launches).toHaveLength(1);
    } finally { finish(); }
  });
  test("a slow Start times out and reads back without a second launch", async ({ page }) => {
    let finish!: () => void; const gate = new Promise<void>((resolve) => { finish = resolve; }); const state = await fixture(page, { skillset: true, startGate: gate });
    try {
      await page.goto(`/assistant?skill=${research.slug}&from=learn`); await page.getByRole("button", { name: "Load & start" }).click(); await expect(page).toHaveURL(new RegExp(`c=${threadId}`), { timeout: 45_000 }); expect(state.launches).toHaveLength(1); expect(state.attachments()).toBe(1);
    } finally { finish(); }
  });
  test("a late Start response cannot open the previous account's thread", async ({ page }) => {
    let finish!: () => void; const gate = new Promise<void>((resolve) => { finish = resolve; });
    const state = await fixture(page, { skillset: true, startGate: gate });
    try {
      await page.goto(`/assistant?skill=${research.slug}&from=learn`);
      await page.getByRole("button", { name: "Load & start" }).click();
      await expect.poll(() => state.launches.length).toBe(1);
      await page.getByRole("button", { name: "Account menu" }).click();
      await page.getByRole("menuitem", { name: "Log out" }).click();
      await expect(page).toHaveURL(/\/login/);
      state.switchAccount();
      await page.getByRole("button", { name: "Continue with Google" }).click();
      await page.goto(`/assistant?skill=${research.slug}&from=learn`);
      await expect(page.getByRole("button", { name: "Load & start" })).toBeVisible();
      finish();
      await expect(page).not.toHaveURL(new RegExp(`c=${threadId}`));
      expect(state.launches).toHaveLength(1);
      expect(state.skillsets).toHaveLength(0);
    } finally { finish(); }
  });
  test("signed-out landing authentication stops at the overview before explicit Start", async ({ page }) => {
    const state = await fixture(page, { skillset: true, signedIn: false }); await page.goto(`/testing/welcome?skill=${research.slug}&code=TEST-1234`);
    const auth = page.getByRole("dialog", { name: "Log in or create an account" }); await expect(auth).toBeVisible(); expect(state.previewRequests).toHaveLength(0); expect(state.attachments()).toBe(0);
    await auth.getByRole("button", { name: "Continue with Google" }).click();
    await expect(page.getByRole("region", { name: "Skillset overview" })).toBeVisible({ timeout: 20_000 }); expect(state.launches).toHaveLength(0); await page.getByRole("button", { name: "Load & start" }).click(); await expect(page.getByText("Please share the source for this fixture workflow.")).toBeVisible(); await page.reload(); await expect(page.getByText("Please share the source for this fixture workflow.")).toBeVisible(); expect(state.attachments()).toBe(1);
  });
});
