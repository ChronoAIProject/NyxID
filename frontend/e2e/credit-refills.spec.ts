import { expect, test, type Locator, type Page } from "@playwright/test";
import { displayedMaximum, refill, schedule } from "../src/test/credit-refills";
import { view } from "../src/test/credit-offers";
import { mockDashboard } from "./managed-onboarding-fixtures";

const root = "/admin/credits/refills";
const schedules = "/admin/credits?tab=schedules";

test("same-minute refills identify each person and job after reload", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 960 });
  await mockCredits(page);
  const people = ["Maya Chen", "Jon Bell"].map((display_name) => ({
    id: crypto.randomUUID(),
    display_name,
    is_active: true,
  }));
  const jobs = people.map((person) => ({
    ...refill,
    id: crypto.randomUUID(),
    people: 1,
    nothing: 0,
    missing: 0,
    maximum: "25",
    target_kind: "selected_users",
    target_user_ids: [person.id],
  }));
  await page.route("**/api/v1/admin/users?**", (route) =>
    route.fulfill({ json: { users: people, total: people.length } }),
  );
  await page.route(`**/api/v1${root}**`, (route) =>
    route.fulfill({
      json: jobs.find((job) => route.request().url().endsWith(job.id)) ?? {
        items: jobs,
        next: null,
      },
    }),
  );
  await page.goto(schedules);
  const rows = page
    .getByRole("region", { name: "Refills" })
    .getByRole("article");
  await expect(rows).toHaveCount(2);
  await page.reload();
  for (const [index, job] of jobs.entries()) {
    const row = rows.nth(index);
    const name = people[index]!.display_name;
    const id = job.id.slice(0, 8);
    await expect(row).toContainText(name);
    await expect(row).toContainText(id);
    await row.getByRole("button", { name: "View refill" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText(name);
    await expect(dialog).toContainText(id);
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
  }
  await page.screenshot({ path: test.info().outputPath("list.png") });
});

async function mockCredits(page: Page) {
  await mockDashboard(page);
  await page.route("**/api/v1/**", async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname.slice("/api/v1".length);
    if (path === "/users/me")
      return route.fulfill({
        json: {
          id: refill.created_by,
          role: "admin",
          is_admin: true,
          is_active: true,
          email_verified: true,
          capabilities: { billing_available: true },
        },
      });
    if (path === "/billing/offers")
      return route.fulfill({
        json: { enabled: true, refills: true, items: [] },
      });
    if (path === "/catalog") return route.fulfill({ json: { entries: [] } });
    if (path === "/admin/credits/schedules")
      return route.fulfill({ json: { schedules: [schedule] } });
    if (path === "/admin/credits/allocations/summary")
      return route.fulfill({
        json: {
          allocations_v1: true,
          summary: {
            remaining: "0",
            unreserved: "0",
            held: "0",
            pending_activation: "0",
            pending_reclaim: "0",
            expired_awaiting_cleanup: "0",
            restricted: "0",
            generated_at: schedule.created_at,
          },
        },
      });
    if (path === root && request.method() === "GET")
      return route.fulfill({ json: { items: [], next: null } });
    return route.fallback();
  });
}

async function openSetup(page: Page) {
  await page.goto(schedules);
  await page.getByRole("button", { name: "Schedule actions" }).click();
  await page.getByRole("menuitem", { name: "Refill" }).click();
  return page.getByRole("dialog");
}

