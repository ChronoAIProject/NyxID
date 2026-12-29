import { afterEach, expect, it, vi } from "vitest";
import { captureTemplateLink, clearTemplateLink, takeTemplateLink, templateLink } from "./workspace-template-link";

const secret = "a1".repeat(32);
function arrive(value = secret) {
  history.replaceState(null, "", templateLink(value));
  captureTemplateLink();
  expect(location.pathname).toBe("/assistant/workspaces");
  expect(location.hash).toBe("");
  expect(location.search).toBe("");
}

afterEach(() => {
  vi.useRealTimers();
  clearTemplateLink();
  history.replaceState(null, "", "/");
});

it("removes a template fragment before routing and hands it to the directory once", () => {
  arrive();
  expect(takeTemplateLink()).toBe(secret);
  expect(takeTemplateLink()).toBeUndefined();
  expect(JSON.stringify(sessionStorage)).not.toContain(secret);
  expect(JSON.stringify(localStorage)).not.toContain(secret);
});

it("expires a sign-in handoff and clears it on account change or a malformed fragment", () => {
  vi.useFakeTimers();
  arrive();
  vi.advanceTimersByTime(15 * 60_000);
  expect(takeTemplateLink()).toBeUndefined();
  arrive();
  clearTemplateLink();
  expect(takeTemplateLink()).toBeUndefined();
  arrive();
  arrive("bad");
  expect(takeTemplateLink()).toBeUndefined();
});
