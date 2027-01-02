import { expect, test, type Page } from "@playwright/test";
import { displayedMaximum, refill, schedule } from "../src/test/credit-refills";
import { mockDashboard } from "./managed-onboarding-fixtures";

async function preview(page: Page) {
  await mockDashboard(page);
  let job: typeof refill | undefined;
  let finish = false;
  const root = "/admin/credits/refills";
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
        },
      });
    if (path === "/billing/offers")
      return route.fulfill({
        json: { enabled: true, refills: true, items: [] },
      });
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
  await page.goto("/admin/credits?tab=schedules");
  await page.getByRole("button", { name: "Schedule actions" }).click();
  await page.getByRole("menuitem", { name: "Refill" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Preview" }).click();
  await expect(dialog.getByText("Preparing preview")).toBeVisible();
  await expect(
    dialog.getByText(displayedMaximum, { exact: false }),
  ).toBeVisible();
  await page.screenshot({ path: test.info().outputPath("preview.png") });
  await dialog.getByRole("button", { name: "Confirm", exact: true }).click();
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
