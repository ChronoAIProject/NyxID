import { expect, it } from "vitest";
import { claim, draft, receipt, view } from "@/test/credit-offers";
import { apiErrorBody } from "@/lib/api-error";
import {
  offerFormSchema,
  offerViewSchema,
  offerListSchema,
  adminOffersSchema,
  offerClaimsSchema,
} from "./credit-offers";

it("reads the offer, receipt, admin, claims and error responses", () => {
  const claimed = { ...view, state: "claimed", receipt };
  const list = { enabled: true, refills: false, items: [view] };
  const offers = { items: [draft], next: draft.id };
  const claims = { items: [claim], next: null };
  const error = {
    error: "conflict",
    error_code: 1004,
    message: "Refresh",
    details: { reason: "stale" },
  };
  expect(offerListSchema.parse(list)).toEqual(list);
  expect(offerViewSchema.parse(claimed)).toEqual(claimed);
  expect(
    offerViewSchema.parse({ ...view, expiry: { at: view.ends_at } }).expiry,
  ).toEqual({ at: view.ends_at });
  expect(adminOffersSchema.parse(offers)).toEqual(offers);
  expect(offerClaimsSchema.parse(claims)).toEqual(claims);
  expect(apiErrorBody(error, 409)).toMatchObject(error);
});

it("validates the date boundaries, claim count and shared service limits", () => {
  const schema = offerFormSchema(2);
  const values = {
    ...draft,
    expiryKind: "at",
    days: "1",
    at: draft.ends_at,
    max_claims: "2",
    all_services: false,
    service_refs: ["service"],
    service_limits: [{ label: "", service_refs: ["service"], amount: "1" }],
  };
  expect(schema.safeParse(values).success).toBe(true);
  for (const invalid of [
    { max_claims: "1" },
    { title: " " },
    { starts_at: values.ends_at },
    { at: values.starts_at },
    { expiryKind: "days", days: "3651" },
    { service_refs: [] },
    { service_limits: [...values.service_limits, ...values.service_limits] },
    { amount: "0.999999999999" },
  ])
    expect(schema.safeParse({ ...values, ...invalid }).success).toBe(false);
});

it("rejects contradictory receipts, imprecise amounts and ambiguous expiry", () => {
  for (const invalid of [
    { state: "claimed" },
    { receipt },
    { amount: 1 },
    { amount: "0.0000000000001" },
    { expiry: { at: view.ends_at, days: 1 } },
  ])
    expect(offerViewSchema.safeParse({ ...view, ...invalid }).success).toBe(
      false,
    );
});
