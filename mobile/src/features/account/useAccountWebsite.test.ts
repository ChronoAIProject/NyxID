import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { hookHarness } from "../assistant/assistantHookTestHarness";

function setup(platform = "android") {
  const listeners = new Map<string, Set<(state?: string) => void>>();
  const h = hookHarness<(url: string) => Promise<boolean>>({
    "react-native": {
      Platform: { OS: platform },
      AppState: {
        currentState: "active",
        addEventListener: (
          event: string,
          listener: (state?: string) => void,
        ) => {
          const callbacks = listeners.get(event) ?? new Set();
          callbacks.add(listener);
          listeners.set(event, callbacks);
          return { remove: () => callbacks.delete(listener) };
        },
      },
    },
    "expo-web-browser": {
      openBrowserAsync: async () => ({
        type: platform === "android" ? "opened" : "dismiss",
      }),
    },
  });
  const { useAccountWebsite } = h.load(
    fileURLToPath(new URL("./useAccountWebsite.ts", import.meta.url)),
  ) as {
    useAccountWebsite: () => (url: string) => Promise<boolean>;
  };
  h.mount(useAccountWebsite);
  return {
    h,
    emit: (event: string, state?: string) => {
      for (const callback of listeners.get(event) ?? []) callback(state);
    },
    listeners,
  };
}

test("Android resumed return uses window focus after losing focus without a background transition", async (t) => {
  const e = setup();
  t.after(e.h.unmount);
  let returned: boolean | undefined;
  const pending = e.h
    .value()("https://example.test/register")
    .then((value) => {
      returned = value;
    });
  await e.h.settle();
  e.emit("focus");
  await e.h.settle();
  assert.equal(
    returned,
    undefined,
    "launch or an initial focus does not indicate return",
  );
  e.emit("blur");
  e.emit("focus");
  await e.h.settle();
  assert.equal(
    returned,
    true,
    "a resumed window must release the browser wait on return",
  );
  await pending;
  assert.ok(
    [...e.listeners.values()].every((callbacks) => callbacks.size === 0),
  );
});

test("ordinary Android background return and iOS dismissal still complete", async (t) => {
  for (const platform of ["android", "ios"]) {
    const e = setup(platform);
    t.after(e.h.unmount);
    const pending = e.h.value()("https://example.test/orgs/example");
    if (platform === "android") {
      e.emit("change", "background");
      e.emit("change", "active");
    }
    assert.equal(await pending, true);
  }
});

test("unmount cancels a pending Android browser wait", async () => {
  const e = setup();
  const pending = e.h.value()("https://example.test/register");
  await e.h.settle();
  e.h.unmount();
  assert.equal(await pending, false);
  assert.ok(
    [...e.listeners.values()].every((callbacks) => callbacks.size === 0),
  );
});