async function preview(page: Page) {
  await mockCredits(page);
  let job: typeof refill | undefined;
  let finish = false;
  await page.route(`**/api/v1${root}**`, async (route) => {
    const request = route.request();
    const path = new URL(request.url()).pathname.slice("/api/v1".length);
    if (path === root && request.method() === "GET")
      return route.fulfill({ json: { items: job ? [job] : [], next: null } });
    if (path === root) {
      expect(request.method()).toBe("POST");
      expect(request.postDataJSON()).toEqual({
        request_id: expect.any(String),
        schedule_id: schedule.id,
        expected_updated_at: schedule.updated_at,
        mode: "fill",
        target_kind: "all_users",
        target_user_ids: [],
        target_org_ids: [],
        target_group_ids: [],
      });
      job = { ...refill, state: "previewing", confirm_by: null };
    } else if (path === `${root}/${refill.id}`) {
      if (job?.state === "previewing") job = refill;
      else if (job?.state === "running" && finish)
        job = {
          ...job,
          state: "completed",
          processed: job.people,
          issued: job.maximum,
        };
    } else if (path === `${root}/${refill.id}/confirm`) {
      expect(request.method()).toBe("POST");
      expect(request.postDataJSON()).toEqual({});
      expect(job?.state).toBe("ready");
      job = {
        ...refill,
        state: "running",
        confirmed_at: new Date().toISOString(),
        processed: refill.nothing,
        skipped: refill.nothing,
      };
    } else if (path === `${root}/${refill.id}/stop` && job) {
      expect(request.method()).toBe("POST");
      expect(request.postDataJSON()).toEqual({});
      job = { ...job, state: "stopped" };
    } else return route.fallback();
    return route.fulfill({ json: job });
  });
  const dialog = await openSetup(page);
  await dialog.getByRole("button", { name: "Preview" }).click();
  await expect(dialog.getByText("Preparing preview")).toBeVisible();
  await expect(
    dialog.getByText(displayedMaximum, { exact: false }),
  ).toBeVisible();
  const confirm = dialog.getByRole("button", { name: "Confirm", exact: true });
  await expect(confirm).toBeEnabled();
  await page.screenshot({
    path: test.info().outputPath("preview.png"),
    animations: "disabled",
  });
  await confirm.click();
  await expect(dialog.getByText("Running")).toBeVisible();
  await expect(
    dialog.getByText(
      `Processed ${refill.nothing} of ${refill.people} · Skipped ${refill.nothing}`,
    ),
  ).toBeVisible();
  return () => {
    finish = true;
  };
}

test("a confirmed refill reports progress through completion", async ({
  page,
}) => {
  const complete = await preview(page);
  complete();
  await expect(page.getByRole("dialog").getByText("Completed")).toBeVisible();
});

test("a running refill can be reopened and stopped on a phone", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await preview(page);
  await page.reload();
  await page.getByRole("button", { name: "View refill" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByText(/credits already given/)).toBeVisible();
  await dialog.getByRole("button", { name: "Stop" }).click();
  await expect(dialog.getByText("Stopped")).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: "Stop", exact: true }),
  ).toHaveCount(0);
});

async function doubleTap(page: Page, button: Locator) {
  await button.tap({ trial: true });
  const box = (await button.boundingBox())!;
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.touchscreen.tap(x, y);
  await page.waitForTimeout(165);
  await page.touchscreen.tap(x, y);
  await page.waitForTimeout(250);
}

