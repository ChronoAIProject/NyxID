import { beforeEach, afterEach, expect, it, vi } from "vitest";
import { billingCheckoutReturn, consumeBillingCheckoutReturn, rememberBillingCheckout } from "./billing-checkout-return";
const key = "nyxid:billing-checkout-return:v1";
const actor = "11111111-1111-4111-8111-111111111111";
const org = "22222222-2222-4222-8222-222222222222";
beforeEach(() => { sessionStorage.clear(); vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });
it("restores org selection once after checkout, including assistant panel", () => {
  for (const presentation of ["page", "panel"] as const) {
    rememberBillingCheckout(actor, org, presentation);
    expect(consumeBillingCheckoutReturn(undefined, {})).toBeUndefined();
    expect(consumeBillingCheckoutReturn(actor, {})).toEqual(presentation === "page"
      ? { to: "/billing", search: { ownerId: org } }
      : { to: "/assistant", search: { panel: "billing", panelOwnerId: org } });
    expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
  }
});
it("never changes explicit navigation or another person's selection", () => {
  rememberBillingCheckout(actor, org, "page");
  expect(consumeBillingCheckoutReturn(actor, { tab: "usage" })).toBeUndefined();
  rememberBillingCheckout(actor, org, "page");
  expect(consumeBillingCheckoutReturn(org, {})).toBeUndefined();
  expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
});
it("restores the panel from Stripe's owner-bound return and respects other destinations", () => {
  for (const ownerId of [org, undefined]) {
    rememberBillingCheckout(actor, ownerId, "panel");
    expect(consumeBillingCheckoutReturn(actor, { ownerId: ownerId ?? actor })).toEqual({
      to: "/assistant", search: { panel: "billing", panelOwnerId: ownerId },
    });
  }
  rememberBillingCheckout(actor, undefined, "panel");
  expect(consumeBillingCheckoutReturn(actor, { ownerId: org })).toBeUndefined();
  rememberBillingCheckout(actor, org, "panel");
  expect(consumeBillingCheckoutReturn(actor, { ownerId: org, tab: "usage" })).toBeUndefined();
});
it("expires metadata after two hours and leaves ordinary personal return unchanged", () => {
  rememberBillingCheckout(actor, org, "page");
  vi.advanceTimersByTime(2 * 60 * 60 * 1000);
  expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
  rememberBillingCheckout(actor, undefined, "page");
  expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
});
it("requires a signed-in actor for org checkout without storing payment credentials", () => {
  expect(() => rememberBillingCheckout(undefined, org, "page")).toThrow("Sign in again");
  rememberBillingCheckout(actor, org, "page");
  expect(JSON.parse(sessionStorage.getItem(sessionStorage.key(0)!)!)).toEqual({
    actorId: actor, ownerId: org, presentation: "page", expiresAt: Date.now() + 7200000,
  });
});

it("preserves v1 wire data, including mixed-case UUIDs and absent owners", () => {
  const mixedCase = "AbCdEf09-1234-4aBc-8DeF-0123456789aB";
  for (const ownerId of [mixedCase, undefined]) {
    rememberBillingCheckout(mixedCase, ownerId, "panel");
    expect(sessionStorage.getItem(key)).toBe(JSON.stringify({
      actorId: mixedCase, ownerId, presentation: "panel", expiresAt: Date.now() + 7200000,
    }));
    expect(billingCheckoutReturn(mixedCase, {})).toEqual({
      to: "/assistant", search: { panel: "billing", panelOwnerId: ownerId },
    });
    expect(sessionStorage.getItem(key)).not.toBeNull();
    expect(billingCheckoutReturn(mixedCase.toLowerCase(), {})).toBeUndefined();
  }
});

it("reads legacy v1 records and rejects invalid, expired, or future-dated metadata", () => {
  const record = { actorId: actor, ownerId: org, presentation: "panel", expiresAt: Date.now() + 7200000 };
  sessionStorage.setItem(key, JSON.stringify(record));
  expect(consumeBillingCheckoutReturn(actor, { ownerId: org, ignored: undefined })).toEqual({
    to: "/assistant", search: { panel: "billing", panelOwnerId: org },
  });
  for (const invalid of [
    { ...record, actorId: "not-a-uuid" }, { ...record, ownerId: "card-number" },
    { ...record, presentation: "other" }, { ...record, expiresAt: "later" },
    { ...record, expiresAt: Date.now() }, { ...record, expiresAt: Date.now() + 7200001 },
  ]) {
    sessionStorage.setItem(key, JSON.stringify(invalid));
    expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
    expect(sessionStorage.getItem(key)).toBeNull();
  }
  sessionStorage.setItem(key, "{invalid json");
  expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
});

it("keeps write validation and exact organization error messages", () => {
  const storageError = "Allow session storage before continuing so payment returns to this organization's Billing view.";
  expect(() => rememberBillingCheckout(undefined, org, "page")).toThrow("Sign in again before adding organization credits.");
  expect(() => rememberBillingCheckout("not-a-uuid", org, "page")).toThrow(storageError);
  expect(() => rememberBillingCheckout(actor, "payment-secret", "page")).toThrow(storageError);
  expect(() => rememberBillingCheckout(actor, org, "invalid" as "page")).toThrow(storageError);
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(() => rememberBillingCheckout(undefined, undefined, "page")).not.toThrow();
  expect(() => rememberBillingCheckout("not-a-uuid", undefined, "page")).not.toThrow();
  expect(sessionStorage.getItem(key)).toBeNull();
  vi.stubGlobal("sessionStorage", { setItem: () => { throw new Error("denied"); } });
  expect(() => rememberBillingCheckout(actor, org, "panel")).toThrow(storageError);
  expect(() => rememberBillingCheckout(actor, undefined, "panel")).not.toThrow();
});

it("ignores storage read and removal denial", () => {
  vi.stubGlobal("sessionStorage", {
    getItem: () => { throw new Error("denied"); },
    removeItem: () => { throw new Error("denied"); },
  });
  expect(consumeBillingCheckoutReturn(actor, {})).toBeUndefined();
});
