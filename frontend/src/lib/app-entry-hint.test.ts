import { readFileSync } from "node:fs";
import path from "node:path";
import { runInNewContext } from "node:vm";
import { afterEach, expect, it } from "vitest";
import { forgetAppEntry, hasAppEntryHint, rememberAppEntry } from "./app-entry-hint";

afterEach(forgetAppEntry);

it("remembers confirmed sessions without storing identity, then forgets on sign-out", () => {
  rememberAppEntry();
  expect(hasAppEntryHint()).toBe(true);
  expect(document.cookie).toContain("nyxid_app_hint=1");
  forgetAppEntry();
  expect(hasAppEntryHint()).toBe(false);
});

const entryScript = readFileSync(path.resolve("scripts/app-entry-hint.js"), "utf8");

function enter(path: string, cookie: string) {
  const destinations: string[] = [];
  const location = { protocol: "https:", pathname: path, search: "?code=example", hash: "#section", replace: (value: string) => destinations.push(value) };
  const style = { visibility: "" };
  runInNewContext(entryScript, { location, document: { cookie, documentElement: { style } } });
  return { destinations, style };
}

it.each(["/", "/zh", "/zh/"])("selects the app before the public body at %s", path => {
  const result = enter(path, "other=1; __Host-nyx_app_hint=1");
  expect(result.destinations).toEqual(["/assistant?code=example#section"]);
  expect(result.style.visibility).toBe("hidden");
});

it.each(["", "__Host-nyx_app_hint=0", "other___Host-nyx_app_hint=1", "nyxid_app_hint=1"])("keeps the HTTPS homepage public without its exact hint: %s", cookie => {
  expect(enter("/", cookie)).toEqual({ destinations: [], style: { visibility: "" } });
});

it.each(["/pricing", "/docs", "/login", "/login/device", "/assistant", "/settings"])("preserves explicit navigation to %s", path => {
  expect(enter(path, "__Host-nyx_app_hint=1").destinations).toEqual([]);
});