test.describe("same-position taps", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true });

  for (const scenario of [
    "retry Preview",
    "fresh Preview",
    "Confirm succeeds",
    "Confirm returns 503",
    "Confirm loses the response",
  ]) {
    test(scenario, async ({ page }) => {
      await mockCredits(page);
      const posts: string[] = [];
      const keys: string[] = [];
      let job = refill;
      await page.route(`**/api/v1${root}**`, async (route) => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        if (request.method() === "GET")
          return path.endsWith(root)
            ? route.fallback()
            : route.fulfill({ json: job });
        const action = path.split("/").at(-1)!;
        posts.push(action);
        if (action === "refills") {
          keys.push(request.postDataJSON().request_id);
          if (scenario === "retry Preview" && keys.length === 1)
            return route.abort();
          if (scenario === "fresh Preview")
            job = { ...refill, state: "previewing", confirm_by: null };
        } else if (action === "confirm") {
          if (posts.length === 2) {
            if (scenario === "Confirm returns 503")
              return route.fulfill({
                status: 503,
                json: { error_code: 12900, message: "Unavailable" },
              });
            if (scenario === "Confirm loses the response") return route.abort();
          }
          job = {
            ...refill,
            state: "running",
            confirmed_at: refill.created_at,
          };
        } else job = { ...job, state: "stopped" };
        return route.fulfill({ json: job });
      });
      const dialog = await openSetup(page);
      const preview = dialog.getByRole("button", { name: "Preview" });
      const confirm = dialog.getByRole("button", {
        name: "Confirm",
        exact: true,
      });
      if (scenario === "fresh Preview") {
        await doubleTap(page, preview);
        expect(posts).toEqual(["refills"]);
        await expect(dialog.getByText("Preparing preview")).toBeVisible();
      } else if (scenario === "retry Preview") {
        await preview.tap();
        await expect(dialog.getByText(/Could not reach/)).toBeVisible();
        await doubleTap(page, preview);
        expect(posts).toEqual(["refills", "refills"]);
        expect(keys[1]).toBe(keys[0]);
        await expect(dialog.getByText("Ready to confirm")).toBeVisible();
        await confirm.tap();
        await expect(dialog.getByText("Running")).toBeVisible();
        expect(posts).toEqual(["refills", "refills", "confirm"]);
      } else {
        await preview.tap();
        await doubleTap(page, confirm);
        expect(posts).toEqual(["refills", "confirm"]);
        if (scenario !== "Confirm succeeds") {
          await expect(
            dialog.getByText(/temporarily unavailable|Could not reach/),
          ).toBeVisible();
          await confirm.tap();
        }
        await expect(dialog.getByText("Running")).toBeVisible();
        if (scenario !== "Confirm succeeds")
          expect(posts).toEqual(["refills", "confirm", "confirm"]);
      }
    });
  }
});

for (const response of ["404", "refills disabled"]) {
  test(`Back from personal Billing waits for offers with ${response}`, async ({
    page,
  }) => {
    await mockCredits(page);
    const offers = page.getByRole("tab", { name: "Offers" });
    const refills = page.getByRole("heading", { name: "Refills" });
    const actions = page.getByRole("button", { name: "Schedule actions" });
    await page.goto(schedules);
    await expect(page.getByText("No refills yet.")).toBeVisible();
    await expect(offers).toBeVisible();
    await expect(actions).toBeVisible();
    await page.route("**/api/v1/billing/offers", (route) =>
      route.fulfill({ json: { enabled: true, refills: true, items: [view] } }),
    );
    await page.getByRole("link", { name: "Billing & Usage" }).click();
    await expect(
      page.getByRole("link", { name: /Welcome credits/ }),
    ).toBeVisible();
    const requests: string[] = [];
    page.on("request", (request) => {
      if (request.url().includes(root)) requests.push(request.method());
    });
    const check = page.waitForRequest("**/api/v1/billing/offers");
    const answer = Promise.withResolvers<void>();
    await page.route("**/api/v1/billing/offers", async (route) => {
      await answer.promise;
      return response === "404"
        ? route.fulfill({
            status: 404,
            json: { error_code: 1003, message: "Missing" },
          })
        : route.fulfill({ json: { enabled: true, refills: false, items: [] } });
    });
    await page.goBack();
    const request = await check;
    await expect(
      page.getByRole("tab", { name: "Schedules", selected: true }),
    ).toBeVisible();
    await expect(
      page.getByText("Active", { exact: true }).first(),
    ).toBeVisible();
    expect.soft(requests).toEqual([]);
    expect.soft(await actions.count()).toBe(0);
    expect.soft(await refills.count()).toBe(0);
    expect.soft(await offers.count()).toBe(0);
    answer.resolve();
    await (await request.response())!.finished();
    await expect(offers).toHaveCount(response === "404" ? 0 : 1);
    await expect(refills).toHaveCount(0);
    await expect(actions).toHaveCount(0);
    expect(requests).toEqual([]);
  });
}
