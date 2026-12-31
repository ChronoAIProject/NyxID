import { expect, it } from "vitest";
import { returnOfferId } from "./credit-offer-url";

it("only attaches an offer to registration for a complete local offer path", () => {
  const id = crypto.randomUUID();
  const path = `/credits/offers/${id}`;
  expect(returnOfferId(path)).toBe(id);
  expect(returnOfferId(location.origin + path)).toBe(id);
  for (const destination of [
    undefined,
    "/other",
    "/credits/offers/invalid",
    `https://example.test${path}`,
    path + "/extra",
    path + "?next=/other",
  ])
    expect(returnOfferId(destination)).toBeUndefined();
});
