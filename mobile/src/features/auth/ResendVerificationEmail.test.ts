import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { ApiError } from "../../lib/api/ApiError";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";

type Element = { type: unknown; props: Record<string, any> };
function setup(email = "person@example.test", settings = false) {
  let epoch = 1;
  let failure: unknown;
  let pending: Promise<void> | undefined;
  const calls: Array<{ path: string; options: any }> = [];
  const jsx = (type: unknown, props: Element["props"]) => ({ type, props });
  const h = hookHarness<Element>({
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "../../components/PrimaryButton": { PrimaryButton: "Button" },
    "../../components/settings/SettingsList": { SettingsRow: "SettingsRow" },
    "../../components/workspace/WorkspaceUI": { Notice: "Notice" },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: true }),
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
    "../../lib/env": { NYXID_APP_SCHEME: "nyxid" },
    "../../lib/api/ApiError": {
      isApiError: (error: unknown) => error instanceof ApiError,
    },
    "../../lib/api/http": {
      requestJson: async (path: string, options: unknown) => {
        calls.push({ path, options });
        if (pending) await pending;
        if (failure) throw failure;
        return { message: "accepted" };
      },
    },
  });
  h.mock(
    "./verificationEmail",
    h.load(fileURLToPath(new URL("./verificationEmail.ts", import.meta.url))),
  );
  const { ResendVerificationEmail } = h.load(
    fileURLToPath(new URL("./ResendVerificationEmail.tsx", import.meta.url)),
  ) as any;
  h.mount(() => ResendVerificationEmail({ email, settings }));
  return {
    h,
    calls,
    button: () => h.value().props.children[0],
    feedback: () => h.value().props.children[1]?.props.message,
    fail: (error: unknown) => {
      failure = error;
    },
    hold: (promise: Promise<void>) => {
      pending = promise;
    },
    setEmail: (value: string) => {
      email = value;
      h.render();
    },
    replace: () => {
      epoch++;
    },
  };
}

for (const settings of [false, true])
  test(`recovery from ${settings ? "Settings" : "sign-in"} is explicit and public`, async (t) => {
    const e = setup(" person@example.test ", settings);
    t.after(e.h.unmount);
    const gate = deferred<void>();
    e.hold(gate.promise);
    assert.equal(e.calls.length, 0);
    e.button().props.onPress();
    e.button().props.onPress();
    await e.h.settle();
    assert.equal(e.calls.length, 1);
    assert.equal(e.button().props.disabled, true);
    assert.equal(e.calls[0]!.path, "/auth/resend-verification");
    assert.equal(e.calls[0]!.options.requiresAuth, false);
    assert.equal(e.calls[0]!.options.retryOnAuthFailure, false);
    assert.equal(
      JSON.stringify(e.calls[0]!.options.body),
      JSON.stringify({ email: "person@example.test", from_mobile: true }),
    );
    gate.resolve();
    await e.h.settle();
    assert.match(e.feedback(), /If this account needs verification/);
  });

test("invalid input sends nothing; rate limits and delivery outages remain retryable", async (t) => {
  const invalid = setup("invalid");
  t.after(invalid.h.unmount);
  invalid.button().props.onPress();
  await invalid.h.settle();
  assert.equal(invalid.calls.length, 0);
  assert.match(invalid.feedback(), /valid email/);
  for (const statusCode of [429, 503]) {
    const e = setup();
    t.after(e.h.unmount);
    e.fail(
      new ApiError({
        statusCode,
        errorCode: 1005,
        errorKey: "failure",
        message: "private diagnostic",
      }),
    );
    e.button().props.onPress();
    await e.h.settle();
    assert.match(
      e.feedback(),
      statusCode === 429 ? /Please wait/ : /Could not request/,
    );
    assert.equal(e.button().props.disabled, false);
    e.fail(undefined);
    e.button().props.onPress();
    await e.h.settle();
    assert.match(e.feedback(), /Check your inbox/);
  }
});

test("leaving or replacing the account suppresses late feedback", async (t) => {
  const e = setup();
  t.after(e.h.unmount);
  const gate = deferred<void>();
  e.hold(gate.promise);
  e.button().props.onPress();
  await e.h.settle();
  e.replace();
  gate.resolve();
  await e.h.settle();
  assert.equal(e.feedback(), undefined);
  assert.equal(e.button().props.disabled, false);
});

test("unmount aborts the public recovery request", async () => {
  const e = setup();
  const gate = deferred<void>();
  e.hold(gate.promise);
  e.button().props.onPress();
  await e.h.settle();
  e.h.unmount();
  assert.equal(e.calls[0]!.options.signal.aborted, true);
  gate.resolve();
});

for (const restore of [false, true])
  for (const failed of [false, true])
    test(`recipient changes suppress a late ${failed ? "error" : "response"}${restore ? " even after changing back" : ""}`, async (t) => {
      const e = setup("before@example.test");
      t.after(e.h.unmount);
      const gate = deferred<void>();
      e.hold(gate.promise);
      if (failed)
        e.fail(
          new ApiError({
            statusCode: 429,
            errorCode: 1005,
            errorKey: "rate_limited",
            message: "Please wait",
          }),
        );
      e.button().props.onPress();
      await e.h.settle();
      e.setEmail("after@example.test");
      if (restore) e.setEmail("before@example.test");
      gate.resolve();
      await e.h.settle();
      assert.equal(e.feedback(), undefined);
      assert.equal(e.button().props.disabled, false);
      e.fail(undefined);
      e.button().props.onPress();
      await e.h.settle();
      assert.equal(e.calls.length, 2);
      assert.equal(
        e.calls[1]!.options.body.email,
        restore ? "before@example.test" : "after@example.test",
      );
      assert.match(e.feedback(), /Check your inbox/);
    });

test("changing the recipient clears completed feedback without restoring it on a change back", async (t) => {
  const e = setup("before@example.test");
  t.after(e.h.unmount);
  e.button().props.onPress();
  await e.h.settle();
  assert.match(e.feedback(), /Check your inbox/);
  e.setEmail("after@example.test");
  assert.equal(e.feedback(), undefined);
  e.setEmail("before@example.test");
  assert.equal(e.feedback(), undefined);
});


for (const settings of [false, true])
  test(`changing the recipient aborts pending recovery and immediately permits another request (settings: ${settings})`, async (t) => {
    const e = setup("before@example.test", settings);
    t.after(e.h.unmount);
    const old = deferred<void>();
    const next = deferred<void>();
    e.hold(old.promise);
    e.button().props.onPress();
    await e.h.settle();
    e.setEmail("after@example.test");
    assert.equal(e.calls[0]!.options.signal.aborted, true);
    assert.equal(e.button().props.disabled, false);
    e.hold(next.promise);
    e.button().props.onPress();
    e.button().props.onPress();
    await e.h.settle();
    assert.equal(e.calls.length, 2);
    assert.equal(e.calls[1]!.options.body.email, "after@example.test");
    old.resolve();
    await e.h.settle();
    assert.equal(e.feedback(), undefined);
    assert.equal(e.button().props.disabled, true, "the old finally cannot clear the new request");
    e.button().props.onPress();
    assert.equal(e.calls.length, 2);
    next.resolve();
    await e.h.settle();
    assert.equal(e.button().props.disabled, false);
    assert.match(e.feedback(), /Check your inbox/);
  });
