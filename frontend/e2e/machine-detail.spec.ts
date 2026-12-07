import { expect as playwrightExpect, test, type Locator, type Page } from "@playwright/test";

const expect = playwrightExpect.configure({ timeout: 20_000 });
import {
  agent,
  deleteOperation,
  emptyCapabilities,
  fixtureError,
  installMachineMock,
  machineId,
  operationId,
  otherMachineId,
  sourceGrant,
  sourceKey,
  type ApiWrite,
  type MachineMock,
} from "./machine-detail-fixtures";

const tabs = {
  overview: /^Overview$/i,
  access: /^Access(?: permissions)?$/i,
  jobs: /^(Jobs|Tasks)$/i,
  confirmations: /^(Pending )?Confirmations(?: \d+)?$/i,
  billing: /^(Billing|Costs)$/i,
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
async function expandOperation(panel: Locator) {
  const disclosure = panel
    .locator("summary")
    .filter({ hasText: /^View operation progress$/i })
    .first();
  await expect(disclosure).toBeVisible();
  const operationDetails = disclosure.locator("..");
  if ((await operationDetails.getAttribute("open")) === null)
    await disclosure.click();
  await expect(operationDetails).toHaveAttribute("open", "");
  const diagnostics = operationDetails
    .locator("summary")
    .filter({ hasText: /^Diagnostic information$/i })
    .first();
  await expect(diagnostics).toBeVisible();
  const diagnosticDetails = diagnostics.locator("..");
  if ((await diagnosticDetails.getAttribute("open")) === null)
    await diagnostics.click();
  await expect(diagnosticDetails).toHaveAttribute("open", "");
  await expect(
    panel.getByText(operationId, { exact: true }).first(),
  ).toBeVisible();
}
async function deleting(page: Page) {
  const mock = await installMachineMock(page, { operation: deleteOperation() });
  mock.machine = {
    ...mock.machine,
    resource_state: "deleting",
    active_operation_id: operationId,
    cleanup_state: "pending",
  };
  return mock;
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
  test(`seven tabs, selection URL, back and settings-owned delete at ${width}px`, async ({
    page,
  }, info) => {
    await page.setViewportSize({ width, height: 1000 });
    const errors = new Set<string>();
    page.on("pageerror", (error) => errors.add(error.message));
    const mock = await installMachineMock(page);
    await page.goto("/assistant/machines");
    await page
      .getByRole("button", {
        name: `Details for ${mock.machine.name}`,
        exact: true,
      })
      .click();
    await expect(page).toHaveURL(new RegExp(`machine=${machineId}`));
    const panel = detail(page);
    await expect(panel.getByRole("tab")).toHaveCount(7);
    const surface = await panel.evaluate(element => {
      const probe = document.createElement("span");
      probe.style.backgroundColor = "var(--color-panel)";
      element.append(probe);
      const expected = getComputedStyle(probe).backgroundColor;
      probe.remove();
      return { actual: getComputedStyle(element).backgroundColor, expected };
    });
    expect(surface.actual, "machine details use the solid panel surface").toBe(surface.expected);
    const tabBounds = await panel.getByRole("tab").evaluateAll(elements => elements.map(element => {
      const box = element.getBoundingClientRect();
      return { left: box.left, right: box.right };
    }));
    for (let index = 1; index < tabBounds.length; index++) {
      expect(tabBounds[index]!.left, "tab labels retain their widths without overlapping").toBeGreaterThanOrEqual(tabBounds[index - 1]!.right - 1);
    }
    await expect(panel.getByRole("button", { name: "Back to machines", exact: true })).toHaveCount(0);
    await expect(panel.getByRole("button", { name: "Close", exact: true })).toHaveCount(1);
    for (const name of Object.keys(tabs) as (keyof typeof tabs)[]) {
      await selectTab(panel, name);
      await expect(panel.getByRole("tabpanel")).toBeVisible();
      await expect.poll(async () => panel.getByRole("tablist", { name: "Machine detail sections" }).evaluate(list => {
        const pill = list.querySelector("[data-tab-pill]")!.getBoundingClientRect();
        const active = list.querySelector("[role=tab][aria-selected=true]")!.getBoundingClientRect();
        return Math.max(Math.abs(pill.left - active.left), Math.abs(pill.width - active.width));
      }), { message: "the selected pill stays aligned after the tab strip scrolls" }).toBeLessThan(1);
      if (name === "events") {
        await expect(panel.getByRole("combobox", { name: "Filter by agent" })).toBeVisible();
        await expect(panel.getByRole("heading", { name: "Lifecycle events" })).toBeVisible();
      }
      await noOverflow(page);
    }
    await selectTab(panel, "overview");
    await expect(
      panel.getByRole("button", { name: "Delete machine", exact: true }),
    ).toHaveCount(0);
    await selectTab(panel, "settings");
    await panel
      .getByRole("button", { name: "Delete machine", exact: true })
      .click();
    const review = page.getByRole("dialog", {
      name: /^Delete (machine|permanently)$/i,
    });
    await expect(review).toBeVisible();
    await expect(
      review.getByRole("button", {
        name: /Confirm delete|Delete machine|Delete permanently/i,
      }),
    ).toBeDisabled();
    await noOverflow(page);
    await review.getByRole("button", { name: "Cancel", exact: true }).click();
    expect(mock.writes).toEqual([]);
    await page.screenshot({
      path: info.outputPath(`settings-${width}.png`),
      fullPage: true,
      animations: "disabled",
    });
    const back = panel.getByRole("button", {
      name: "Back to machines",
      exact: true,
    });
    if (await back.count()) await back.click();
    else
      await panel.getByRole("button", { name: "Close", exact: true }).click();
    await expect(page).toHaveURL(/\/assistant\/machines$/);
    await expect(panel).toHaveCount(0);
    await show(page);
    await page.reload();
    await expect(
      detail(page).getByRole("heading", {
        name: mock.machine.name,
        exact: true,
      }),
    ).toBeVisible();
    expect([...errors]).toEqual([]);
    expect(mock.reads.some((path) => path.endsWith("/machine-settings"))).toBe(
      false,
    );
    expect(
      mock.reads.some((path) => /\/agents\/[^/]+\/grants/.test(path)),
    ).toBe(false);
  });

  test(`retry accepted stays deleting with actual counters and deadline diagnosis at ${width}px`, async ({
    page,
  }, info) => {
    await page.setViewportSize({ width, height: 1000 });
    const mock = await deleting(page);
    const requests: ApiWrite[] = [];
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(
      `**/api/v1/remote-machine-operations/${operationId}/retry-delete`,
      async (route) => {
        record(route, requests);
        await pending;
        mock.operation = deleteOperation({
          retry_count: 154,
          delete_retry_attempts: 1,
          delete_retry_stopped: false,
          next_attempt_at: "2099-01-01T00:01:00Z",
        });
        mock.machine = { ...mock.machine, revision: 59 };
        await route.fulfill({
          status: 202,
          json: { operation: mock.operation, replayed: false },
        });
      },
    );
    const panel = await show(page);
    await expandOperation(panel);
    await expect(
      panel.getByText("delete_kubernetes_access_denied", { exact: true }),
    ).toBeVisible();
    await expect(
      panel
        .getByText(/exceeded|overdue|beyond.*target|target.*passed/i)
        .first(),
    ).toBeVisible();
    await expect(panel.getByText("10 / 10", { exact: true })).toBeVisible();
    await panel
      .getByRole("button", { name: "Retry deletion", exact: true })
      .click();
    await expect(
      panel.getByRole("button", { name: /Retrying deletion|Submitting/i }),
    ).toBeDisabled();
    await expect.poll(() => requests.length).toBe(1);
    expect(requests[0]?.body).toEqual({
      expected_revision: 58,
      expected_retry_count: 153,
    });
    expect(requests[0]?.key).toMatch(/^[0-9a-f-]{36}$/);
    release();
    await expect(panel.getByText("1 / 10", { exact: true })).toBeVisible();
    await expect(panel.getByText("154", { exact: true })).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Retry deletion", exact: true }),
    ).toHaveCount(0);
    await expect(
      panel.getByText(operationId, { exact: true }).first(),
    ).toBeVisible();
    await expect(
      panel.getByText("Deleting", { exact: true }).first(),
    ).toBeVisible();
    await noOverflow(page);
    await page.screenshot({
      path: info.outputPath(`retry-${width}.png`),
      fullPage: true,
      animations: "disabled",
    });
  });

  test(`deleted supplemental cleanup retains terminal facts at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const mock = await deleting(page);
    mock.machine = {
      ...mock.machine,
      resource_state: "deleted",
      authorization_state: "revoked",
      billing_state: "closed",
      active_operation_id: operationId,
    };
    mock.operation = deleteOperation({
      state: "succeeded",
      terminal_at: "2026-10-16T01:00:00Z",
    });
    mock.listed = false;
    const panel = await show(page);
    await expect(
      panel
        .getByText(/supplemental|follow.up.*cleanup|background.*cleanup/i)
        .first(),
    ).toBeVisible();
    await selectTab(panel, "events");
    await expandOperation(panel);
    await expect(
      panel.getByText("succeeded", { exact: true }).first(),
    ).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Retry deletion", exact: true }),
    ).toHaveCount(0);
    await selectTab(panel, "settings");
    const deletion = panel.getByRole("button", {
      name: "Delete machine",
      exact: true,
    });
    if (await deletion.count()) await expect(deletion).toBeDisabled();
    expect(mock.writes).toEqual([]);
    await noOverflow(page);
  });

  test(`owner desktop entry retains the existing route and private viewer at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 1000 });
    const mock = await installMachineMock(page);
    mock.machine.capabilities = ["shell", "files", "browser", "computer"];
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
    const panel = await show(page);
    const desktop = panel.getByRole("link", {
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
    await expect(
      detail(page).getByRole("heading", {
        name: mock.machine.name,
        exact: true,
      }),
    ).toBeVisible();
    expect(mock.writes).toEqual([]);
  });
}

