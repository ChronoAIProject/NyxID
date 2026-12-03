import { billingBenefitPreview, billingWallet, billingReadiness, billingUsage, billingGrant, billingAllowance, billingCatalog, billingRow } from "../src/test/billing-fixture";
import { expect, test, type Locator, type Page } from "@playwright/test";
import { openAccountMenu, openNyxBotSettings, openAssistant, sendMessage, stopButton } from "./helpers";

async function selectAccountSection(page: Page, label: string) {
  const panel = page.getByRole("dialog", { name: "Account Settings", exact: true });
  const workspace = panel.locator("[data-section-workspace]");
  await expect.poll(() => workspace.evaluate(element => element.getAttribute("data-wide") === String(element.getBoundingClientRect().width >= 672))).toBe(true);
  const navigation = panel.getByRole("navigation", { name: "Account Settings", exact: true });
  if (await navigation.isVisible()) {
    await navigation.getByRole("button", { name: label, exact: true }).click();
  } else {
    const back = panel.getByRole("button", { name: "Account Settings", exact: true });
    if (await back.isVisible()) await back.click();
    await panel.locator(`[data-drawer-page-trigger="${label.toLowerCase()}"]`).click();
  }
  await expect(panel.getByRole("heading", { name: label, exact: true }).first()).toBeVisible();
}

async function setTextScale(scope: Page | Locator, scale: number) {
  const slider = scope.getByRole("slider", { name: "Text size", exact: true });
  await expect(slider).toHaveValue("1");
  for (let step = 0; step < Math.round((scale - 1) * 100); step++) {
    await slider.press("ArrowRight");
  }
  await expect(slider).toHaveValue(String(scale));
}

const BILLING_ACTOR_ID = "d4f5a6b7-c8d9-4e0f-a1b2-c3d4e5f60718";

const unexpectedRequests = new WeakMap<Page, string[]>();
const resizeErrors = new WeakMap<Page, string[]>();

