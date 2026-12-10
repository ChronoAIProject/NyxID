import { expect as playwrightExpect, test, type Locator, type Page } from "@playwright/test";

const expect = playwrightExpect.configure({ timeout: 20_000 });
import {
  agent,
  emptyCapabilities,
  fixtureError,
  installMachineMock,
  machineId,
  otherMachineId,
  type ApiWrite,
  type MachineMock,
} from "./machine-detail-fixtures";

const tabs = {
  overview: /^Overview$/i,
  access: /^Access(?: permissions)?$/i,
  events: /^Activity$/i,
  settings: /^(Settings(?: and rules| & rules)?|Policy and setup)$/i,
};
const detail = (page: Page) =>
  page.getByRole("dialog", { name: "Machine details", exact: true });
async function show(page: Page) {
  await page.goto(`/assistant/machines?machine=${machineId}`);
  await expect(
    detail(page).getByRole("tab", { name: tabs.overview }),
  ).toBeVisible({ timeout: 20_000 });
  return detail(page);
}
async function selectTab(panel: Locator, name: keyof typeof tabs) {
  await panel.getByRole("tab", { name: tabs[name] }).click();
  await expect(panel.getByRole("tab", { name: tabs[name] })).toHaveAttribute(
    "aria-selected",
    "true",
  );
}
async function noOverflow(page: Page) {
  const root = await page.evaluate(() => ({
    width: window.innerWidth,
    scroll: document.documentElement.scrollWidth,
  }));
  expect(root.scroll, "page must fit viewport").toBeLessThanOrEqual(
    root.width + 1,
  );
  for (const panel of await page.getByRole("dialog").all()) {
    if (await panel.isVisible()) {
      const bounds = await panel.evaluate((element) => ({
        client: element.clientWidth,
        scroll: element.scrollWidth,
      }));
      expect(
        bounds.scroll,
        "dialog content must fit dialog",
      ).toBeLessThanOrEqual(bounds.client + 1);
    }
  }
}
function record(route: Parameters<typeof fixtureError>[0], writes: ApiWrite[]) {
  const request = route.request();
  writes.push({
    path: new URL(request.url()).pathname.replace("/api/v1", ""),
    method: request.method(),
    body: request.postDataJSON(),
    key: request.headers()["idempotency-key"],
  });
}