test("delayed detail loading and empty panels never fabricate data", async ({
  page,
}) => {
  const mock = await installMachineMock(page, { listed: false });
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(`**/api/v1/remote-machines/${machineId}`, async (route) => {
    await pending;
    await route.fulfill({ json: { machine: mock.machine } });
  });
  await page.goto(`/assistant/machines?machine=${machineId}`);
  await expect(
    detail(page).getByRole("status", {
      name: "Loading remote machine",
      exact: true,
    }),
  ).toBeVisible();
  await expect(detail(page).getByRole("tab")).toHaveCount(0);
  release();
  const panel = detail(page);
  await expect(panel.getByRole("tab", { name: tabs.overview })).toBeVisible();
  await selectTab(panel, "jobs");
  await expect(panel.getByText(/No jobs match these filters/i)).toBeVisible();
  await selectTab(panel, "confirmations");
  await expect(
    panel.getByText(/No pending or approved confirmations/i),
  ).toBeVisible();
  await selectTab(panel, "access");
  await expect(panel.getByText(/No external grants/i)).toBeVisible();
  expect(mock.writes).toEqual([]);
});

test("retry unknown result reuses the reviewed request and idempotency key", async ({
  page,
}) => {
  await deleting(page);
  const requests: ApiWrite[] = [];
  await page.route(
    `**/api/v1/remote-machine-operations/${operationId}/retry-delete`,
    async (route) => {
      record(route, requests);
      await route.abort("connectionreset");
    },
  );
  const panel = await show(page);
  await expandOperation(panel);
  await panel
    .getByRole("button", { name: "Retry deletion", exact: true })
    .click();
  await expect(
    panel
      .getByText(/result.*unknown|outcome.*unknown|unknown.*result/i)
      .first(),
  ).toBeVisible();
  await panel
    .getByRole("button", {
      name: /Retry deletion|Confirm.*result|Check.*result/i,
    })
    .click();
  await expect.poll(() => requests.length).toBe(2);
  expect(requests[1]).toEqual(requests[0]);
  await expect(panel.getByText("153", { exact: true })).toBeVisible();
});