test.beforeEach(async ({ page, context }) => {
  const unexpected: string[] = [];
  unexpectedRequests.set(page, unexpected);
  const errors: string[] = [];
  resizeErrors.set(page, errors);
  page.on("pageerror", error => {
    if (error.message.includes("ResizeObserver")) errors.push(error.message);
  });
  // Keep chat fixtures while account requests use this spec's populated HTTP fixtures.
  await context.route("**/src/lib/mock-data.ts*", async (route) => {
    const response = await route.fetch({ headers: { ...route.request().headers(), "if-none-match": "", "if-modified-since": "" } });
    const source = await response.text();
    const signature = 'export function getMockResponse(endpoint, method = "GET", body) {';
    expect(source).toContain(signature);
    await route.fulfill({ response, body: source.replace(signature, `${signature}
      const fixturePath = endpoint.split("?")[0];
      if (fixturePath.startsWith("/billing/") || ["/catalog", "/public/config", "/sessions"].includes(fixturePath)) return undefined;`) });
  });
  await context.route("**/api/v1/**", (route) => {
    unexpected.push(
      `${route.request().method()} ${new URL(route.request().url()).pathname}`,
    );
    return route.fulfill({
      status: 500,
      json: { message: "Unexpected request outside fixtures" },
    });
  });
  await context.route("**/api/v1/approvals/requests?**", (route) =>
    route.fulfill({ json: { requests: [], total: 0 } }),
  );
  await context.route("**/api/v1/users/me", (route) =>
    route.fulfill({
      json: {
        id: BILLING_ACTOR_ID,
        email: "reader@example.com",
        display_name: "Reader",
        email_verified: true,
        mfa_enabled: false,
        is_admin: false,
        is_active: true,
        created_at: "2026-01-01T00:00:00Z",
        capabilities: {
          billing_available: true,
          enabled_features: ["assistant:nyxagent-engine"],
        },
      },
    }),
  );
  await context.route("**/api/v1/public/config", (route) =>
    route.fulfill({ json: { mcp_url: `https://nyxid.test/${"long-mcp-endpoint/".repeat(18)}mcp` } }),
  );
  await context.route("**/api/v1/sessions", (route) =>
    route.fulfill({ json: [{ id: "session-1", user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/128", ip_address: "203.0.113.1", created_at: "2026-10-01T00:00:00Z", last_active_at: "2026-10-07T00:00:00Z", is_current: false }] }),
  );
  const fixtures: Record<string, unknown> = {
    "/billing/wallet/readiness": billingReadiness(billingWallet({ owner_id: BILLING_ACTOR_ID })),
    "/billing/profile": {
      owner_id: BILLING_ACTOR_ID, version: 0, customer_type: "individual", legal_name: null,
      registration_number: null, tax_id: null, address: null, source: "user_profile",
      updated_at: null, lago_sync_status: "not_provisioned", lago_synced_version: 0, lago_synced_at: null,
    },
    "/billing/benefits": billingBenefitPreview(),
    "/billing/usage": { ...billingUsage([billingRow({ model: "Example model", api_key_name: "Chat agent", api_key_id: "key-1" })]), owner_id: BILLING_ACTOR_ID },
    "/billing/grants": { grants: [billingGrant()], page: 1, per_page: 10, total: 1 },
    "/billing/allowances": { allowances: [billingAllowance()] },
    "/billing/topups": { owner_id: BILLING_ACTOR_ID, topups: [{ id: "topup-1", created_at: "2026-10-01T00:00:00Z", amount_credits: 100, status: "paid", receipt_available: true, invoice_number: "INV-1", credits_expire_at: "2027-10-01T00:00:00Z" }], page: 1, per_page: 10, total: 1 },
    "/catalog": { entries: billingCatalog },
    "/onboarding/bindings": { bindings: [] },
    "/platform-personal-bindings": { bindings: [], next_before_id: null },
    "/keys": { keys: [] },
    "/triggers": { triggers: [] },
    "/billing/bill": { owner_id: BILLING_ACTOR_ID, currency: "USD", from: "2026-10-01", to: "2026-11-01", charges: [], subtotal: "0", taxes: [], tax_total: "0", rounding: "0", total: "0" },
    "/billing/invoices": { owner_id: BILLING_ACTOR_ID, page: 1, per_page: 10, total: 0, invoices: [] },
  };
  for (const [path, json] of Object.entries(fixtures)) {
    await context.route(`**/api/v1${path}*`, (route) => route.fulfill({ json }));
  }
  await context.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await context.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [] } }));
  await context.route("**/api/v1/orgs", (route) => route.fulfill({ json: { orgs: [] } }));
  await context.route("**/api/v1/channel-bots/*/guest-setup", route => route.fulfill({ json: { available: false, enabled: false, bot_revision: 0 } }));
  await context.route("**/api/v1/channel-bots?**", (route) => route.fulfill({ json: { bots: [], total: 0 } }));
});

test.afterEach(({ page }) => {
  expect(unexpectedRequests.get(page)).toEqual([]);
  expect(resizeErrors.get(page)).toEqual([]);
});

for (const width of [320, 390, 768, 1024, 1280]) {
  for (const textScale of [1, 1.25]) {
    test(`all Settings tabs stay usable at ${width}px with ${textScale * 100}% text`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
      await openAccountMenu(page);
      await page
        .getByRole("menuitem", { name: "Settings", exact: true })
        .click();
      await expect(
        page.getByRole("dialog", { name: "Account Settings" }),
      ).toBeVisible();
      await expect(
        page.getByRole("button", { name: "Close chats" }),
      ).toHaveCount(0);
      await selectAccountSection(page, "Display");
      await setTextScale(page, textScale);
      for (const label of [
        "Profile",
        "Security",
        "Sessions",
        "MCP",
        "Display",
        "Privacy",
        "Notifications",
      ]) {
        await selectAccountSection(page, label);
        await expect(page.locator(`[data-grouped-section="${label.toLowerCase()}"]:visible`)).toBeVisible();
        expect(new URL(page.url()).pathname).toBe("/assistant");
        expect(new URL(page.url()).searchParams.get("panel")).toBe("settings");
        const bounds = await page.getByRole("dialog").evaluate((main) => ({
          width: main.clientWidth,
          scrollWidth: main.scrollWidth,
        }));
        expect(bounds.scrollWidth).toBeLessThanOrEqual(bounds.width + 1);
      }
    });
  }
}

