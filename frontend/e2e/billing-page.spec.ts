import { mockDashboard } from "./managed-onboarding-fixtures";
import { billingSection } from "./settings-clarity-fixtures";
import { expect, test, type Page, type Locator } from "@playwright/test";
import {
  billingAgentUsage,
  billingAllowance,
  billingBenefitPreview,
  billingCatalog,
  billingGrant,
  billingRow,
  billingUsage,
  billingWallet, billingReadiness,
  billingExpandedAllowances,
  billingExpandedRows,
} from "../src/test/billing-fixture";

test("detail Add credits returns focus after pending refusal and each close action", async ({ page }) => {
  await billingApi(page);
  await page.route("**/api/v1/billing/profile", route => route.fulfill({ json: {
    owner_id: "11111111-1111-4111-8111-111111111111", version: 1,
    customer_type: "company", legal_name: "Focus regression", registration_number: null, tax_id: null, address: null,
    source: "user_profile", updated_at: null, lago_sync_status: "pending_retry", lago_synced_version: 0, lago_synced_at: null,
  } }));
  const topups: string[] = [];
  page.on("request", request => {
    if (request.method() === "POST" && new URL(request.url()).pathname === "/api/v1/billing/topup") topups.push(request.url());
  });
  for (const viewport of [{ width: 1462, height: 634 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    await page.goto("/billing?tab=billing&section=billing/topup");
    const pane = page.locator('[data-grouped-section="billing/topup"]:visible');
    const invoker = pane.getByRole("button", { name: "Add credits", exact: true });
    const registeredTrigger = page.locator('button[aria-haspopup="dialog"]').filter({ hasText: "Add credits" });
    await expect(invoker).toBeVisible();
    await expect(registeredTrigger).toHaveCount(1);
    await expect(registeredTrigger).toBeHidden();
    for (const close of ["Cancel", "Escape", "Close"]) {
      await invoker.click();
      const modal = page.getByRole("dialog", { name: "Add credits", exact: true });
      await modal.getByRole("button", { name: "Continue to payment", exact: true }).click();
      await expect(modal.getByRole("alert")).toContainText("not ready for payment");
      if (close === "Escape") await page.keyboard.press("Escape");
      else await modal.getByRole("button", { name: close, exact: true }).click();
      await expect(modal).toHaveCount(0);
      await expect(invoker).toBeFocused();
      await expect(registeredTrigger).toBeHidden();
    }
  }
  expect(topups).toEqual([]);
});

async function billingApi(page: Page) {
  await mockDashboard(page);
  await page.route("**/api/v1/users/me", (route) =>
    route.fulfill({
      json: {
        id: "test-user",
        email: "test@example.test",
        display_name: "Billing test",
        is_admin: false,
        is_active: true,
        email_verified: true,
        created_at: "2026-09-01T00:00:00Z",
        onboarding_completed: true,
        capabilities: { billing_available: true },
      },
    }),
  );
  await page.route("**/api/v1/catalog?**", (route) =>
    route.fulfill({ json: { entries: billingCatalog } }),
  );
  await page.route("**/api/v1/api-keys/usage?**", (route) =>
    route.fulfill({
      json: {
        usage: [billingAgentUsage()],
        days: 7,
        since: "2026-10-01T00:00:00Z",
      },
    }),
  );
  await page.route("**/api/v1/billing/wallet/readiness", (route) =>
    route.fulfill({ json: billingReadiness(billingWallet()) }),
  );
  await page.route("**/api/v1/billing/benefits?**", (route) =>
    route.fulfill({ json: billingBenefitPreview() }),
  );
  await page.route("**/api/v1/billing/grants", (route) =>
    route.fulfill({
      json: { grants: [billingGrant()], page: 1, per_page: 50, total: 1 },
    }),
  );
  await page.route("**/api/v1/billing/allowances", (route) =>
    route.fulfill({
      json: {
        allowances: (
          [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "images",
          ] as const
        ).map((metric) => billingAllowance(metric)),
      },
    }),
  );
  await page.route("**/api/v1/billing/usage?**", (route) =>
    route.fulfill({
      json: billingUsage(
        new URL(route.request().url()).searchParams.get("period") === "24h"
          ? []
          : [
              billingRow(),
              billingRow({
                service_slug: "free-service",
                billable: false,
                estimated_credits_micros: 0,
                grant_credits_micros: 0,
              }),
            ],
      ),
    }),
  );
  await page.route("**/api/v1/billing/topups?**", (route) =>
    route.fulfill({
      json: {
        owner_id: "test-user",
        topups: [
          {
            id: "purchase",
            created_at: "2026-09-25T00:00:00Z",
            amount_credits: 100,
            status: "paid",
            receipt_available: true,
            lago_invoice_id: "invoice",
            invoice_number: "INV-1",
            credits_expire_at: "2027-09-25T00:00:00Z",
          },
        ],
        page: 1,
        per_page: 10,
        total: 1,
      },
    }),
  );
}

async function selectMetrics(page: Page, scope: Locator, names: RegExp[]) {
  await scope.getByRole("button", { name: "Filter metrics" }).click();
  const picker = page.getByRole("dialog");
  const clear = picker.getByRole("button", { name: "Clear", exact: true });
  if (await clear.isEnabled()) await clear.click();
  for (const name of names) {
    await picker.getByRole("checkbox", { name }).focus();
    await page.keyboard.press("Enter");
    await expect(picker.getByRole("checkbox", { name })).toHaveAttribute(
      "aria-checked",
      "true",
    );
  }
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await picker.getByRole("button", { name: "Done", exact: true }).click();
}

test("restores an existing session without a presentation hint before entering Billing", async ({ page }) => {
  await billingApi(page);
  expect((await page.context().cookies()).some(cookie => cookie.name === "nyxid_app_hint")).toBe(false);
  await page.route("**/api/v1/users/me", async route => {
    await new Promise(resolve => setTimeout(resolve, 250));
    await route.fallback();
  });
  await page.goto("/billing");
  await expect(page.getByRole("tab", { name: "Billing", exact: true })).toBeVisible();
  await expect(page).toHaveURL(/\/billing$/);
  await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible();
});

for (const width of [1440, 768, 390, 320]) {
  test(`expanded allowances and quantities stay compact at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1100 });
    await billingApi(page);
    await page.route("**/api/v1/billing/allowances", (route) =>
      route.fulfill({ json: { allowances: billingExpandedAllowances() } }),
    );
    await page.route("**/api/v1/billing/usage?**", (route) =>
      route.fulfill({ json: billingUsage(billingExpandedRows()) }),
    );
    await page.route("**/api/v1/billing/benefits?**", (route) =>
      route.fulfill({ json: billingBenefitPreview(billingExpandedAllowances()) }),
    );
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto("/billing");
    await expect(
      page.getByRole("tab", { name: "Billing", exact: true }),
    ).toHaveAttribute("data-state", "active");
    await expect(
      page.getByRole("tab", { name: "Billing", exact: true }),
    ).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
    await billingSection(page, "billing/benefits");
    const allowance = page.locator(".benefit-disclosure").filter({
      has: page.locator(".compact-benefit-label > strong", {
        hasText: "Example LLM",
      }),
    });
    await allowance.locator("summary").first().click();
    const inspector = page.getByRole("region", {
      name: "Selected allowance balances",
    });
    await expect(inspector.locator(".allowance-balance")).toHaveCount(2);
    await expect(inspector).toContainText("95,250,308");
    await expect(inspector).toContainText("536,202");
    await expect(inspector.getByText("Resets / expires")).toHaveCount(1);
    await expect(
      inspector.getByRole("meter", { name: "input tokens allowance 1 used" }),
    ).toHaveAttribute("aria-valuenow", "100");
    const remainingGauge = inspector.getByRole("meter", {
      name: "input tokens allowance 2 used",
    });
    const primaryColor = await inspector
      .locator(".allowance-gauge-legend .allowance-consumed")
      .evaluate((node) => getComputedStyle(node).backgroundColor);
    await expect(remainingGauge.locator(".allowance-consumed")).toHaveCSS(
      "background-color",
      primaryColor,
    );
    expect(
      await remainingGauge
        .locator(".allowance-reserved")
        .evaluate((node) => getComputedStyle(node).backgroundImage),
    ).toContain("repeating-linear-gradient");
    await selectMetrics(page, allowance, [/^output tokens/, /^images/]);
    await expect(
      inspector.getByText("output tokens", { exact: true }),
    ).toBeVisible();
    await expect(inspector.getByText("images", { exact: true })).toBeVisible();
    await expect(
      inspector.getByText("input tokens", { exact: true }),
    ).toHaveCount(0);
    await expect(inspector.locator(".allowance-balance")).toHaveCount(4);
    for (const header of await inspector
      .locator(".allowance-balance > header")
      .all()) {
      expect(
        await header.evaluate((node) => node.scrollWidth <= node.clientWidth),
      ).toBe(true);
    }
    expect(
      (await allowance.locator(".benefit-expanded").boundingBox())!.height,
    ).toBeLessThan(1200);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await page.setViewportSize({ width, height: 2200 });
    await page.mouse.move(0, 0);
    await allowance.screenshot({
      path: `/tmp/settings-clarity-billing-billing-allowances-expanded-${width}.png`,
      animations: "disabled",
    });
    if (width === 1440) {
      await page.getByRole("button", { name: "Switch to dark mode" }).click();
      await allowance.screenshot({
        path: "/tmp/settings-clarity-billing-billing-allowances-expanded-dark.png",
        animations: "disabled",
      });
      await page.getByRole("button", { name: "Switch to light mode" }).click();
    }
    await page.getByRole("tab", { name: "Usage", exact: true }).click();
    await expect(
      page.getByRole("tab", { name: "Usage", exact: true }),
    ).toHaveAttribute("data-state", "active");
    await expect(
      page.getByRole("tab", { name: "Usage", exact: true }),
    ).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
    await billingSection(page, "usage/charts");
    await expect(
      page.locator(".usage-explorer .usage-quantity-chart").first(),
    ).toBeVisible();
    await expect(page.locator(".usage-explorer table")).toHaveCount(0);
    await billingSection(page, "usage/explorer");
    const service = page.locator(".expandable-service").filter({
      has: page.locator(".expandable-name > strong", {
        hasText: "Example LLM",
      }),
    });
    await service.locator("summary").first().click();
    const graph = service.locator(".usage-quantity-chart");
    await expect(graph).toBeVisible();
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(1);
    await expect(graph.locator(".recharts-line-dot")).toHaveCount(8);
    await expect(
      graph.getByRole("combobox", { name: "Compare quantities by" }),
    ).toHaveText("Model");
    await expect(graph.locator(".quantity-chart-totals")).toContainText(
      "24,192,034",
    );
    await expect(
      graph.getByRole("button", { name: "Filter metrics" }),
    ).toContainText("1 selected");
    await graph.getByRole("button", { name: "Filter metrics" }).click();
    const picker = page.getByRole("dialog");
    await picker.getByRole("checkbox", { name: /^output tokens/ }).click();
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(2);
    if (width === 1440) {
      await picker.screenshot({
        path: "/tmp/settings-clarity-billing-billing-metric-picker-light.png",
        animations: "disabled",
      });
    }
    await picker.getByRole("button", { name: "Done", exact: true }).click();
    await expect(
      graph.getByRole("button", { name: "Filter metrics" }),
    ).toContainText("2 selected");
    await graph
      .getByRole("button", {
        name: "Remove metric: output tokens",
        exact: true,
      })
      .click();
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(1);
    await selectMetrics(page, graph, [
      /^input tokens/,
      /^output tokens/,
      /^images/,
    ]);
    const tokens = graph.getByRole("region", {
      name: "tokens comparison",
      exact: true,
    });
    const images = graph.getByRole("region", {
      name: "images comparison",
      exact: true,
    });
    await expect(tokens.locator(".recharts-line-curve")).toHaveCount(2);
    await expect(tokens.locator(".recharts-line-dot")).toHaveCount(16);
    await expect(images.locator(".recharts-line-curve")).toHaveCount(1);
    await expect(images.locator(".quantity-chart-totals dd")).toHaveText("0");
    await expect(tokens.locator(".quantity-chart-totals")).toContainText(
      "2,814,729",
    );
    await expect(page.locator(".recharts-sector")).toHaveCount(0);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await page.mouse.move(0, 0);
    await service.screenshot({
      path: `/tmp/settings-clarity-billing-billing-quantities-expanded-${width}.png`,
      animations: "disabled",
    });
    await tokens.getByRole("button", { name: "Next categories" }).click();
    await expect(tokens.locator(".recharts-line-dot")).toHaveCount(6);
    await expect(images.locator(".recharts-line-dot")).toHaveCount(8);
    await graph
      .getByRole("combobox", { name: "Compare quantities by" })
      .click();
    await page.getByRole("option", { name: "Metric", exact: true }).click();
    await expect(tokens.locator(".recharts-line-dot")).toHaveCount(2);
    await expect(images.locator(".recharts-line-dot")).toHaveCount(1);
    await selectMetrics(page, graph, [
      /^input tokens/,
      /^output tokens/,
      /^cache-read tokens/,
      /^cache-write tokens/,
      /^tokens /,
    ]);
    await expect(graph.locator(".recharts-line-dot")).toHaveCount(5);
    await expect(graph.locator(".quantity-chart-totals")).toContainText(
      "837,541,120",
    );
    await graph.getByText("Exact quantities", { exact: true }).click();
    await expect(graph.locator(".quantity-exact-values")).toContainText(
      "24,192,034",
    );
    await expect(graph.locator(".quantity-exact-values")).toContainText(
      "837,541,120",
    );
    await graph
      .getByRole("button", { name: "Clear filters", exact: true })
      .click();
    await expect(
      graph.getByText("Select metrics to display usage"),
    ).toBeVisible();
    await expect(graph.locator(".quantity-unit-panel")).toHaveCount(1);
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(0);
    await expect(graph.locator(".recharts-line-dot")).toHaveCount(0);
    await expect(
      graph.locator(".recharts-cartesian-grid-horizontal line"),
    ).not.toHaveCount(0);
    await expect(graph.locator(".recharts-xAxis-tick-labels")).toContainText(
      "Total",
    );
    await expect(graph.locator(".recharts-xAxis-tick-labels")).toContainText(
      "images",
    );
    await expect(
      graph.locator(
        ".recharts-yAxis-tick-labels .recharts-cartesian-axis-tick-value",
      ),
    ).toHaveCount(0);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await page.mouse.move(0, 0);
    await graph.screenshot({
      path: `/tmp/settings-clarity-billing-billing-quantity-empty-${width}.png`,
      animations: "disabled",
    });
    if (width === 1440) {
      await page.getByRole("button", { name: "Switch to dark mode" }).click();
      await graph.screenshot({
        path: "/tmp/settings-clarity-billing-billing-quantity-empty-dark.png",
        animations: "disabled",
      });
      await page.getByRole("button", { name: "Switch to light mode" }).click();
    }
    await graph
      .getByRole("button", { name: "Choose metrics", exact: true })
      .focus();
    await page.keyboard.press("Enter");
    const emptyPicker = page.getByRole("dialog");
    await expect(
      emptyPicker.getByRole("checkbox", { name: /^input tokens/ }),
    ).not.toBeChecked();
    await emptyPicker.getByRole("checkbox", { name: /^input tokens/ }).click();
    await emptyPicker.getByRole("checkbox", { name: /^output tokens/ }).click();
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(1);
    await emptyPicker
      .getByRole("button", { name: "Done", exact: true })
      .click();
    await expect(
      graph.getByRole("button", { name: "Choose metrics", exact: true }),
    ).toHaveCount(0);
    await expect(graph.locator(".recharts-line-curve")).toHaveCount(1);
    await graph
      .getByRole("combobox", { name: "Compare quantities by" })
      .click();
    await page.getByRole("option", { name: "Model", exact: true }).click();
    await graph
      .getByRole("button", { name: "Clear filters", exact: true })
      .click();
    await expect(graph.getByRole("img")).toHaveAttribute(
      "aria-label",
      /^Empty quantity graph by model: Model 1;.*Model 8/,
    );
    await graph.getByRole("button", { name: "Next categories" }).click();
    await expect(graph.getByRole("img")).toHaveAttribute(
      "aria-label",
      /^Empty quantity graph by model: Model 9; Model 10; Model 11/,
    );
    await expect(
      graph.getByRole("button", { name: "Choose metrics", exact: true }),
    ).toBeVisible();
    await selectMetrics(page, graph, [/^input tokens/, /^output tokens/]);
    if (width === 1440) {
      await graph.getByText("Exact quantities", { exact: true }).click();
      await page.getByRole("button", { name: "Switch to dark mode" }).click();
      await page.mouse.move(0, 0);
      await service.screenshot({
        path: "/tmp/settings-clarity-billing-billing-quantities-expanded-dark.png",
        animations: "disabled",
      });
      await graph.getByRole("button", { name: "Filter metrics" }).click();
      await page.getByRole("dialog").screenshot({
        path: "/tmp/settings-clarity-billing-billing-metric-picker-dark.png",
        animations: "disabled",
      });
      await page
        .getByRole("dialog")
        .getByRole("button", { name: "Done", exact: true })
        .click();
      await expect(
        graph.locator(".quantity-chart-totals dd").first(),
      ).toHaveCSS("color", "rgb(239, 239, 241)");
      await expect(
        graph.locator(".recharts-cartesian-axis-tick-value").first(),
      ).toHaveCSS("fill", "rgb(186, 186, 193)");
      await page.getByRole("button", { name: "Switch to light mode" }).click();
    }
    await expect(service.getByRole("tab", { name: /^Records/ })).toHaveCount(0);
    await expect(service.locator(".meter-record")).toHaveCount(0);
    await expect(
      service.getByRole("region", { name: "Funding composition" }),
    ).toBeVisible();
    await expect(service.locator(".funding-track")).toHaveAttribute(
      "aria-label",
      /Funding: Credit grants:/,
    );
    await service.screenshot({
      path: `/tmp/settings-clarity-billing-billing-visual-expanded-${width}.png`,
      animations: "disabled",
    });
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    expect(errors).toEqual([]);
  });

  test(`the actual billing route renders the refreshed design at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1100 });
    await billingApi(page);
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto("/billing");
    await expect(
      page.getByRole("heading", { name: "Billing & Usage", exact: true }),
    ).toBeVisible();
    await expect(
      page
        .getByLabel("Current available benefits", { exact: true })
        .locator('p[title="96.5"]'),
    ).toBeVisible();
    await expect(
      page.getByRole("tab", { name: "Billing", exact: true }),
    ).toHaveAttribute("data-state", "active");
    const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
    await expect(benefits.locator('p[title="96.5"]')).toBeVisible();
    expect((await benefits.boundingBox())!.height).toBeLessThan(170);
    await expect(benefits.getByText("Individual grants")).not.toBeVisible();
    await expect(
      benefits.getByText("Free allowances", { exact: true }),
    ).not.toBeVisible();
    await expect(
      benefits.getByRole("button", { name: "Add credits", exact: true }),
    ).toBeVisible();
    await billingSection(page, "billing/benefits");
    await expect(benefits.getByText("Individual grants")).toBeVisible();
    await expect(
      benefits.getByText(/Available: 1.5 credits · Held:/),
    ).toBeVisible();
    await billingSection(page, "billing/benefits");
    // #1673 replaced the image with a focusable stacked meter. Keyboard
    // focus exposes the full allowance breakdown for every viewport.
    await page
      .getByRole("meter", { name: "Example LLM free usage used" })
      .focus();
    const tooltip = page.getByRole("tooltip");
    await expect(tooltip.locator("li")).toHaveCount(5);
    await expect(tooltip.locator("li")).toHaveText([
      "Input tokens · 800 of 1K left",
      "Output tokens · 800 of 1K left",
      "Cache-read tokens · 800 of 1K left",
      "Cache-write tokens · 800 of 1K left",
      "Images · 800 of 1K left",
    ]);
    await expect(
      page.getByRole("meter", { name: "Example LLM free usage used" }),
    ).toHaveAttribute(
      "aria-valuetext",
      /Input tokens 10% used; Output tokens 10% used; Cache-read tokens 10% used; Cache-write tokens 10% used; Images 10% used/,
    );
    // The focus-driven full breakdown closes when focus leaves the meter.
    await page.keyboard.press("Tab");
    await expect(page.getByRole("tooltip")).toHaveCount(0);
    await page.getByRole("button", { name: "About free usage" }).click();
    await expect(page.getByRole("tooltip")).toContainText(
      "before credit grants",
    );
    await expect(page.locator(".benefit-disclosure[open]")).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(page.getByRole("tooltip")).toHaveCount(0);
    await page.getByRole("tab", { name: "Usage", exact: true }).click();
    await expect(benefits).toContainText("96.5 credits");
    await expect(benefits.getByText("Individual grants")).toHaveCount(0);
    await billingSection(page, "billing/activity");
    await expect(
      page.locator(".billing-activity .recharts-line-curve"),
    ).toHaveCount(2);
    await expect(page.locator(".billing-page .recharts-sector")).toHaveCount(0);
    await expect(
      page.getByRole("img", {
        name: "Daily activity: 29 requests and 2 errors across 7 UTC days",
      }),
    ).toBeVisible();
    await page
      .locator(".billing-activity")
      .screenshot({ path: `/tmp/settings-clarity-billing-billing-activity-${width}.png` });
    await billingSection(page, "usage/explorer");
    if (width < 480) await page.setViewportSize({ width, height: 1800 });
    await page
      .locator(".usage-explorer")
      .screenshot({ path: `/tmp/settings-clarity-billing-billing-usage-${width}.png` });
    if (width < 480) await page.setViewportSize({ width, height: 1100 });
    await billingSection(page, "usage/explorer");
    if (width === 1440) {
      await page.getByRole("button", { name: "Switch to dark mode" }).click();
      const foreground = await page
        .locator(".usage-explorer .usage-explorer-heading")
        .evaluate((node) => getComputedStyle(node).color);
      await expect(page.getByRole("combobox", { name: "Group by" })).toHaveCSS(
        "color",
        foreground,
      );
      await billingSection(page, "billing/activity");
      await page.locator(".billing-activity").screenshot({ path: "/tmp/settings-clarity-billing-billing-activity-dark.png" });
      await billingSection(page, "usage/explorer");
      await page
        .locator(".usage-explorer")
        .screenshot({ path: "/tmp/settings-clarity-billing-billing-usage-dark.png" });
      await page.getByRole("button", { name: "Switch to light mode" }).click();
    }
    const serviceSummary = page
      .locator(".expandable-service")
      .filter({
        has: page.locator(".expandable-name > strong", {
          hasText: "Example LLM",
        }),
      })
      .locator("summary")
      .first();
    await serviceSummary.focus();
    await page.keyboard.press("Enter");
    const expanded = page.locator(".expandable-service[open]");
    await expect(expanded.locator(".usage-quantity-chart")).toBeVisible();
    await expect(
      expanded.getByRole("region", { name: "Funding composition" }),
    ).toBeVisible();
    await expect(page.getByRole("tab", { name: /^Records/ })).toHaveCount(0);
    await expect(page.locator(".meter-record")).toHaveCount(0);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await expect(
      page.getByRole("combobox", { name: "Time range", exact: true }),
    ).toHaveText("Last 30 days");
    await page.getByRole("button", { name: "Filter services" }).click();
    await expect(
      page
        .getByRole("dialog")
        .getByRole("checkbox", { name: /Unused service/ }),
    ).toHaveCount(0);
    // Services and Metrics share the same immediate checkbox selection.
    await page
      .getByRole("dialog")
      .getByRole("checkbox", { name: /Example LLM/ })
      .click();
    await expect(
      page.getByRole("button", { name: "Filter services" }),
    ).toContainText("1 selected");
    await expect(
      page
        .getByRole("dialog")
        .getByRole("button", { name: "Apply", exact: true }),
    ).toHaveCount(0);
    await page
      .getByRole("dialog")
      .getByRole("checkbox", { name: /Free service/ })
      .click();
    await expect(
      page.getByRole("button", { name: "Filter services" }),
    ).toContainText("2 selected");
    await expect(
      page.getByRole("button", {
        name: "Remove service: Free service",
        exact: true,
      }),
    ).toBeVisible();
    if (width === 1440) {
      await page.getByRole("dialog").screenshot({
        path: "/tmp/settings-clarity-billing-billing-services-picker-light.png",
        animations: "disabled",
      });
    }

    await page
      .getByRole("dialog")
      .getByRole("button", { name: "Done", exact: true })
      .click();
    await page
      .getByRole("button", {
        name: "Remove service: Free service",
        exact: true,
      })
      .click();
    await expect(page.locator(".expandable-name > strong")).toHaveText([
      "Example LLM",
    ]);
    await page.reload();
    await expect(
      page.getByRole("button", { name: /Edit service filter:.*Example LLM/ }),
    ).toBeVisible();
    await page
      .getByRole("combobox", { name: "Time range", exact: true })
      .click();
    await page.getByRole("option", { name: "Last 24 hours" }).click();
    await expect(
      page.getByRole("button", {
        name: "Remove service: Example LLM",
        exact: true,
      }),
    ).toHaveCount(0);
    await expect(page.getByText("No usage in this period.")).toBeVisible();
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    expect(errors).toEqual([]);
  });
}