test("retry rejection preserves attempts; conflict refetches without automatic resubmission", async ({
  page,
}) => {
  const mock = await deleting(page);
  const requests: ApiWrite[] = [];
  await page.route(
    `**/api/v1/remote-machine-operations/${operationId}/retry-delete`,
    async (route) => {
      record(route, requests);
      if (requests.length === 1)
        return fixtureError(route, 403, "Fixture retry permission denied.");
      mock.machine = { ...mock.machine, revision: 60 };
      return fixtureError(
        route,
        409,
        "Fixture revision conflict; review the latest operation.",
      );
    },
  );
  const panel = await show(page);
  await expandOperation(panel);
  await panel
    .getByRole("button", { name: "Retry deletion", exact: true })
    .click();
  await expect(
    panel.getByText("Fixture retry permission denied.", { exact: true }),
  ).toBeVisible();
  await expect(panel.getByText("153", { exact: true })).toBeVisible();
  await panel
    .getByRole("button", { name: "Retry deletion", exact: true })
    .click();
  await expect(
    panel.getByText(/conflict|state changed/i).first(),
  ).toBeVisible();
  await expect
    .poll(
      () =>
        mock.reads.filter((path) => path === `/remote-machines/${machineId}`)
          .length,
    )
    .toBeGreaterThan(1);
  expect(requests).toHaveLength(2);
  await expect(
    panel.getByRole("button", {
      name: /review.*latest|reload.*review|review.*again|refresh.*review/i,
    }),
  ).toBeVisible();
  expect(
    requests.every(
      (request) =>
        (request.body as { expected_revision: number }).expected_revision ===
        58,
    ),
  ).toBe(true);
});