for (const width of [390, 1280]) {
  test(`the header bell opens unread activity at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await openAssistant(page, { faults: { nyxagentEnabled: true, notificationsEnabled: true } });
    const unreadBell = page.getByRole("button", { name: "Notifications, 1 unread", exact: true });
    await unreadBell.click();
    const feed = page.getByRole("dialog", { name: "Notifications", exact: true });
    await expect(feed.getByText("Your morning calendar briefing is ready.")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(unreadBell).toBeFocused();

    if (width < 768) {
      await page.getByRole("button", { name: "Open chats" }).click();
      const drawer = page.locator("aside").filter({ has: page.getByRole("button", { name: "Close chats" }) });
      await drawer.getByRole("button", { name: "Notifications, 1 unread" }).click();
    } else {
      await page.getByRole("button", { name: "Hide sidebar" }).click();
      await unreadBell.click();
    }
    await feed.getByRole("button", { name: "Mark all notifications as read" }).click();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("button", { name: "Notifications", exact: true })).toBeVisible();
  });
}

test("the mobile account menu opens notification preferences inside Settings", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await openAccountMenu(page);
  const menu = page.getByRole("menu");
  await expect(menu.getByRole("menuitem")).toHaveText(["Settings", "Billing", "Usage", "Open Studio", "Log out"]);
  await menu.getByRole("menuitem", { name: "Settings", exact: true }).press("Enter");
  const settings = page.getByRole("dialog", { name: "Account Settings" });
  await settings.getByRole("button", { name: "Notifications", exact: true }).click();
  await expect(settings.getByRole("switch", { name: "Mentions in groups" })).toBeVisible();
  expect(new URL(page.url()).pathname).toBe("/assistant");
  await expect(page.getByRole("button", { name: "Close chats" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await openAccountMenu(page);
  await expect(menu).toBeVisible();
});

test("the former Studio notification settings link opens the Notifications tab", async ({ page }) => {
  const fixtures: Record<string, unknown> = {
    "/nodes": { nodes: [] },
    "/notifications/settings": { telegram_enabled: false, push_enabled: true, approval_required: true, approval_timeout_secs: 60, grant_expiry_days: 30 },
    "/notifications/devices": { devices: [], push_enabled: true },
    "/user-services": { services: [] },
    "/approvals/service-configs": { configs: [] },
  };
  for (const [path, json] of Object.entries(fixtures)) {
    await page.route(`**/api/v1${path}*`, (route) => route.fulfill({ json }));
  }
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.goto("/approvals/settings");
  await expect(page).toHaveURL(/\/settings\?tab=notifications$/);
  await expect(page.getByRole("navigation", { name: "Account Settings" }).getByRole("button", { name: "Notifications", exact: true })).toHaveAttribute("aria-current", "page");
});

test.describe("mobile billing checkout", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });

  test("a personal wallet can open checkout while usage history is still loading", async ({ page }) => {
    await page.route("**/api/v1/billing/usage?**", () => { /* Leave usage history pending. */ });
    const checkoutUrl = "https://checkout.example.test/fixture";
    await page.route(checkoutUrl, (route) => route.fulfill({ body: "Hosted checkout" }));
    await page.route("**/api/v1/billing/topup", (route) => {
      const { amount_credits, idempotency_key } = route.request().postDataJSON();
      expect(amount_credits).toBe(20);
      expect(idempotency_key).toBeTruthy();
      return route.fulfill({ json: {
        owner_id: BILLING_ACTOR_ID, amount_credits, idempotency_key, checkout_url: checkoutUrl,
        status: "checkout_created", reused: false,
      } });
    });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await page.getByRole("button", { name: "Open chats" }).tap();
    await page.getByRole("button", { name: "Account menu" }).tap();
    await page.getByRole("menuitem", { name: "Billing", exact: true }).tap();
    const billing = page.getByRole("dialog").filter({ has: page.locator(".billing-page") });
    const addCredits = billing.getByRole("button", { name: "Add credits", exact: true });
    await expect(addCredits).toBeEnabled();
    await addCredits.tap();
    await page.getByRole("button", { name: "Continue to payment" }).tap();
    await expect(page).toHaveURL(checkoutUrl);
  });
});

test("keeps the shell visible while account content loads", async ({
  page,
}) => {
  let release: (() => void) | undefined;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/src/pages/settings.tsx", async (route) => {
    await pending;
    await route.continue();
  });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  await openAccountMenu(page);
  await page.getByRole("menuitem", { name: "Settings", exact: true }).click();
  await expect(
    page.getByRole("status").filter({ hasText: "Loading Account Settings..." }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Account menu", includeHidden: true }),
  ).toBeAttached();
  release?.();
  await expect(
    page.getByRole("dialog", { name: "Account Settings" }),
  ).toBeVisible();
});

async function expectUsable(control: Locator) {
  await expect(control).toBeEnabled();
  await control.scrollIntoViewIfNeeded();
  await expect(control).toBeVisible();
  const bounds = await control.evaluate((element) => {
    const rect = element.getBoundingClientRect();
    let left = 0;
    let right = window.innerWidth;
    for (
      let parent = element.parentElement;
      parent;
      parent = parent.parentElement
    ) {
      if (
        ["hidden", "clip", "auto", "scroll"].includes(
          getComputedStyle(parent).overflowX,
        )
      ) {
        const box = parent.getBoundingClientRect();
        left = Math.max(left, box.left + parent.clientLeft);
        right = Math.min(
          right,
          box.left + parent.clientLeft + parent.clientWidth,
        );
      }
    }
    return {
      left: rect.left,
      right: rect.right,
      visibleLeft: left,
      visibleRight: right,
    };
  });
  expect(bounds.left).toBeGreaterThanOrEqual(bounds.visibleLeft - 1);
  expect(bounds.right).toBeLessThanOrEqual(bounds.visibleRight + 1);
}

for (const width of [320, 390, 768, 1024, 1280]) {
  for (const textScale of [1, 1.25]) {
    test(`populated NyxBot settings remain usable at ${width}px with ${textScale * 100}% text`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
      await openAccountMenu(page);
      await page
        .getByRole("menuitem", { name: "Settings", exact: true })
        .click();
      await selectAccountSection(page, "Display");
      await setTextScale(page, textScale);
      await page.keyboard.press("Escape");
      await openNyxBotSettings(page);
      await expect(
        page.getByRole("heading", { name: "NyxBot settings" }),
      ).toBeVisible();
      await expect(page).toHaveTitle("nyxid - Home");
      await expect(page.getByRole("dialog", { name: "NyxBot settings" })).toBeVisible();

      await page.getByRole("button", { name: /^Permissions/ }).click();
      await expectUsable(page.getByRole("radiogroup", { name: "Access mode", exact: true }));
      await page.getByRole("button", { name: "NyxBot settings", exact: true }).click();
      await page.getByRole("button", { name: "Tasks & specialists", exact: true }).click();
      for (const label of [
        "Automatic task continuations",
        "Specialists working at once",
        "Group hand-offs per message",
        "Group hand-offs per hour",
      ]) {
        await expectUsable(
          page.getByRole("spinbutton", { name: label, exact: true }),
        );
      }

      const live = page.getByRole("spinbutton", {
        name: "Live specialists",
        exact: true,
      });
      await expectUsable(live);
      await live.fill("12");
      const bar = page.getByRole("region", { name: "Unsaved changes", exact: true });
      const save = bar.getByRole("button", { name: "Save changes", exact: true });
      await expectUsable(save);
      await save.click();
      const review = page.getByRole("dialog", { name: "Review changes", exact: true });
      await expect(review).toContainText("Live specialists");
      await review.getByRole("button", { name: "Save changes", exact: true }).click();
      await expect(bar).toHaveCount(0);

      await page.getByRole("button", { name: "NyxBot settings", exact: true }).click();
      await page.getByRole("button", { name: /^Automations/ }).click();
      const timezone = page.getByRole("combobox", {
        name: "Timezone",
        exact: true,
      });
      await expectUsable(timezone);
      await timezone.click();
      await page
        .getByRole("textbox", { name: "Search timezones" })
        .fill("Asia/Singapore");
      await page
        .getByRole("option", { name: /^Asia\/Singapore(?: \(browser\))?$/ })
        .click();
      for (const label of [
        "Minimum interval (minutes)",
        "Runs per hour",
        "Runs per day",
      ]) {
        await expectUsable(
          page.getByRole("spinbutton", { name: label, exact: true }),
        );
      }
      const hourly = page.getByRole("spinbutton", {
        name: "Runs per hour",
        exact: true,
      });
      await hourly.fill("4");
      await expectUsable(save);
      await save.click();
      await expect(review).toContainText("Runs per hour");
      await review.getByRole("button", { name: "Save changes", exact: true }).click();
      await expect(bar).toHaveCount(0);
      await page.getByRole("button", { name: "NyxBot settings", exact: true }).click();
      await page.getByRole("button", { name: /^Automations/ }).click();
      await expect(hourly).toHaveValue("4");
      await page.getByRole("button", { name: "NyxBot settings", exact: true }).click();
      await page.getByRole("button", { name: /^Chats & channels/ }).click();
      await page.getByRole("button", { name: "Connect another bot", exact: true }).click();
      const available = page.getByRole("list", {
        name: "Channel bots you can connect",
      });
      const selector = available.getByRole("combobox", {
        name: "Agent for NyxID Approvals",
        exact: true,
      });
      await expectUsable(selector);
      await selector.click();
      await page
        .getByRole("option", { name: "researcher", exact: true })
        .click();
      const connect = available.getByRole("button", {
        name: "Connect NyxID Approvals",
        exact: true,
      });
      await expectUsable(connect);
      await connect.click();
      const ownerLink = page.getByRole("region", {
        name: "Owner link",
        exact: true,
      });
      await expect(ownerLink).toContainText("nyxlink_");
      await expectUsable(
        ownerLink.getByRole("link", { name: "Open link", exact: true }),
      );
      await expectUsable(
        ownerLink.getByRole("button", { name: "Copy Link code", exact: true }),
      );
      const code = await ownerLink.locator("code").textContent();
      const renew = ownerLink.getByRole("button", {
        name: "New link",
        exact: true,
      });
      await expectUsable(renew);
      await renew.click();
      await expect(ownerLink.locator("code")).not.toHaveText(code ?? "");
      await page.getByRole("button", { name: "Back to Channels", exact: true }).click();

      const connected = page.getByRole("list", {
        name: "Connected channel bots",
        exact: true,
      });
      const assigned = connected.getByRole("combobox", {
        name: "Agent for NyxID Approvals",
        exact: true,
      });
      await expectUsable(assigned);
      await expect(assigned).toHaveText(/researcher/);
      await assigned.click();
      await page.getByRole("option", { name: "NyxBot", exact: true }).click();
      await expect(assigned).toHaveText(/NyxBot/);
      await expectUsable(
        connected.getByRole("button", {
          name: "Chats and posting",
          exact: true,
        }),
      );
      await connected
        .getByRole("button", { name: "Chats and posting", exact: true })
        .click();
      const chats = page.getByRole("list", {
        name: "Chats of NyxID Approvals",
        exact: true,
      });
      await expect(chats).toBeVisible();
      const replies = chats.getByRole("combobox", {
        name: "Replies in Team chat",
        exact: true,
      });
      await expectUsable(replies);
      await replies.click();
      await page
        .getByRole("option", { name: "Every message", exact: true })
        .click();
      await expect(replies).toHaveText(/Every message/);
      const members = chats.getByRole("combobox", {
        name: "Who can talk in Team chat",
        exact: true,
      });
      await expectUsable(members);
      await members.click();
      await page.getByRole("option", { name: "Only you", exact: true }).click();
      await expect(members).toHaveText(/Only you/);
      const posts = chats.getByRole("switch", {
        name: "Let the agent post in Team chat on its own",
        exact: true,
      });
      await expectUsable(posts);
      await posts.click();
      await expect(posts).toHaveAttribute("aria-checked", "true");
      await expectUsable(
        chats.getByRole("combobox", {
          name: "Agent for Team chat",
          exact: true,
        }),
      );
      await page.getByRole("button", { name: "Back to Channels", exact: true }).click();
      await expectUsable(
        page.getByRole("combobox", {
          name: "Who can talk to NyxID Approvals in private chats",
          exact: true,
        }),
      );
      const bounds = await page.getByRole("dialog").evaluate((main) => ({
        width: main.clientWidth,
        scrollWidth: main.scrollWidth,
      }));
      expect(bounds.scrollWidth).toBeLessThanOrEqual(bounds.width + 1);
      expect(new URL(page.url()).pathname).toBe("/assistant");
      expect(new URL(page.url()).searchParams.get("panel")).toBe("nyxbot");
    });
  }
}

for (const width of [390, 1280]) {
  test(`the sidebar reaches Settings and NyxBot settings at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
    await openAccountMenu(page);
    await page
      .getByRole("menuitem", { name: "Settings", exact: true })
      .click();
    await expect(
      page.getByRole("dialog", { name: "Account Settings" }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await openNyxBotSettings(page);
    await expect(
      page.getByRole("heading", { name: "NyxBot settings" }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Close chats" }),
    ).toHaveCount(0);
  });
}

test("direct entry and reload initialize the NyxBot page fixtures without a latched mock query", async ({
  page,
}) => {
  await page.addInitScript(() => {
    window.__nyxidAssistantHttpFaults = { nyxagentEnabled: true };
  });
  await page.route("**/api/v1/orgs", (route) =>
    route.fulfill({ json: { orgs: [] } }),
  );
  await page.route("**/api/v1/channel-bots?**", (route) =>
    route.fulfill({ json: { bots: [], total: 0 } }),
  );
  await page.goto("/assistant?panel=nyxbot");
  await expect(
    page.getByRole("heading", { name: "NyxBot settings" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Tasks & specialists", exact: true }).click();
  await expect(
    page.getByRole("spinbutton", { name: "Live specialists", exact: true }),
  ).toHaveValue("8");
  await page.reload();
  await expect(
    page.getByRole("heading", { name: "Tasks & specialists" }),
  ).toBeVisible();
  await expect(
    page.getByRole("spinbutton", { name: "Live specialists", exact: true }),
  ).toHaveValue("8");
  expect(new URL(page.url()).searchParams.get("panel")).toBe("nyxbot");
});

test("keeps the shell visible while lazy NyxBot page content loads", async ({
  page,
}) => {
  let release: (() => void) | undefined;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    "**/src/components/assistant/nyxbot-settings-content.tsx",
    async (route) => {
      await pending;
      await route.continue();
    },
  );
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  await openNyxBotSettings(page);
  await expect(
    page.getByRole("status").filter({ hasText: "Loading NyxBot settings..." }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Account menu", includeHidden: true }),
  ).toBeAttached();
  release?.();
  await expect(
    page.getByRole("heading", { name: "NyxBot settings" }),
  ).toBeVisible();
});

for (const width of [320, 390, 768, 1024, 1280]) {
  for (const textScale of [1, 1.25]) {
    test(`populated Billing and Usage stay usable at ${width}px with ${textScale * 100}% text`, async ({ page }) => {
      await page.setViewportSize({ width, height: 900 });
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
      await openAccountMenu(page);
      await page.getByRole("menuitem", { name: "Settings", exact: true }).click();
      const settings = page.getByRole("dialog", { name: "Account Settings" });
      await selectAccountSection(page, "Display");
      await setTextScale(settings, textScale);
      await page.keyboard.press("Escape");
      // On narrow viewports the account button sits in the closed drawer, so
      // focus returns to the drawer opener.
      const trigger = width < 768 ? "Open chats" : "Account menu";
      await openAccountMenu(page);
      await page.getByRole("menuitem", { name: "Billing", exact: true }).click();
      const billing = page.getByRole("dialog").filter({ has: page.locator(".billing-page") });
      await expect(billing).toBeVisible();
      const addCredits = billing.getByRole("button", { name: "Add credits", exact: true });
      await expectUsable(addCredits);
      await addCredits.click();
      const topup = page.getByRole("dialog", { name: "Add credits", exact: true });
      await expect(topup).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(topup).toHaveCount(0);
      await billing.getByRole("tab", { name: "Usage" }).click();
      await expect(billing.locator(".tab-usage-summary")).toBeVisible();
      await billing.getByRole("button", { name: "Usage explorer", exact: true }).click();
      await billing.locator("summary").filter({ hasText: "Example LLM", visible: true }).first().click();
      await billing.getByRole("combobox", { name: "Group by", exact: true }).click();
      await page.getByRole("option", { name: "Model", exact: true }).click();
      await expect(billing.getByText("Example model", { exact: true })).toBeVisible();
      await expectUsable(billing.getByRole("combobox", { name: "Time range", exact: true }));
      const bounds = await billing.evaluate((element) => ({ width: element.clientWidth, scroll: element.scrollWidth }));
      expect(bounds.scroll).toBeLessThanOrEqual(bounds.width + 1);
      await page.keyboard.press("Escape");
      await expect(billing).toHaveCount(0);
      await expect(page.getByRole("button", { name: trigger })).toBeFocused();
      await expect.poll(() => page.evaluate(() => document.body.style.pointerEvents)).not.toBe("none");
      await expect.poll(() => page.evaluate(() => document.body.hasAttribute("data-scroll-locked"))).toBe(false);
    });
  }
}

test("Settings deep link reload and Back preserve the current chat", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  await openAccountMenu(page);
  await page.getByRole("menuitem", { name: "Settings", exact: true }).click();
  const panel = page.getByRole("dialog", { name: "Account Settings" });
  await selectAccountSection(page, "Security");
  const address = page.url();
  await page.reload();
  await expect(panel.getByRole("navigation", { name: "Account Settings" }).getByRole("button", { name: "Security" })).toHaveAttribute("aria-current", "page");
  expect(page.url()).toBe(address);
  await page.goBack();
  await expect(panel).toHaveCount(0);
  expect(new URL(page.url()).searchParams.has("panel")).toBe(false);
  await page.goForward();
  await expect(panel).toBeVisible();
  await page.keyboard.press("Escape");
  await page.goBack();
  await expect(panel).toBeVisible();
});

test("a panel survives unresolved draft adoption and the completed chat stays mounted", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  await page.evaluate(() => {
    const original = globalThis.__nyxidAssistantHttpMock;
    if (!original) throw new Error("Missing chat fixture");
    let release: () => void;
    const pending = new Promise<void>((resolve) => { release = resolve; });
    Object.assign(window, { releaseDraft: () => release() });
    globalThis.__nyxidAssistantHttpMock = async (request) => {
      if (request.endpoint === "/assistant/nyxagent/turns" && request.init.method === "POST") await pending;
      return original(request);
    };
  });
  await sendMessage(page, "A delayed draft");
  await openAccountMenu(page);
  await page.getByRole("menuitem", { name: "Settings", exact: true }).click();
  const panel = page.getByRole("dialog", { name: "Account Settings" });
  await expect(panel).toBeVisible();
  await page.evaluate(() => (window as Window & { releaseDraft: () => void }).releaseDraft());
  await expect.poll(() => new URL(page.url()).searchParams.get("c")).toMatch(/^nyxa-/);
  expect(new URL(page.url()).searchParams.get("panel")).toBe("settings");
  await expect(panel).toBeVisible();
  const transcript = page.locator("[data-chat-transcript]");
  await expect(transcript.getByText("A delayed draft", { exact: true })).toBeAttached();
  await page.keyboard.press("Escape");
  await expect(transcript.getByText("A delayed draft", { exact: true })).toBeVisible();
  await expect(stopButton(page)).not.toBeVisible();
  await expect(page.locator("[data-composer-textbox]")).toBeEnabled();
});

test("an agent deep link keeps its panel through the latest-thread redirect", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  const agent = await page.evaluate(async () => {
    const response = await globalThis.__nyxidAssistantHttpMock?.({ endpoint: "/assistant/nyxagent/agents", init: {} });
    const data = await response?.json() as { agents: { id: string; name: string }[] };
    return data.agents.find((row) => row.name === "researcher")?.id;
  });
  expect(agent).toBeTruthy();
  await page.goto(`/assistant?mock=1&agent=${agent}&panel=settings&panelTab=security`);
  const panel = page.getByRole("dialog", { name: "Account Settings" });
  await expect(panel.getByRole("navigation", { name: "Account Settings" }).getByRole("button", { name: "Security" })).toHaveAttribute("aria-current", "page");
  await expect.poll(() => new URL(page.url()).searchParams.get("c")).toMatch(/^nyxa-/);
  expect(new URL(page.url()).searchParams.get("panel")).toBe("settings");
  await page.keyboard.press("Escape");
  await expect(page.getByText("Found 3 urgent issues: #12, #15 and #18.")).toBeVisible();
});

test("rendered assistant settings links open over their current chat and keep new-tab clicks", async ({ page, context }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
      await expect(page.getByRole("button", { name: "Account menu", includeHidden: true })).toBeAttached();
  await page.getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("c")).toMatch(/^nyxa-/);
  const conversation = new URL(page.url()).searchParams.get("c");
  await page.evaluate((id) => {
    const key = "nyxagent-http-fixture-v5";
    const state = JSON.parse(sessionStorage.getItem(key) ?? "null") as { rows: [string, { history: { messages: { role: string; text: string }[] } }][] };
    const row = state.rows.find(([rowId]) => rowId === id);
    const message = row?.[1].history.messages.find((item) => item.role === "assistant");
    if (!message) throw new Error("Missing assistant reply fixture");
    message.text = "Open [Security settings](/assistant?panel=settings&panelTab=security).";
    sessionStorage.setItem(key, JSON.stringify(state));
  }, conversation);
  await page.reload();
  const link = page.getByRole("link", { name: "Security settings", exact: true });
  await expect(link).toBeVisible();
  const popup = context.waitForEvent("page");
  await link.click({ button: "middle" });
  const newTab = await popup;
  await expect(newTab).toHaveURL(/panel=settings/);
  await newTab.close();
  await page.bringToFront();
  expect(new URL(page.url()).searchParams.get("panel")).toBeNull();
  await link.click();
  await expect(page.getByRole("dialog", { name: "Account Settings" }).getByRole("navigation", { name: "Account Settings" }).getByRole("button", { name: "Security" })).toHaveAttribute("aria-current", "page");
  expect(new URL(page.url()).searchParams.get("c")).toBe(conversation);
  await page.keyboard.press("Escape");
  await expect(link).toBeFocused();
});

test("closing pending top-up then Back never replays it after delayed wallet arrival", async ({ page }) => {
  let release: (() => void) | undefined;
  const pending = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/api/v1/billing/wallet/readiness", async (route) => {
    await pending;
    await route.fulfill({ json: billingReadiness(billingWallet({ owner_id: BILLING_ACTOR_ID })) });
  });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.goto("/assistant?mock=1&panel=billing&panelTab=billing&panelAction=topup");
  const panel = page.getByRole("dialog", { name: "Billing & Usage" });
  await expect(panel).toBeVisible();
  await panel.getByRole("button", { name: "Close", exact: true }).click();
  await expect(panel).toHaveCount(0);
  release?.();
  await page.goBack();
  await expect(panel).toBeVisible();
  expect(new URL(page.url()).searchParams.has("panelAction")).toBe(false);
  await expect(panel.getByRole("button", { name: "Add credits", exact: true })).toBeEnabled();
  await expect(page.getByRole("dialog", { name: "Add credits", exact: true })).toHaveCount(0);
});