test("top-up and receipt buttons use the billing API", async ({
  page,
  context,
}) => {
  await billingApi(page);
  await context.route("https://billing.example.test/**", (route) =>
    route.fulfill({ body: "Payment provider response" }),
  );
  const checkouts: Record<string, unknown>[] = [];
  await page.route("**/api/v1/billing/topup", async (route) => {
    expect(route.request().method()).toBe("POST");
    const request = route.request().postDataJSON();
    checkouts.push(request);
    await route.fulfill({
      json: {
        owner_id: "test-user",
        checkout_url: "https://billing.example.test/checkout",
        amount_credits: request.amount_credits,
        idempotency_key: request.idempotency_key,
        reused: false,
        status: "checkout_created",
      },
    });
  });
  await page.route("**/api/v1/billing/invoices/invoice/download", (route) =>
    route.fulfill({
      json: { file_url: "https://billing.example.test/receipt" },
    }),
  );
  await page.goto("/billing");
  await billingSection(page, "billing/topup");
  const popupPromise = page.waitForEvent("popup");
  await page.getByRole("button", { name: "Download receipt" }).click();
  const receipt = await popupPromise;
  await expect(receipt).toHaveURL("https://billing.example.test/receipt");
  await receipt.close();
  await page.getByRole("button", { name: "Add credits" }).click();
  const dialog = page.getByRole("dialog", { name: "Add credits" });
  const input = dialog.getByRole("spinbutton");
  const continueButton = dialog.getByRole("button", { name: "Continue to payment" });
  await expect(input).toHaveValue("20");
  await expect(dialog.getByRole("button", { name: "US$20", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(dialog.locator("#topup-total")).toHaveText("20 credits · Subtotal: USD 20.00");
  await input.fill("19");
  await expect(dialog.locator("#topup-total")).toHaveText("19 credits · Subtotal: USD 19.00");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await page.getByRole("button", { name: "Add credits" }).click();
  await expect(input).toHaveValue("20");
  await expect(dialog.getByRole("button", { name: "US$20", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(dialog.locator("#topup-total")).toHaveText("20 credits · Subtotal: USD 20.00");
  const presets = dialog.getByRole("button", { name: /^US\$(20|50|100|500)$/ });
  await expect(presets).toHaveText(["US$20", "US$50", "US$100", "US$500"]);
  for (const amount of ["20", "50", "100", "500"]) {
    await presets.filter({ hasText: new RegExp(`^US\\$${amount}$`) }).click();
    await expect(input).toHaveValue(amount);
  }
  await input.fill("9");
  await expect(continueButton).toBeDisabled();
  await input.fill("10");
  await expect(continueButton).toBeEnabled();
  await input.fill("37");
  await expect(continueButton).toBeEnabled();
  await expect(dialog.locator("#topup-total")).toHaveText("37 credits · Subtotal: USD 37.00");
  await input.fill("10000000");
  await expect(continueButton).toBeEnabled();
  await input.fill("10000001");
  await expect(continueButton).toBeDisabled();
  await input.fill("9223372036854775808");
  await expect(continueButton).toBeDisabled();
  await input.fill("20");
  await continueButton.click();
  await expect(page).toHaveURL("https://billing.example.test/checkout");
  expect(checkouts).toHaveLength(1);
  expect(checkouts[0]).toMatchObject({ amount_credits: 20 });
  expect(checkouts[0]!.idempotency_key).toMatch(/^[\da-f-]{36}$/);
});

test("Stripe purchases display credits, payment totals, and the hosted document independently", async ({
  page,
  context,
}) => {
  await billingApi(page);
  await page.route("**/api/v1/billing/wallet/readiness", (route) => route.fulfill({
    json: billingReadiness(billingWallet({
      stripe_funded: true,
      stripe_purchase_offer: { unit_amount_minor: 80, minimum_credits: 13, maximum_credits: 500 },
    })),
  }));
  await page.route("**/api/v1/billing/topups?**", (route) => route.fulfill({
    json: {
      owner_id: "test-user", total: 2, page: 1, per_page: 10,
      topups: [{
        id: "stripe-purchase", amount_credits: 100, status: "credits_available",
        created_at: "2026-09-25T00:00:00Z", receipt_available: false,
        stripe: { currency: "usd", subtotal_minor: 10000,
          total_minor: 10000, document_available: true },
      }, {
        id: "adjusted-purchase", amount_credits: 100, status: "payment_reversed",
        created_at: "2026-09-24T00:00:00Z", receipt_available: false,
        stripe: { currency: "usd", subtotal_minor: 10000,
          total_minor: 10000, refunded_minor: 1000, document_available: true,
          reversals: [{ kind: "refund", provider_status: "succeeded", resolution_status: "applied",
            amount_minor: 1000, returned_credits: 10 }] },
      }],
    },
  }));
  await page.route("**/api/v1/billing/topups/stripe-purchase/document", (route) =>
    route.fulfill({ json: { file_url: "https://invoice.stripe.com/i/purchase-fixture" } }),
  );
  await context.route("https://invoice.stripe.com/**", (route) => route.fulfill({ body: "Fixture document" }));
  await page.goto("/billing");
  await billingSection(page, "billing/topup");
  await expect(page.getByRole("button", { name: "Manage payment methods" })).toBeVisible();
  await expect(page.getByText("Billing & invoice details", { exact: true })).toBeVisible();
  const purchase = page.getByRole("row").filter({ hasText: "Credits available" });
  await expect(purchase.getByRole("cell", { name: "100", exact: true })).toBeVisible();
  await expect(purchase.getByRole("cell", { name: "$100.00", exact: true })).toBeVisible();
  await expect(purchase.getByText(/Includes .* tax/)).toHaveCount(0);
  const adjusted = page.getByRole("row").filter({ hasText: "Payment adjustment" });
  await expect(adjusted.getByText("Refunded $10.00")).toBeVisible();
  await expect(adjusted.getByText("Credits reversed: 10")).toBeVisible();

  await page.getByRole("button", { name: "Add credits" }).click();
  const dialog = page.getByRole("dialog", { name: "Add credits" });
  await expect(dialog.getByRole("spinbutton")).toHaveValue("25");
  await expect(dialog.getByText("25 credits · Subtotal: USD 20.00", { exact: true })).toBeVisible();
  await expect(dialog.getByText(/Purchased credits expire one year after payment/)).toBeVisible();
  await dialog.getByRole("button", { name: "US$50", exact: true }).click();
  await expect(dialog.getByText("62 credits · Subtotal: USD 49.60", { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");

  const popup = page.waitForEvent("popup");
  await purchase.getByRole("button", { name: "View purchase document" }).click();
  const document = await popup;
  await expect(document).toHaveURL("https://invoice.stripe.com/i/purchase-fixture");
  await document.close();
});

test("top-up history pages on the server and resumes a pending payment", async ({
  page,
}) => {
  await billingApi(page);
  const requests: string[] = [];
  await page.route("**/api/v1/billing/topups?**", (route) => {
    const params = new URL(route.request().url()).searchParams;
    requests.push(params.toString());
    const currentPage = Number(params.get("page"));
    return route.fulfill({
      json: {
        owner_id: "test-user",
        page: currentPage,
        per_page: 10,
        total: 11,
        topups: Array.from(
          { length: currentPage === 1 ? 10 : 1 },
          (_, index) => ({
            id: `${currentPage}-${index}`,
            created_at: "2026-09-25T00:00:00Z",
            amount_credits: 100,
            status: currentPage === 1 ? "paid" : "pending",
            receipt_available: false,
            checkout_url:
              currentPage === 2 ? "https://billing.example.test/resume" : null,
          }),
        ),
      },
    });
  });
  await page.route("https://billing.example.test/resume", (route) =>
    route.fulfill({ body: "Payment provider response" }),
  );
  await page.goto("/billing?period=90d&section=billing%2Ftopup");
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await expect(page.getByText("Page 2 of 2")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Next", exact: true }),
  ).toBeDisabled();
  await page.getByRole("combobox", { name: "Top-up history period" }).click();
  await page.getByRole("option", { name: "Last 7 days" }).click();
  await expect(page.getByText("Page 1 of 2")).toBeVisible();
  expect(requests).toEqual(
    expect.arrayContaining([
      "page=1&per_page=10&period=30d",
      "page=2&per_page=10&period=30d",
      "page=1&per_page=10&period=7d",
    ]),
  );
  await expect(page).toHaveURL(/period=90d/);
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await page.getByRole("button", { name: "Resume payment" }).click();
  await expect(page).toHaveURL("https://billing.example.test/resume");
});

for (const width of [1440, 390]) {
  test(`available benefits retain long grant details across pages and tabs at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    await billingApi(page);
    await page.route("**/api/v1/billing/benefits?**", (route) => {
      const pageNumber = Number(
        new URL(route.request().url()).searchParams.get("page"),
      );
      const data = billingBenefitPreview();
      data.total_grants = 51;
      data.page = pageNumber;
      data.grants[0]!.id = `grant-${pageNumber}`;
      data.grants[0]!.reason = `Grant ${pageNumber} ` + "longlabel".repeat(28);
      return route.fulfill({ json: data });
    });
    await page.goto("/billing");
    const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
    await expect(benefits).toContainText("96.5 credits");
    await billingSection(page, "billing/benefits");
    await benefits.getByRole("button", { name: "Next grants" }).click();
    await expect(benefits).toContainText("51 grants · page 2");
    await expect(benefits.getByText("Individual grants")).toBeVisible();
    await page.getByRole("tab", { name: "Usage", exact: true }).click();
    await expect(benefits).toContainText("96.5 credits");
    await billingSection(page, "billing/benefits");
    await expect(benefits.getByText("Individual grants")).toBeVisible();
    await expect(benefits).toContainText("51 grants · page 2");
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await benefits.screenshot({
      path: `/tmp/settings-clarity-billing-available-benefits-${width}.png`,
      animations: "disabled",
    });
  });
}
test("singular benefit amounts and grant history read correctly on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 1000 });
  await billingApi(page);
  await page.route("**/api/v1/billing/wallet/readiness", (route) =>
    route.fulfill({ json: billingReadiness(billingWallet({ available: "0" })) }),
  );
  const data = billingBenefitPreview();
  data.summary.unreserved = "1";
  data.grants[0]!.available = "1";
  data.grants[0]!.amount = "1";
  await page.route("**/api/v1/billing/benefits?**", (route) =>
    route.fulfill({ json: data }),
  );
  await page.goto("/billing");
  const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
  await expect(benefits.locator('p[title="1"]')).toHaveText("1 credit");
  await billingSection(page, "billing/benefits");
  await expect(benefits).toContainText("1 grant · page 1.");
  await expect(benefits).toContainText("Granted 1 credit ·");
  await page.getByRole("tab", { name: "Usage", exact: true }).click();
  await expect(benefits.locator('p[title="1"]')).toHaveText("1 credit");
});

test("suspended grants remain visible but cannot appear spendable on either tab", async ({
  page,
}) => {
  await billingApi(page);
  await page.route("**/api/v1/billing/wallet/readiness", (route) =>
    route.fulfill({ json: billingReadiness(billingWallet({ suspended: true })) }),
  );
  await page.goto("/billing");
  const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
  await expect(benefits.getByRole("alert")).toContainText("Usage is suspended");
  await expect(benefits.locator('p[title="0"]')).toHaveText("0 credits");
  await page.getByRole("tab", { name: "Usage", exact: true }).click();
  await expect(benefits.locator('p[title="0"]')).toHaveText("0 credits");
});

for (const theme of ["light", "dark"] as const) {
  test(`available breakdown preserves large balances and allowance layout at 320px enlarged ${theme}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 320, height: 1000 });
    await billingApi(page);
    await page.addInitScript(
      (mode) =>
        localStorage.setItem(
          "nyxid.theme",
          JSON.stringify({
            state: { mode, textScale: 2, density: 1, motion: "reduce" },
            version: 2,
          }),
        ),
      theme,
    );
    await page.route("**/api/v1/billing/wallet/readiness", (route) =>
      route.fulfill({
        json: billingReadiness(billingWallet({ available: "123456789.123456789123" })),
      }),
    );
    await page.route("**/api/v1/billing/benefits?**", (route) =>
      route.fulfill({ json: billingBenefitPreview(billingExpandedAllowances()) }),
    );
    await page.goto("/billing");
    const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
    await expect(
      benefits.locator('p[title="123456790.623456789123"]'),
    ).toBeVisible();
    await billingSection(page, "billing/benefits");
    await expect(benefits.getByText("123,456,789.123457 credits", { exact: true })).toBeVisible();
    await billingSection(page, "billing/benefits");
    const allowance = benefits
      .locator(".benefit-disclosure")
      .filter({
        has: page.locator(".compact-benefit-label > strong", {
          hasText: "Example LLM",
        }),
      });
    await allowance.locator("summary").first().click();
    await expect(
      benefits.getByRole("region", { name: "Selected allowance balances" }),
    ).toBeVisible();
    for (const target of await benefits
      .locator(
        '.allowance-balance > header, .allowance-balance > dl, [aria-label="Wallet breakdown"]',
      )
      .all()) {
      expect(
        await target.evaluate(
          (node) => node.scrollWidth <= node.clientWidth + 1,
        ),
      ).toBe(true);
    }
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
  });
}
