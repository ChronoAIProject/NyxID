import { openAssistant } from "./helpers";
import { expect, test, type Page } from "@playwright/test";
import { mockDashboard } from "./managed-onboarding-fixtures";
import {
  paidServiceBilling,
  pricingModel,
  runtimeBilling,
  runtimeRate,
} from "../src/test/pricing-alignment-fixture";

test.afterEach(async ({ page }, info) => {
  await page.screenshot({
    path: info.outputPath("pricing.png"),
    fullPage: true,
    animations: "disabled",
  });
});

const service = {
  id: "paid-x",
  name: "Published X API",
  slug: "tools-x",
  description: "X channel and tool pricing",
  base_url: "https://example.test",
  service_type: "http",
  visibility: "public",
  auth_method: "api_key",
  auth_type: "api_key",
  auth_key_name: "Authorization",
  is_active: true,
  oauth_client_id: null,
  api_spec_url: null,
  service_category: "tool",
  requires_user_credential: true,
  created_by: "test-user",
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  effective_platform_metric: "requests",
  allowance_metrics: ["requests", "voice_seconds"],
  offering_kind: "tool",
  billing: paidServiceBilling,
  x_channel_billing: { lane: "Your own key (BYOK)" },
  declared_operations: [
    { operation: "send_dm", label: "Send a direct message" },
  ],
};
const adminModel = {
  id: "00000000-0000-4000-8000-000000000001",
  public_id: pricingModel.id,
  display_name: pricingModel.display_name,
  description: pricingModel.description,
  family: "openai",
  capabilities: pricingModel.capabilities,
  lifecycle: "draft",
  enabled: false,
  revision: 1,
  authorization_revision: 1,
  billing_service_id: "00000000-0000-4000-8000-000000000002",
  entitlements: { all_people: false, rules: [] },
  routing_revision_id: null,
  routes: [],
  execution_ready: false,
  blocking_reason: "execution_fleet_not_ready",
  required_readiness: [],
  created_at: service.created_at,
  updated_at: service.updated_at,
};
async function fixtures(
  page: Page,
  role: "admin" | "operator" | "user" | "catalog_manager" = "admin",
) {
  await page
    .context()
    .addCookies([
      { name: "nyxid_app_hint", value: "1", url: "http://127.0.0.1:4687" },
    ]);
  await mockDashboard(page);
  await page.route("**/api/v1/users/me", (route) =>
    route.fulfill({
      json: {
        id: "test-user",
        email: "test@example.test",
        display_name: "Pricing review",
        role: role === "catalog_manager" ? "user" : role,
        is_admin: role === "admin",
        is_operator: role === "operator",
        is_active: true,
        email_verified: true,
        onboarding_completed: true,
        created_at: service.created_at,
        capabilities: {
          manage_catalog: role === "catalog_manager",
          billing_available: true,
          enabled_features: [
            "inference:platform-models",
            "assistant:cma-sandboxes",
          ],
        },
      },
    }),
  );
  await page.route("**/api/v1/providers/my-tokens", (route) =>
    route.fulfill({ json: { tokens: [] } }),
  );
  await page.route("**/api/v1/providers", (route) =>
    route.fulfill({ json: { providers: [] } }),
  );
  await page.route("**/api/v1/developer/oauth-clients", (route) =>
    route.fulfill({ json: { clients: [] } }),
  );
  await page.route("**/api/v1/nodes", (route) =>
    route.fulfill({ json: { nodes: [] } }),
  );
  await page.route("**/api/v1/services", (route) =>
    route.fulfill({ json: { services: [service] } }),
  );
  await page.route("**/api/v1/services/paid-x/endpoints", (route) =>
    route.fulfill({ json: { endpoints: [] } }),
  );
  await page.route("**/api/v1/services/paid-x", (route) =>
    route.fulfill({ json: service }),
  );
  await page.route("**/api/v1/llm/models?**", (route) =>
    route.fulfill({ json: { models: [pricingModel], next_after: null } }),
  );
  await page.route("**/api/v1/admin/platform-models?**", (route) =>
    route.fulfill({ json: { models: [adminModel], next_after: null } }),
  );
  await page.route("**/api/v1/admin/platform-models/contracts", (route) =>
    route.fulfill({ json: [] }),
  );
  await page.route("**/api/v1/admin/platform-models/credentials", (route) =>
    route.fulfill({ json: { records: [], next_after: null } }),
  );
  await page.route("**/api/v1/admin/platform-models/offerings", (route) =>
    route.fulfill({ json: { records: [], next_after: null } }),
  );
  await page.route(
    `**/api/v1/admin/platform-models/${adminModel.id}`,
    (route) => route.fulfill({ json: adminModel }),
  );
  await page.route(
    `**/api/v1/admin/platform-models/${adminModel.id}/tariffs`,
    (route) => route.fulfill({ json: [] }),
  );
  await page.route("**/api/v1/admin/billing/services/*", (route) =>
    route.fulfill({
      json: {
        id: service.id,
        name: service.name,
        slug: service.slug,
        is_active: true,
        effective_metric: "requests",
        allowance_metrics: ["requests"],
        effective: {
          fallback_metric: "requests",
          classes: [],
          resale: { configured: false, applied: false, source: "free" },
        },
      },
    }),
  );
  await page.route("**/api/v1/admin/billing/overview", (route) =>
    route.fulfill({
      json: [
        {
          id: service.id,
          name: service.name,
          slug: service.slug,
          is_active: true,
          effective_metric: "requests",
          allowance_metrics: ["requests"],
          effective: {
            fallback_metric: "requests",
            classes: [
              {
                credential_classes: ["nyxid_managed_master"],
                lane: "platform_key",
                platform_charged: true,
                source: "service",
                reason: "lane_synced",
                prices: [
                  {
                    layer: "platform",
                    metric: "requests",
                    operation: null,
                    lago_metric_code: "private_admin_rate",
                    credits_per_unit: "0.01",
                    source: "service",
                    origin: "lane_primary",
                    sync_status: "synced",
                    sync_error: null,
                    cached_rate: null,
                  },
                ],
                pending: [],
              },
            ],
            resale: { configured: false, applied: false, source: "free" },
          },
        },
      ],
    }),
  );
  await page.route("**/api/v1/admin/billing/config", (route) =>
    route.fulfill({
      json: {
        billing_enabled: true,
        lago_configured: true,
        resale_enabled: false,
        default_overdraft_cap_credits: {
          effective: 0,
          source: "env",
          global: null,
          env: 0,
        },
        max_default_overdraft_cap_credits: 1000000000000,
        environment: [],
      },
    }),
  );
  await page.route("**/api/v1/admin/billing/cma-rate-cards", (route) =>
    route.fulfill({
      json: [
        {
          id: "cma-v1",
          version: 1,
          effective_from: service.created_at,
          rates: {
            sandbox_cpu_millis_seconds: "0.00000001",
            sandbox_memory_mib_seconds: "0.000000001",
            sandbox_disk_gib_seconds: "0.00000004",
          },
          sync_status: "synced",
          created_at: service.created_at,
          created_by: null,
        },
      ],
    }),
  );
  await page.route("**/api/v1/admin/billing/runtime", (route) =>
    route.fulfill({ json: runtimeBilling }),
  );
  await page.route("**/api/v1/admin/billing/runtime/rates", (route) =>
    route.fulfill({ json: runtimeRate }),
  );
  await page.route("**/api/v1/admin/billing/runtime/rates/*/resync", (route) =>
    route.fulfill({
      json: { rate_version: runtimeRate.rate_version, synced: false },
    }),
  );
  await page.route("**/api/v1/admin/billing/fx-rates", (route) =>
    route.fulfill({
      json: [
        {
          id: "fx-1",
          base_currency: "USD",
          quote_currency: "SGD",
          rate_decimal: "1.234567890001",
          effective_date: "2026-12-01",
          source: "Finance approved",
          status: "active",
          superseded_by_id: null,
          created_at: service.created_at,
        },
      ],
    }),
  );
}

