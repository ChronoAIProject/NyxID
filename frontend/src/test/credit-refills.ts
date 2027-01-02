import type { CreditSchedule } from "@/schemas/billing-credits";
import type { RefillJob } from "@/schemas/credit-refills";

const now = new Date();
const outcomes = ["first", "full", "refill"];
const fraction = "000000000001";
const largestWhole = BigInt(Number.MAX_SAFE_INTEGER) / 1_000_000n;
export const displayedMaximum = `${largestWhole.toLocaleString("en-US")}.${fraction}`;
export const schedule: CreditSchedule = {
  id: crypto.randomUUID(),
  amount: String(largestWhole),
  amount_credits: Number(largestWhole),
  amount_micros: Number(largestWhole * 1_000_000n),
  recurrence: "monthly",
  expiry: { kind: "end_of_period" },
  target_kind: "all_users",
  target_user_ids: [],
  scope: { all_services: true, service_ids: [], service_slugs: [] },
  is_active: true,
  created_by: crypto.randomUUID(),
  created_at: now.toISOString(),
  updated_at: now.toISOString().replace(/\.\d{3}Z$/, "Z"),
  skipped_periods: 0,
};

export const refill: RefillJob = {
  id: crypto.randomUUID(),
  created_by: schedule.created_by,
  created_at: now.toISOString(),
  confirmed_at: null,
  schedule_id: schedule.id,
  mode: "fill",
  target_kind: "all_users",
  target_user_ids: [],
  target_org_ids: [],
  target_group_ids: [],
  state: "ready",
  people: outcomes.length,
  missing: outcomes.filter((outcome) => outcome === "first").length,
  nothing: outcomes.filter((outcome) => outcome === "full").length,
  maximum: `${largestWhole}.${fraction}`,
  processed: 0,
  skipped: 0,
  issued: "0",
  confirm_by: new Date(now.getTime() + 15 * 60_000).toISOString(),
};
