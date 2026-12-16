import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";

function setup(platform = "android", opening?: Promise<{ type: string }>) {
  const listeners = new Map<string, Set<(state?: string) => void>>();
  const appState = {
    currentState: "active",
    addEventListener: (event: string, listener: (state?: string) => void) => {
      const callbacks = listeners.get(event) ?? new Set();
      callbacks.add(listener);
      listeners.set(event, callbacks);
      return { remove: () => callbacks.delete(listener) };
    },
  };
  const h = hookHarness<(url: string) => Promise<boolean>>({
    "react-native": {
      Platform: { OS: platform },
      AppState: appState,
    },
    "expo-web-browser": {
      openBrowserAsync: async () =>
        opening ?? {
          type: platform === "android" ? "opened" : "dismiss",
        },
    },
  });
  const { useAccountWebsite } = h.load(
    fileURLToPath(new URL("./useAccountWebsite.ts", import.meta.url)),
  ) as {
    useAccountWebsite: () => { openWebsite: (url: string) => Promise<boolean> };
  };
  h.mount(() => useAccountWebsite().openWebsite);
  return {
    h,
    emit: (event: string, state?: string) => {
      if (event === "change" && state !== undefined)
        appState.currentState = state;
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

for (const departedDuringLaunch of [false, true])
  test(`a completed launch-time focus cycle is discarded and the next return still completes (departure during launch: ${departedDuringLaunch})`, async (t) => {
    const opening = deferred<{ type: string }>();
    const e = setup("android", opening.promise);
    t.after(e.h.unmount);
    let returned: boolean | undefined;
    const pending = e.h
      .value()("https://example.test/register")
      .then((value) => {
        returned = value;
      });
    e.emit("blur");
    e.emit("focus");
    // A fresh departure can precede the launch acknowledgement; its return is later.
    if (departedDuringLaunch) e.emit("blur");
    opening.resolve({ type: "opened" });
    await e.h.settle();
    assert.equal(returned, undefined);
    if (!departedDuringLaunch) e.emit("blur");
    e.emit("focus");
    await pending;
    assert.equal(returned, true);
    assert.ok(
      [...e.listeners.values()].every((callbacks) => callbacks.size === 0),
    );
  });

test("a discarded launch-time focus cycle still permits a later foreground return", async (t) => {
  const opening = deferred<{ type: string }>();
  const e = setup("android", opening.promise);
  t.after(e.h.unmount);
  let returned: boolean | undefined;
  const pending = e.h
    .value()("https://example.test/orgs/example")
    .then((value) => {
      returned = value;
    });
  e.emit("blur");
  e.emit("focus");
  opening.resolve({ type: "opened" });
  await e.h.settle();
  assert.equal(returned, undefined);
  e.emit("change", "background");
  e.emit("change", "active");
  await pending;
  assert.equal(returned, true);
});

test("leaving the caller cancels after a launch-time focus cycle was discarded", async () => {
  const opening = deferred<{ type: string }>();
  const e = setup("android", opening.promise);
  let returned: boolean | undefined;
  const pending = e.h
    .value()("https://example.test/register")
    .then((value) => {
      returned = value;
    });
  try {
    e.emit("blur");
    e.emit("focus");
    opening.resolve({ type: "opened" });
    await e.h.settle();
    assert.equal(returned, undefined);
  } finally {
    e.h.unmount();
    await pending;
  }
  assert.equal(returned, false);
  assert.ok(
    [...e.listeners.values()].every((callbacks) => callbacks.size === 0),
  );
});
