import { expect, it } from "vitest";
import { refill, schedule } from "@/test/credit-refills";
import {
  createRefillSchema,
  refillJobSchema,
  refillJobsSchema,
} from "./credit-refills";

it("reads exact credit totals and a nullable cursor without accepting extra fields", () => {
  const page = { items: [refill], next: refill.id };
  expect(refillJobsSchema.parse(page)).toEqual(page);
  expect(refillJobsSchema.parse({ items: [], next: null }).items).toEqual([]);
  expect(refillJobsSchema.safeParse({ ...page, extra: true }).success).toBe(
    false,
  );
  for (const change of [
    { extra: true },
    { maximum: 1 },
    { issued: 0 },
    { people: 0.5 },
    { skipped: -1 },
    { state: "unknown" },
    { confirm_by: "tomorrow" },
  ]) {
    const job = { ...refill, ...change };
    expect(refillJobSchema.safeParse(job).success).toBe(false);
    expect(refillJobsSchema.safeParse({ ...page, items: [job] }).success).toBe(
      false,
    );
  }
});

it("keeps the schedule version and accepts only the chosen recipients", () => {
  const input = {
    request_id: crypto.randomUUID(),
    schedule_id: schedule.id,
    expected_updated_at: schedule.updated_at,
    mode: "add",
    target_kind: "groups",
    target_group_ids: [crypto.randomUUID()],
    target_org_ids: [],
    target_user_ids: [],
  };
  expect(createRefillSchema.parse(input)).toEqual(input);
  for (const change of [
    { extra: true },
    { target_user_ids: [crypto.randomUUID()] },
    { target_group_ids: [] },
    {
      target_group_ids: [...input.target_group_ids, ...input.target_group_ids],
    },
    { target_kind: "all_users" },
  ])
    expect(createRefillSchema.safeParse({ ...input, ...change }).success).toBe(
      false,
    );
});