test("service detail and catalog expose exact operation, BYOK, pending and legacy prices", async ({
  page,
}) => {
  await fixtures(page, "catalog_manager");
  await page.goto("/services/paid-x");
  await expect(
    page.getByText("0.015 credits / Send a direct message · request"),
  ).toBeVisible();
  await expect(
    page.getByText("0 credits / request", { exact: true }),
  ).toBeVisible();
  await expect(page.getByText("Failed", { exact: true })).toBeVisible();
  await expect(page.getByText(/No Credential:/)).toBeVisible();
  await expect(page.locator("body")).not.toContainText("private_admin_rate");
  await page.screenshot({
    path: test.info().outputPath("paid-service.png"),
    fullPage: true,
    animations: "disabled",
  });
  await page.goto("/services");
  await expect(page.getByText("Usage pricing · view service")).toBeVisible();
  await page.route("**/api/v1/services/paid-x", (route) =>
    route.fulfill({
      json: {
        ...service,
        billing: { platform_billable: true },
        x_channel_billing: null,
      },
    }),
  );
  await page.goto("/services/paid-x");
  await expect(page.getByText(/Legacy platform billing applies/)).toBeVisible();
  await expect(page.getByText(/Current rate unavailable/)).toBeVisible();
});

test("Platform Models makes NyxBot costs and component units discoverable", async ({
  page,
}) => {
  await fixtures(page, "user");
  await page.goto("/models");
  await expect(
    page.getByText("0.000000000001 credits / input token"),
  ).toBeVisible();
  await expect(page.getByText("quality: standard")).toBeVisible();
  await page.getByText("NyxBot pricing", { exact: true }).click();
  await expect(
    page.getByText(/does not add a second model tariff/),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "View model prices" }),
  ).toHaveAttribute("href", "/models");
});