for (const width of [1440, 320]) {
  test(`four tabs, selection URL, close and reload at ${width}px`, async ({
    page,
  }, info) => {
    await page.setViewportSize({ width, height: 1000 });
    const errors = new Set<string>();
    page.on("pageerror", (error) => errors.add(error.message));
    const mock = await installMachineMock(page);
    await page.goto("/assistant/machines");
    const opener = page.getByRole("button", { name: `Details for ${mock.machineName}`, exact: true });
    await opener.focus();
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL(new RegExp(`machine=${machineId}`));
    const panel = detail(page);
    await expect(panel.getByRole("tab")).toHaveCount(4);
    const surface = await panel.evaluate((element) => {
      const probe = document.createElement("span");
      probe.style.backgroundColor = "var(--color-panel)";
      element.append(probe);
      const expected = getComputedStyle(probe).backgroundColor;
      probe.remove();
      return { actual: getComputedStyle(element).backgroundColor, expected };
    });
    expect(surface.actual, "machine details use the solid panel surface").toBe(surface.expected);
    const tabBounds = await panel.getByRole("tab").evaluateAll((elements) =>
      elements.map((element) => {
        const box = element.getBoundingClientRect();
        return { left: box.left, right: box.right };
      }),
    );
    for (let index = 1; index < tabBounds.length; index++) {
      expect(
        tabBounds[index]!.left,
        "tab labels retain their widths without overlapping",
      ).toBeGreaterThanOrEqual(tabBounds[index - 1]!.right - 1);
    }
    await expect(panel.getByRole("button", { name: "Back to machines", exact: true })).toHaveCount(0);
    await expect(panel.getByRole("button", { name: "Close", exact: true })).toHaveCount(1);
    for (const name of Object.keys(tabs) as (keyof typeof tabs)[]) {
      await selectTab(panel, name);
      const section = name === "events" ? "activity" : name === "overview" ? null : name;
      await expect.poll(() => new URL(page.url()).searchParams.get("section")).toBe(section);
      await expect(panel.getByRole("tabpanel")).toBeVisible();
      await expect
        .poll(
          async () =>
            panel
              .getByRole("tablist", { name: "Machine detail sections" })
              .evaluate((list) => {
                const pill = list.querySelector("[data-tab-pill]")!.getBoundingClientRect();
                const active = list
                  .querySelector("[role=tab][aria-selected=true]")!
                  .getBoundingClientRect();
                return Math.max(
                  Math.abs(pill.left - active.left),
                  Math.abs(pill.width - active.width),
                );
              }),
          { message: "the selected pill stays aligned after the tab strip scrolls" },
        )
        .toBeLessThan(1);
      if (name === "events") {
        await expect(panel.getByRole("combobox", { name: "Filter by agent" })).toBeVisible();
      }
      await noOverflow(page);
    }
    expect(mock.writes).toEqual([]);
    await page.screenshot({
      path: info.outputPath(`settings-${width}.png`),
      fullPage: true,
      animations: "disabled",
    });
    await page.keyboard.press("Escape");
    await expect(page).toHaveURL(/\/assistant\/machines$/);
    await expect(panel).toHaveCount(0);
    await expect(opener).toBeFocused();
    await show(page);
    await page.reload();
    await expect(
      detail(page).getByRole("heading", {
        name: mock.machineName,
        exact: true,
      }),
    ).toBeVisible();
    expect([...errors]).toEqual([]);
    expect(mock.reads.some((path) => path.endsWith("/machine-settings"))).toBe(false);
    expect(mock.reads.some((path) => /\/agents\/[^/]+\/grants/.test(path))).toBe(false);
    expect(mock.reads.some((path) => path.startsWith("/remote-machines"))).toBe(false);
  });

  test(`owner desktop entry retains the existing route and private viewer at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const mock = await installMachineMock(page);
    await page.route(
      "**/api/v1/assistant/nyxagent/machines/*/contexts",
      (route) => route.fulfill({ json: [] }),
    );
    const sockets: string[] = [];
    await page.routeWebSocket(
      "**/api/v1/assistant/nyxagent/machines/*/desktop",
      (socket) => {
        sockets.push(socket.url());
        socket.send(
          JSON.stringify({
            type: "error",
            error_code: 12417,
            message: "Fixture display unavailable",
          }),
        );
      },
    );
    await page.goto("/assistant/machines");
    const desktop = page.getByRole("link", {
      name: "Watch / Take over desktop",
      exact: true,
    });
    await expect(desktop).toHaveAttribute(
      "href",
      `/assistant/machines/${machineId}/desktop`,
    );
    await noOverflow(page);
    await desktop.click();
    await expect(page).toHaveURL(
      new RegExp(`/assistant/machines/${machineId}/desktop$`),
    );
    const viewer = page.getByRole("region", {
      name: "Live machine desktop",
      exact: true,
    });
    await expect(viewer).toHaveAttribute("data-private", "true");
    await expect(
      viewer.getByText("Fixture display unavailable", { exact: true }),
    ).toBeVisible();
    expect([...new Set(sockets)]).toEqual([
      `${new URL(page.url()).origin.replace(/^http/, "ws")}/api/v1/assistant/nyxagent/machines/${machineId}/desktop`,
    ]);
    await noOverflow(page);
    await page.goBack();
    await expect(page.getByRole("article", { name: mock.machineName })).toBeVisible();
    expect(mock.writes).toEqual([]);
  });
}

test("assignment survives capability save failure and preserves unrelated grants", async ({
  page,
}) => {
  const mock = await installMachineMock(page, { agents: true });
  const writes: ApiWrite[] = [];
  await page.route(
    `**/api/v1/assistant/nyxagent/agents/${agent.id}/grants`,
    async (route) => {
      expect(route.request().method()).toBe("PUT");
      record(route, writes);
      mock.assigned = true;
      await route.fulfill({ json: {} });
    },
  );
  await page.route(
    `**/api/v1/assistant/nyxagent/agents/${agent.id}/machines/${machineId}`,
    async (route) => {
      record(route, writes);
      await fixtureError(route, 500, "Fixture capability save unavailable.");
    },
  );
  const panel = await show(page);
  await selectTab(panel, "access");
  await panel
    .getByRole("combobox", { name: "Agent for machine access" })
    .click();
  await page.getByRole("option", { name: new RegExp(`^${agent.display_name}`) }).click();
  const membership = panel.getByRole("form", {
    name: "Specialist machine membership",
  });
  await membership.getByRole("switch").click();
  const saveChanges = async () => {
    await page.getByRole("button", { name: "Save changes", exact: true }).click();
    await page
      .getByRole("dialog", { name: "Review changes" })
      .getByRole("button", { name: "Save changes", exact: true })
      .click();
  };
  await saveChanges();
  await expect(panel.getByText(/Machine assignment saved/)).toBeVisible();
  const capabilities = panel.getByRole("form", { name: /capabilities$/i });
  await capabilities
    .getByRole("checkbox", { name: "Shell commands", exact: true })
    .check();
  await saveChanges();
  await expect(
    panel.getByRole("alert").filter({
      hasText:
        "Assignment succeeded, but capability changes failed. The assignment remains in place; reload the current capability state and retry editing when it is available.",
    }),
  ).toBeVisible();
  await expect(
    capabilities.getByRole("alert").filter({
      hasText: "Fixture capability save unavailable.",
    }),
  ).toBeVisible();
  await expect(membership.getByRole("switch")).toBeChecked();
  expect(writes[0]?.body).toEqual({
    services: agent.services,
    account_read: true,
    machines: [otherMachineId, machineId],
    logins: agent.logins,
    guest_access: agent.guest_access,
  });
  expect(writes[1]?.body).toEqual({
    expected_revision: 8,
    capabilities: { ...emptyCapabilities, shell: true },
    saved_login_ids: ["agent-login-preserve"],
  });
  expect(writes).toHaveLength(2);
  expect(mock.writes).toEqual([]);
  expect(mock.reads.some((path) => /\/agents\/[^/]+\/grants/.test(path))).toBe(false);
});

test("harness blocks unknown API reads, writes and external fetches locally", async ({
  page,
}) => {
  const mock: MachineMock = await installMachineMock(page);
  await page.goto("/assistant/machines");
  const result = await page.evaluate(async () => {
    const get = await fetch("/api/v1/never-configured");
    const deletion = await fetch("/api/v1/never-configured", {
      method: "DELETE",
    });
    let externalBlocked = false;
    try {
      await fetch("http://127.0.0.1:3001/api/v1/never-configured");
    } catch {
      externalBlocked = true;
    }
    return {
      readStatus: get.status,
      writeStatus: deletion.status,
      externalBlocked,
    };
  });
  expect(result).toEqual({
    readStatus: 404,
    writeStatus: 404,
    externalBlocked: true,
  });
  expect(mock.unknown).toContain("DELETE /never-configured");
});

test("opens Machine Access from the connected pairing page", async ({ page }) => {
  const mock = await installMachineMock(page, { agents: true, assigned: true });
  const code = "ABCD-2345";
  const setup = {
    id: machineId,
    hostname: "fixture-work-mac",
    os: "macos",
    ip: "203.0.113.7",
    choices: { name: mock.machineName, where: "this_computer", capabilities: ["shell", "files"] },
    expires_at: "2099-01-01T00:00:00Z",
    conversation_id: null,
    machine: null,
  };
  let connected = false;
  await page.route("**/api/v1/machines/pair/preview", async (route) => {
    expect(route.request().method()).toBe("POST");
    expect(route.request().postDataJSON()).toEqual({ code });
    await route.fulfill({ json: { ...setup, status: "pending" } });
  });
  await page.route("**/api/v1/machines/pair/decide", async (route) => {
    expect(route.request().method()).toBe("POST");
    expect(route.request().postDataJSON()).toEqual({ code, approve: true, automatic_updates: true });
    await route.fulfill({ json: { ...setup, status: "approved" } });
  });
  await page.route(`**/api/v1/machines/setups/${machineId}`, (route) =>
    route.fulfill({
      json: connected
        ? { ...setup, status: "connected", machine: { os: "macos", arch: "arm64", roots: ["/workspace"], shell: true, files: true } }
        : { ...setup, status: "approved" },
    }),
  );
  await page.route("**/api/v1/nodes", (route) =>
    route.fulfill({ json: { nodes: [{
      id: machineId,
      name: mock.machineName,
      owner: { kind: "user", id: "test-user", display_name: "Owner" },
      is_connected: true,
      status: "online",
      machine: { os: "macos", arch: "arm64", roots: ["/workspace"], shell: true, files: true },
    }] } }),
  );

  await page.goto(`/assistant/machines/pair?code=${code}`);
  await page.getByRole("button", { name: "Review", exact: true }).click();
  await expect(page.getByText(setup.hostname, { exact: true })).toBeVisible();
  const approve = page.getByRole("button", { name: "Approve pairing", exact: true });
  await expect(approve).toBeDisabled();
  await page.getByRole("switch", { name: "I started this setup and recognize this machine.", exact: true }).click();
  await approve.click();
  await expect(page.getByText("Approved. Waiting for the machine…", { exact: true })).toBeVisible();
  const reviewAccess = page.getByRole("link", { name: "Review machine access", exact: true });
  await expect(reviewAccess).toHaveCount(0);

  connected = true;
  await expect(page.getByText("Machine connected", { exact: true })).toBeVisible();
  await reviewAccess.click();

  await expect.poll(() => {
    const url = new URL(page.url());
    return { path: url.pathname, machine: url.searchParams.get("machine"), section: url.searchParams.get("section") };
  }).toEqual({ path: "/assistant/machines", machine: machineId, section: "access" });
  const panel = detail(page);
  await expect(panel.getByRole("tab", { name: tabs.access })).toHaveAttribute("aria-selected", "true");
  await expect(panel.getByRole("combobox", { name: "Agent for machine access" })).toBeVisible();
});

test("reviews workspace approval inside Details for a Personal connection machine with capability editing off", async ({
  page,
}) => {
  const mock = await installMachineMock(page, { agents: true, assigned: true });
  await page.route("**/api/v1/nodes", (route) =>
    route.fulfill({
      json: {
        nodes: [
          {
            id: machineId,
            name: mock.machineName,
            owner: { kind: "user", id: "test-user", display_name: "Owner" },
            is_connected: true,
            status: "online",
            machine: { os: "linux", arch: "amd64", roots: ["/workspace"], browser: true },
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/users/me", async (route) => {
    await route.fulfill({
      json: {
        id: "test-user",
        email: "fixture@example.test",
        is_active: true,
        email_verified: true,
        is_admin: false,
        onboarding_completed: true,
        created_at: new Date().toISOString(),
        capabilities: { enabled_features: ["experimental:ai-assistant"] },
      },
    });
  });
  const api = `**/api/v1/assistant/nyxagent/agents/${agent.id}/machines`;
  const conversation = "nyxa-00000000000000000000000000000001";
  const cardId = "10000000-0000-4000-8000-000000000001";
  const review = `**/api/v1/assistant/nyxagent/conversations/${conversation}`;
  let allowed = false;
  const summary = "Approve shared legacy access for Fixture researcher on this machine.";
  const card = {
    id: cardId,
    kind: "action",
    summary,
    status: "pending",
    service_name: null,
    service_slug: null,
    tool_name: "nyxid__machine_capabilities",
    created_at: new Date().toISOString(),
    decided_at: null,
    expires_at: new Date(Date.now() + 900_000).toISOString(),
  };
  await page.route(api, (route) =>
    route.fulfill({
      json: [
        {
          node_id: machineId,
          name: "Test machine",
          revision: allowed ? 3 : 2,
          protocol_v2: true,
          can_edit: true,
          legacy: false,
          mode: allowed ? "shared_legacy" : "selection_required",
          selection_required: !allowed,
          saved_login_ids: [],
          ceiling: { ...emptyCapabilities, browser: true },
          capabilities: emptyCapabilities,
        },
      ],
    }),
  );
  await page.route(`${api}/${machineId}/context-request`, async (route) => {
    expect(route.request().postDataJSON().selection).toMatchObject({
      expected_revision: 2,
      mode: "shared_legacy",
    });
    await route.fulfill({
      json: { conversation_id: conversation, acknowledgement_id: cardId, status: "pending" },
    });
  });
  await page.route(`${review}?**`, async (route) => {
    expect(new URL(route.request().url()).searchParams.get("card")).toBe(cardId);
    await route.fulfill({ json: { acknowledgements: [card] } });
  });
  await page.route(`${review}/acknowledgements/${cardId}`, async (route) => {
    expect(route.request().postDataJSON()).toEqual({ decision: "allow" });
    allowed = true;
    await route.fulfill({
      json: { ...card, status: "allowed", decided_at: new Date().toISOString() },
    });
  });
  await page.goto("/assistant/machines");
  await page
    .getByRole("article", { name: mock.machineName })
    .getByRole("button", { name: `Details for ${mock.machineName}` })
    .click();
  const panel = detail(page);
  await expect(panel.getByText("Personal connection", { exact: true })).toBeVisible();
  await expect(panel.getByRole("button", { name: "Refresh machine" })).toBeVisible();
  const badges = panel.getByRole("group", { name: "Enabled capability badges" });
  await expect(badges.getByText("Browser", { exact: true })).toBeVisible();
  await selectTab(panel, "access");
  await panel.getByRole("combobox", { name: "Agent for machine access" }).click();
  await page.getByRole("option", { name: new RegExp(`^${agent.display_name}`) }).click();
  await expect(panel.getByText("Approval needed", { exact: true })).toBeVisible();
  await expect(panel.getByText("This agent needs your approval to use this machine. Choose an access option below.", { exact: true })).toBeVisible();
  const request = panel.getByRole("button", { name: "Request approval for shared access", exact: true });
  const reviewLink = panel.getByRole("link", { name: "Review machine access approval", exact: true });
  const riskDetails = panel.locator("details").filter({ hasText: "Shared access risks" });
  await expect(riskDetails).toHaveJSProperty("open", false);
  await expect(panel.getByText(/may read node tokens, signing secrets, and stored credentials/)).toBeVisible();
  await expect(riskDetails.getByText(/Workspace roots constrain file tools/)).toBeHidden();
  await expect(request).toBeDisabled();
  await expect(reviewLink).toHaveCount(0);
  await panel.getByRole("switch", { name: "I choose shared access and understand the risk of running commands.", exact: true }).click();
  await request.click();
  await expect(panel.getByText("Approval requested. Review the request to continue.", { exact: true })).toBeVisible();
  await expect(reviewLink).toHaveAttribute("href", `/assistant?c=${conversation}&card=${cardId}`);
  await expect(panel.getByText(summary, { exact: false }).first()).toBeVisible();
  expect(allowed).toBe(false);
  await panel.getByRole("button", { name: "Allow", exact: true }).click();
  await expect(panel.getByText("Shared legacy", { exact: true })).toBeVisible();
  await expect(reviewLink).toHaveCount(0);
  expect(allowed).toBe(true);
  expect(new URL(page.url()).pathname).toBe("/assistant/machines");
});