test("closed resume admission retains existing machine reading and reviewed delete", async ({
  page,
}) => {
  const mock = await installMachineMock(page, { admissions: false });
  mock.machine.resource_state = "paused";
  const panel = await show(page);
  await expect(
    panel.getByRole("button", { name: "Resume machine", exact: true }),
  ).toBeDisabled();
  await selectTab(panel, "settings");
  await expect(
    panel.getByRole("button", { name: "Delete machine", exact: true }),
  ).toBeEnabled();
  expect(mock.writes).toEqual([]);
});

for (const multiple of [true, false]) {
  test(`remove current source assignment ${multiple ? "preserves other machines" : "revokes last machine grant only"}`, async ({
    page,
  }) => {
    const grant = sourceGrant(multiple);
    const mock = await installMachineMock(page, { grant });
    const writes: ApiWrite[] = [];
    await page.route(
      "**/api/v1/api-keys/parent-key/machine-grant",
      async (route) => {
        if (route.request().method() === "GET") return route.fallback();
        record(route, writes);
        const body = route.request().postDataJSON();
        mock.grant = multiple
          ? {
              ...grant,
              revision: 8,
              assignments: {
                [otherMachineId]: grant.assignments[otherMachineId]!,
              },
            }
          : {
              ...grant,
              revision: 8,
              status: "revoked",
              revoked_at: "2026-10-21T01:00:00Z",
            };
        if (multiple)
          expect(Object.keys(body.selection.assignments)).toEqual([
            otherMachineId,
          ]);
        await route.fulfill({ json: mock.grant });
      },
    );
    const panel = await show(page);
    await selectTab(panel, "access");
    await panel
      .getByRole("button", { name: "Manage source permissions", exact: true })
      .click();
    await expect(
      panel.getByText("Current parent Key review", { exact: true }),
    ).toBeVisible();
    await expect
      .poll(() => mock.reads.includes("/api-keys/parent-key"))
      .toBe(true);
    await panel
      .getByRole("button", { name: "Remove current Machine", exact: true })
      .click();
    const review = page.getByRole("dialog", {
      name: multiple
        ? "Remove this Machine from the source grant?"
        : "Remove the last Machine and revoke this source grant?",
      exact: true,
    });
    await expect(
      review
        .getByText(
          multiple
            ? /other.*machine|remaining.*machine/i
            : /entire.*grant|whole.*grant|last.*machine/i,
        )
        .first(),
    ).toBeVisible();
    await expect(
      review
        .getByText(/parent.*key.*(remain|preserv|not)|independent.*service/i)
        .first(),
    ).toBeVisible();
    for (const checkbox of await review.getByRole("checkbox").all())
      await checkbox.check();
    expect(writes).toEqual([]);
    await review
      .getByRole("button", {
        name: multiple
          ? "Remove current Machine"
          : "Remove and revoke source grant",
        exact: true,
      })
      .click();
    await expect.poll(() => writes.length).toBe(1);
    expect(writes[0]?.method).toBe(multiple ? "PUT" : "DELETE");
    expect(writes[0]?.path).toBe("/api-keys/parent-key/machine-grant");
    expect(writes[0]?.body).toMatchObject({
      expected_revision: 7,
      expected_grant_id: grant.id,
    });
    if (multiple) {
      expect(writes[0]?.body).toMatchObject({
        expected_state_version: sourceKey.state_version,
      });
      expect((writes[0]?.body as { selection: unknown }).selection).toEqual({
        separation: "shared_legacy",
        legacy_warning_acknowledged: true,
        assignments: {
          [otherMachineId]: {
            capabilities: grant.assignments[otherMachineId]!.capabilities,
            file_roots: ["/other-workspace"],
            service_ids: grant.assignments[otherMachineId]!.service_ids,
          },
        },
        expires_at: grant.expires_at,
      });
    } else {
      expect(writes[0]?.body).toEqual({
        expected_revision: 7,
        expected_grant_id: grant.id,
      });
    }
    expect(mock.writes).toEqual([]);
    await noOverflow(page);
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
    await page.getByRole("dialog", { name: "Review changes" })
      .getByRole("button", { name: "Save changes", exact: true }).click();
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
  expect(mock.reads.some((path) => /\/agents\/[^/]+\/grants/.test(path))).toBe(
    false,
  );
});

for (const status of [403, 503]) {
  test(`detail read ${status} exposes no stale machine actions`, async ({
    page,
  }) => {
    await installMachineMock(page, { detailStatus: status, listed: false });
    await page.goto(`/assistant/machines?machine=${machineId}`);
    const panel = detail(page);
    await expect(
      panel.getByText(
        status === 403
          ? "This machine is unavailable to this account."
          : "Fixture machine read failed.",
        { exact: true },
      ),
    ).toBeVisible();
    await expect(
      panel.getByRole("button", { name: "Retry", exact: true }),
    ).toBeVisible();
    await expect(panel.getByRole("tab")).toHaveCount(0);
    await expect(
      panel.getByRole("button", { name: "Delete machine", exact: true }),
    ).toHaveCount(0);
    await expect(
      panel.getByRole("button", { name: "Retry deletion", exact: true }),
    ).toHaveCount(0);
  });
}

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
  const mock = await installMachineMock(page, { agents: true, assigned: true, listed: false });
  const code = "ABCD-2345";
  const setup = {
    id: machineId,
    hostname: "fixture-work-mac",
    os: "macos",
    ip: "203.0.113.7",
    choices: { name: mock.machine.name, where: "this_computer", capabilities: ["shell", "files"] },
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
    route.fulfill({ json: { ...setup, status: connected ? "connected" : "approved" } }),
  );
  await page.route("**/api/v1/nodes", (route) =>
    route.fulfill({ json: { nodes: [{
      id: machineId,
      name: mock.machine.name,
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

for (const hosting of ["Managed by NyxID", "Personal connection"]) {
  test(`reviews workspace approval inside Details for a ${hosting} machine with capability editing off`, async ({ page }) => {
    const connected = hosting === "Personal connection";
    const mock = await installMachineMock(page, { agents: true, assigned: true, listed: !connected });
    if (connected) {
      await page.route("**/api/v1/nodes", (route) => route.fulfill({ json: { nodes: [{
        id: machineId, name: mock.machine.name, owner: { kind: "user", id: "test-user", display_name: "Owner" },
        is_connected: true, status: "online",
        machine: { os: "linux", arch: "amd64", roots: ["/workspace"], browser: true },
      }] } }));
    }
    await page.route("**/api/v1/users/me", async (route) => {
      await route.fulfill({ json: {
        id: "test-user", email: "fixture@example.test", is_active: true,
        email_verified: true, is_admin: false, onboarding_completed: true, created_at: new Date().toISOString(),
        capabilities: { enabled_features: ["experimental:ai-assistant", "experimental:remote-machines"] },
      } });
    });
    const api = `**/api/v1/assistant/nyxagent/agents/${agent.id}/machines`;
    const conversation = "nyxa-00000000000000000000000000000001";
    const cardId = "10000000-0000-4000-8000-000000000001";
    const review = `**/api/v1/assistant/nyxagent/conversations/${conversation}`;
    let allowed = false;
    const summary = "Approve shared legacy access for Fixture researcher on this machine.";
    const card = { id: cardId, kind: "action", summary, status: "pending", service_name: null, service_slug: null,
      tool_name: "nyxid__machine_capabilities", created_at: new Date().toISOString(), decided_at: null,
      expires_at: new Date(Date.now() + 900_000).toISOString() };
    await page.route(api, (route) => route.fulfill({ json: [{ node_id: machineId, name: "Test machine",
      revision: allowed ? 3 : 2, protocol_v2: true, can_edit: true, legacy: false,
      mode: allowed ? "shared_legacy" : "selection_required", selection_required: !allowed,
      saved_login_ids: [], ceiling: { ...emptyCapabilities, browser: true }, capabilities: emptyCapabilities }] }));
    await page.route(`${api}/${machineId}/context-request`, async (route) => {
      expect(route.request().postDataJSON().selection).toMatchObject({ expected_revision: 2, mode: "shared_legacy" });
      await route.fulfill({ json: { conversation_id: conversation, acknowledgement_id: cardId, status: "pending" } });
    });
    await page.route(`${review}?**`, async (route) => {
      expect(new URL(route.request().url()).searchParams.get("card")).toBe(cardId);
      await route.fulfill({ json: { acknowledgements: [card] } });
    });
    await page.route(`${review}/acknowledgements/${cardId}`, async (route) => {
      expect(route.request().postDataJSON()).toEqual({ decision: "allow" });
      allowed = true;
      await route.fulfill({ json: { ...card, status: "allowed", decided_at: new Date().toISOString() } });
    });
    await page.goto("/assistant/machines");
    await page.getByRole("article", { name: mock.machine.name! }).getByRole("button", { name: `Details for ${mock.machine.name}` }).click();
    const panel = detail(page);
    await expect(panel.getByText(hosting, { exact: true })).toBeVisible();
    await expect(panel.getByRole("button", { name: "Refresh machine" })).toBeVisible();
    const badges = panel.getByRole("group", { name: "Enabled capability badges" });
    await expect(badges.getByText(connected ? "Browser" : "Commands", { exact: true })).toBeVisible();
    await selectTab(panel, "access");
    await panel.getByRole("combobox", { name: "Agent for machine access" }).click();
    await page.getByRole("option", { name: new RegExp(`^${agent.display_name}`) }).click();
    await expect(panel.getByText("Approval needed", { exact: true })).toBeVisible();
    await expect(panel.getByText("This agent needs your approval to use this machine. Choose an access option below.", { exact: true })).toBeVisible();
    const request = panel.getByRole("button", { name: "Request approval for shared access", exact: true });
    const reviewLink = panel.getByRole("link", { name: "Review machine access approval", exact: true });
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
}

for (const scenario of [
  { width: 390, language: "en" },
  { width: 1280, language: "en" },
  { width: 320, language: "zh-CN" },
  { width: 390, language: "zh-TW" },
]) {
  test(`reveals programmatic tabs without overflow at ${scenario.width}px in ${scenario.language}`, async ({ page }) => {
    await page.setViewportSize({ width: scenario.width, height: 900 });
    await installMachineMock(page);
    await show(page);
    const labels = await page.evaluate(async language => {
      const modulePath = "/src/i18n/index.ts";
      const uiModulePath = "/src/i18n/use-ui-translation.ts";
      const { appI18n } = await import(modulePath);
      const { translateUi } = await import(uiModulePath);
      await appI18n.changeLanguage(language);
      return Object.fromEntries(["Machine details", "Review billing", "Billing", "Overview", "Review agent access", "Access"].map(key => [key, translateUi(key)]));
    }, scenario.language);
    const panel = page.getByRole("dialog", { name: labels["Machine details"], exact: true });
    const withinTabList = (element: HTMLElement) => {
      const list = element.closest('[role="tablist"]')!.getBoundingClientRect();
      const tab = element.getBoundingClientRect();
      return tab.left >= list.left - 1 && tab.right <= list.right + 1;
    };
    await panel.getByRole("button", { name: labels["Review billing"], exact: true }).click();
    const billing = panel.getByRole("tab", { name: labels["Billing"], exact: true });
    await expect(billing).toHaveAttribute("aria-selected", "true");
    await expect.poll(() => billing.evaluate(withinTabList)).toBe(true);
    await noOverflow(page);
    await panel.getByRole("tab", { name: labels["Overview"], exact: true }).click();
    await panel.getByRole("button", { name: labels["Review agent access"], exact: true }).click();
    const access = panel.getByRole("tab", { name: labels["Access"], exact: true });
    await expect(access).toHaveAttribute("aria-selected", "true");
    await expect.poll(() => access.evaluate(withinTabList)).toBe(true);
    await noOverflow(page);
  });
}