test("admin billing shows Services, CMA, runtime management and SGD rates", async ({
  page,
}) => {
  await fixtures(page);
  await page.goto("/admin/billing");
  await expect(page.getByText(service.name, { exact: true })).toBeVisible();
  await expect(
    page.getByText("0.01 credits / request · lane price"),
  ).toBeVisible();
  await page.getByRole("tab", { name: "Settings", exact: true }).click();
  await expect(
    page.getByText("CMA Sandbox rates", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("0.000040 credits / machine running second"),
  ).toBeVisible();
  await expect(
    page.getByLabel("Approved credits per running second"),
  ).toHaveAttribute("readonly", "");
  await page
    .getByRole("button", { name: "Stage approved runtime rate" })
    .click();
  await expect(page.getByText(/Runtime rate staged\./)).toBeVisible();
  await page.getByRole("button", { name: "Resync", exact: true }).click();
  await expect(
    page.getByText(/Runtime rate is not synchronized/),
  ).toBeVisible();
  await expect(page.getByText(/1 USD = 1\.234567890001 SGD/)).toBeVisible();
});

test("operator can inspect runtime history without write controls or FX requests", async ({
  page,
}) => {
  await fixtures(page, "operator");
  const fxRequests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/billing/fx-rates"))
      fxRequests.push(request.url());
  });
  await page.goto("/admin/billing?tab=settings");
  await expect(
    page.getByText("0.000040 credits / machine running second"),
  ).toBeVisible();
  await expect(
    page.getByRole("button", {
      name: /Stage approved|Retire runtime|Publish rate version/,
    }),
  ).toHaveCount(0);
  expect(fxRequests).toEqual([]);
});

test("admin Platform Models retains registry and tariff controls", async ({
  page,
}) => {
  await fixtures(page);
  await page.goto("/admin/platform-models");
  await expect(
    page.getByRole("button", { name: "Create model", exact: true }),
  ).toBeVisible();
  await page.getByRole("link", { name: /Published Model/ }).click();
  await page.getByRole("tab", { name: "Prices & readiness" }).click();
  await expect(
    page.getByRole("button", { name: "New price revision", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Publish / retry rate sync" }),
  ).toBeVisible();
});

test("ordinary users see BYOK service pricing from their connection overview on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await fixtures(page, "user");
  const connection = {
    id: "11111111-1111-4111-8111-111111111111",
    label: "My X API",
    slug: "my-x",
    catalog_service_id: "paid-x",
    catalog_service_slug: "tools-x",
    catalog_service_name: service.name,
    credential_source: { type: "personal" },
    service_type: "http",
    is_active: true,
    status: "active",
    auth_method: "bearer",
    credential_type: "api_key",
    api_key_id: "my-key",
    node_id: null,
    auto_connected: false,
    created_at: service.created_at,
    granted_scopes: [],
    ws_frame_injections: [],
  };
  await page.route("**/api/v1/keys", (route) =>
    route.fulfill({ json: { keys: [connection] } }),
  );
  await page.route("**/api/v1/catalog?**", (route) =>
    route.fulfill({
      json: {
        entries: [
          {
            slug: service.slug,
            name: service.name,
            description: service.description,
            billing: service.billing,
            byok_pricing: service.billing.byok_pricing,
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/user-services", (route) =>
    route.fulfill({ json: { services: [] } }),
  );
  await page.route("**/api/v1/service-preferences", (route) =>
    route.fulfill({ json: { groups: [], version: 0, updated_at: null } }),
  );
  await page.route("**/api/v1/service-pools", (route) =>
    route.fulfill({ json: { pools: [] } }),
  );
  await page.route("**/api/v1/service-insights?**", (route) =>
    route.fulfill({ json: { connections: [] } }),
  );
  await page.goto("/keys/services/catalog%3Apaid-x");
  await expect(
    page.getByRole("heading", { name: "Service Pricing" }),
  ).toBeVisible();
  await expect(
    page.getByText("0 credits / request", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("0.015 credits / send_dm · request", { exact: true }),
  ).toBeVisible();
  expect(
    await page
      .locator("main")
      .evaluate((element) => element.scrollWidth <= element.clientWidth),
  ).toBe(true);
});

test("NyxBot composer explains pricing at the point of model selection", async ({
  page,
}) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.locator("[data-composer-settings-trigger]").click();
  await page
    .getByRole("menuitem", { name: "NyxBot pricing", exact: true })
    .click();
  const dialog = page.getByRole("dialog", { name: "NyxBot pricing" });
  await expect(dialog).toBeVisible();
  await expect(
    dialog.getByText(/does not add a second model tariff/),
  ).toBeVisible();
  await expect(dialog.getByText(/paid tools and CMA sandboxes/)).toBeVisible();
  await page.screenshot({
    path: test.info().outputPath("nyxbot-pricing-dialog.png"),
    animations: "disabled",
  });
  await dialog.getByRole("button", { name: "Close", exact: true }).click();
  await expect(dialog).not.toBeVisible();
  await page.locator("[data-composer-settings-trigger]").click();
  await expect(
    page.getByRole("menuitem", { name: "NyxBot pricing", exact: true }),
  ).toBeVisible();
});
