import assert from "node:assert/strict";
import test from "node:test";
import { URL, fileURLToPath } from "node:url";
import * as core from "@react-navigation/core";
import {
  hookHarness,
  deferred,
} from "../features/assistant/assistantHookTestHarness";
import * as destination from "../lib/notifications/notificationDestination";
import * as hierarchy from "./navigationHierarchy";
import * as canonical from "./workspaceCanonicalLinks";
import * as config from "./navigationLinking";
import { fixture } from "./workspaceNavigationTestHarness";
import * as authEpoch from "../lib/auth/authEpoch";
import * as authAccount from "../lib/auth/authAccount";
import { setPushDeliverySuppressed } from "../lib/notifications/pushDeliveryState";

import { createNotificationPushController } from "../lib/notifications/notificationPushController";

const C = `nyxa-${"a".repeat(32)}`;
const G = `nyxg-${"b".repeat(32)}`;

type Hook = ReturnType<
  typeof import("./useNotificationNavigation").useNotificationNavigation
>;
function response(
  data: unknown,
  identifier = "one",
  trigger: unknown = null,
): any {
  return {
    actionIdentifier: "default",
    notification: { request: { identifier, content: { data }, trigger } },
  };
}
function setup(initialAccount: string | null = null) {
  let ready = false;
  let accountId = initialAccount;
  authAccount.setAuthAccountId(initialAccount);
  const credentials = new Map<string, string>();
  const token = (sub: string, revision = 0) =>
    `e30.${Buffer.from(JSON.stringify({ sub, revision })).toString("base64url")}.sig`;
  const telemetry: any[] = [];
  const browsers: string[] = [];
  let state: any = { ...fixture(), routes: [{ name: "Auth" }] };
  const guards = { current: new Set<symbol>() };
  const actions: any[] = [];
  const cached = deferred<any>();
  let initialUrl: string | null = null;
  let directLink: ((event: { url: string }) => void) | undefined;
  let tap!: (response: any) => void;
  let unsubscribed = false;
  let cleared = 0;
  const h = hookHarness<Hook>({
    "@react-navigation/native": core,
    "expo-notifications": {
      getLastNotificationResponseAsync: () => cached.promise,
      clearLastNotificationResponseAsync: async () => {
        cleared++;
      },
      addNotificationResponseReceivedListener: (cb: typeof tap) => {
        tap = cb;
        return {
          remove: () => {
            unsubscribed = true;
          },
        };
      },
    },
    "react-native": {
      Linking: {
        getInitialURL: async () => initialUrl,
        addEventListener: (_: string, listener: typeof directLink) => {
          directLink = listener;
          return {
            remove: () => {
              directLink = undefined;
            },
          };
        },
      },
    },
    "../features/services/serviceOAuthStore": { recordServiceOAuthReturn: () => {} },
    "expo-web-browser": { openBrowserAsync: async (url: string) => { browsers.push(url); return { type: "dismiss" }; } },
    "../lib/env": {
      getFrontendUrl: () => "https://nyx.example",
      NYXID_APP_SCHEME: "nyxid",
      NYXID_TRUSTED_FRONTEND_URLS: ["https://nyx.example"],
      NYXID_TRUSTED_API_BASE_URLS: ["https://api.nyx.example/api/v1"],
      NYXID_UNIVERSAL_LINK_HOST: "nyx.onelink.me",
      IS_DEV_BUILD: false,
    },
    "../lib/linkingPrefixes": {
      buildLinkingPrefixes: () => ["nyxid://", "https://nyx.example"],
    },
    "../lib/telemetry": {
      capture: async (event: any) => {
        telemetry.push(event);
      },
    },
    "./authEpoch": authEpoch,
    "./authAccount": authAccount,
    "expo-secure-store": {
      getItemAsync: async (key: string) => credentials.get(key) ?? null,
      setItemAsync: async (key: string, value: string) => {
        credentials.set(key, value);
      },
      deleteItemAsync: async (key: string) => {
        credentials.delete(key);
      },
    },
    "../analyticsConsentState": {
      analyticsConsentState: { bindAccount: () => {} },
    },
    "../lib/auth/authAccount": authAccount,
    "../lib/notifications/notificationDestination": destination,
    "./navigationHierarchy": hierarchy,
    "./navigationLinking": config,
    "./workspaceCanonicalLinks": canonical,
  });
  const sessions = h.load(
    fileURLToPath(new URL("../lib/auth/sessionStore.ts", import.meta.url)),
  ) as typeof import("../lib/auth/sessionStore");
  const linking = h.load(
    fileURLToPath(new URL("./linking.ts", import.meta.url)),
  ) as any;
  h.mock("./linking", linking);
  const hook = h.load(
    fileURLToPath(new URL("./useNotificationNavigation.ts", import.meta.url)),
  ).useNotificationNavigation as any;
  const reads: { ids: string[]; dispatches: number; account: string | null }[] = [];
  const invalidations: unknown[] = [];
  let failRead = false;
  const controller = createNotificationPushController({
    api: { markRead: async (scope) => {
      assert.ok("ids" in scope);
      reads.push({ ids: [...scope.ids], dispatches: actions.length, account: authAccount.getAuthAccountId() });
      if (failRead) throw new Error("offline");
    } },
    queryClient: { invalidateQueries: async (filters) => { invalidations.push(filters); } },
    isForeground: () => true,
    isOnline: () => true,
  });
  const navigation = {
    isReady: () => ready,
    getRootState: () => state,
    dispatch: (action: any) => actions.push(action),
  };
  h.mount(() => hook(navigation, guards, controller.navigated));
  return {
    h,
    guards,
    actions,
    reads,
    invalidations,
    failRead: () => { failRead = true; },
    telemetry,
    browsers,
    cached,
    linking,
    directLink: (url: string) => {
      assert.ok(directLink, "the real appLinking subscription must be mounted");
      directLink({ url });
    },
    setInitialUrl: (url: string) => {
      initialUrl = url;
    },
    tap: (r: any) => tap(r),
    cleared: () => cleared,
    unsubscribed: () => unsubscribed,
    clearCredentials: sessions.clearStoredAuthSession,
    signIn: async (nextAccount = "account-a") => {
      // AuthSessionContext advances before persistence; sessionStore advances
      // again. Exercise that real module instead of a separate test counter.
      authEpoch.advanceAuthEpoch();
      if (authAccount.getAuthAccountId() !== nextAccount)
        authAccount.setAuthAccountId(null);
      await sessions.persistAuthSession({
        accessToken: token(nextAccount),
        refreshToken: "refresh",
      });
      accountId = nextAccount;
      authAccount.setAuthAccountId(nextAccount);
      ready = true;
      state = fixture();
      h.render();
      h.value().flush();
    },
    signOut: async () => {
      authEpoch.advanceAuthEpoch();
      accountId = null;
      authAccount.setAuthAccountId(null);
      h.render();
      await sessions.clearStoredAuthSession();
      state = { ...fixture(), routes: [{ name: "Auth" }] };
      h.value().flush();
    },
    refresh: async () => {
      const session = await sessions.loadStoredAuthSession();
      assert.ok(session && accountId);
      assert.equal(
        await sessions.commitRefreshedAuthSession(session, {
          ...session,
          accessToken: token(accountId, 1),
        }),
        true,
      );
      h.render();
    },
  };
}
test("cold notification waits through sign-in and navigation readiness and is delivered once", async () => {
  const f = setup();
  f.cached.resolve(response({ conversation_id: "thread" }));
  await f.h.settle();
  assert.equal(f.actions.length, 0);
  const beforeSignIn = authEpoch.getAuthEpoch();
  await f.signIn();
  assert.equal(authEpoch.getAuthEpoch(), beforeSignIn + 2);
  assert.equal(f.actions.length, 1);
  assert.match(JSON.stringify(f.actions[0]), /thread/);
  f.tap(response({ conversation_id: "thread" }));
  assert.equal(f.actions.length, 1);
  assert.equal(f.cleared(), 1);
  assert.deepEqual(JSON.parse(JSON.stringify(f.telemetry)), [
    { name: "mobile.deep_link_opened", props: { link_type: "other" } },
  ]);
  f.h.unmount();
  assert.equal(f.unsubscribed(), true);
});

test("a cold workspace ask waits for the account and opens only the exact frontend answer page", async () => {
  const f = setup();
  const suffix = "0".repeat(25) + "1";
  const href = `https://nyx.example/assistant/workspaces?workspace=wsp_${suffix}&item=wrk_${suffix}&ask=ask_${suffix}`;
  f.cached.resolve(response({ type: "needs_decision", notification_id: "n1", deeplink: href + "&token=drop" }));
  await f.h.settle();
  assert.equal(f.browsers.length, 0);
  await f.signIn();
  await f.h.settle();
  assert.deepEqual(f.browsers, [href]);
  assert.equal(f.actions.length, 0);
  assert.equal(f.reads[0]?.ids[0], "n1");
  f.h.unmount();
});

test("cold automation failure and warm completion open different runs of one trigger", async () => {
  const f = setup();
  const trigger_id = "12345678-1234-4123-8123-123456789abc";
  const first = "22345678-1234-4123-8123-123456789abc";
  const second = "32345678-1234-4123-8123-123456789abc";
  f.cached.resolve(response({
    type: "automation_problem", trigger_id, run_id: first, notification_id: "failed",
    deeplink: "https://nyx.example/assistant/automations",
  }));
  await f.h.settle();
  await f.signIn();
  f.tap(response({
    type: "automation_result", trigger_id, run_id: second, conversation_id: C,
  }, "next"));
  await f.h.settle();
  assert.equal(f.actions.length, 2);
  for (const [index, run] of [first, second].entries()) {
    const action = JSON.stringify(f.actions[index]);
    assert.match(action, /AutomationRunDetail/);
    assert.ok(action.includes(trigger_id) && action.includes(run));
  }
  assert.deepEqual(f.reads, [{ ids: ["failed"], dispatches: 1, account: "account-a" }]);
  f.h.unmount();
});

test("a suppressed cold-start tap is cleared without navigation", async () => {
  setPushDeliverySuppressed(true);
  const f = setup();
  f.tap(response({ conversation_id: "stale-while-unbound" }));
  await f.h.settle();
  assert.equal(f.actions.length, 0);
  assert.equal(f.cleared(), 1);
  f.h.unmount();
  setPushDeliverySuppressed(false);
});

test("notification taps resume after pending delivery is resolved", async () => {
  const f = setup();
  await f.signIn();
  setPushDeliverySuppressed(true);
  f.tap(response({ conversation_id: "suppressed-thread" }));
  await f.h.settle();
  assert.equal(f.actions.length, 0);
  setPushDeliverySuppressed(false);
  f.tap(response({ conversation_id: "resumed-thread" }));
  assert.equal(f.actions.length, 1);
  assert.match(JSON.stringify(f.actions[0]), /resumed-thread/);
  f.h.unmount();
});
test("warm tap and foreground Open share guards; newest destination replaces an older approval", async () => {
  const f = setup();
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.tap(response({ type: "approval_request", request_id: "approval" }));
  f.h.value().open(`https://nyx.example/assistant?c=${G}`);
  assert.equal(f.actions.length, 0);
  f.guards.current.delete(guard);
  f.h.value().flush();
  assert.equal(f.actions.length, 1);
  assert.match(JSON.stringify(f.actions[0]), /GroupChat/);
  assert.doesNotMatch(JSON.stringify(f.actions[0]), /approval/);
  // A late asynchronous cold read cannot replace a newer warm tap.
  f.cached.resolve(response({ conversation_id: "stale" }, "stale"));
  await f.h.settle();
  assert.equal(f.actions.length, 1);
  f.tap(response({ type: "approval_request", request_id: "review" }, "review"));
  assert.equal(f.actions.length, 2);
  assert.match(JSON.stringify(f.actions[1]), /review/);
  f.h.unmount();
});

for (const url of [
  `nyxid://assistant?c=${C}`,
  `https://nyx.example/assistant?c=${C}`,
]) {
  test(`a direct link supersedes a guarded notification: ${url}`, async () => {
    const f = setup();
    await f.signIn();
    const guard = Symbol();
    f.guards.current.add(guard);
    f.tap(response({ conversation_id: "older-notification-thread" }));
    const directUrls: string[] = [];
    const unsubscribe = f.linking.appLinking.subscribe((next: string) =>
      directUrls.push(next),
    );
    f.directLink(url);
    assert.deepEqual(directUrls, [url]);
    f.guards.current.delete(guard);
    f.h.value().flush();
    assert.equal(
      f.actions.length,
      0,
      "the old notification must not override the direct route",
    );
    f.tap(response({ conversation_id: "newest-notification-thread" }, "newest"));
    assert.equal(f.actions.length, 1);
    assert.match(JSON.stringify(f.actions[0]), /newest-notification-thread/);
    unsubscribe();
    f.h.unmount();
  });
}

test("a direct link fences a late cached notification response", async () => {
  const f = setup();
  await f.signIn();
  const unsubscribe = f.linking.appLinking.subscribe(() => {});
  f.directLink("nyxid://challenge/newer-direct-approval");
  f.cached.resolve(response({ conversation_id: "stale-cold-thread" }));
  await f.h.settle();
  f.h.value().flush();
  assert.equal(f.actions.length, 0);
  unsubscribe();
  f.h.unmount();
});

test("an initial direct link supersedes a notification waiting for navigation", async () => {
  const f = setup();
  f.cached.resolve(response({ conversation_id: "older-cold-thread" }));
  await f.h.settle();
  f.setInitialUrl("nyxid://challenge/initial-direct-approval");
  assert.equal(
    await f.linking.appLinking.getInitialURL(),
    "nyxid://activity?challengeId=initial-direct-approval",
  );
  await f.signIn();
  assert.equal(f.actions.length, 0);
  f.h.unmount();
});

for (const url of [
  "https://untrusted.example/assistant?c=ignored",
  "nyxid://unsupported-route",
  "https://nyx.example/unsupported-route",
  "nyxid://keys",
]) {
  test(`an unsupported direct URL keeps a guarded notification: ${url}`, async () => {
    const f = setup();
    await f.signIn();
    const guard = Symbol();
    f.guards.current.add(guard);
    f.tap(response({ conversation_id: "trusted-notification-thread" }));
    const unsubscribe = f.linking.appLinking.subscribe(() => {});
    f.directLink(url);
    f.guards.current.delete(guard);
    f.h.value().flush();
    assert.equal(f.actions.length, 1);
    assert.match(JSON.stringify(f.actions[0]), /trusted-notification-thread/);
    unsubscribe();
    f.h.unmount();
  });
}
test("actual response extraction covers APNs trigger payload and FCM remote message data", () => {
  const f = setup();
  for (const trigger of [
    { type: "push", payload: { data: { group_id: "crew" } } },
    { type: "push", remoteMessage: { data: { group_id: "crew" } } },
  ]) {
    assert.equal(
      f.linking.extractUrlFromNotificationResponse(
        response({}, "push", trigger),
      ),
      "nyxid://groups/crew",
    );
  }
  f.h.unmount();
});

test("a foreground Open fences a late cached cold response while navigation is guarded", async () => {
  const f = setup();
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.h.value().open(`https://nyx.example/assistant?c=${C}`);
  f.cached.resolve(response({ conversation_id: "stale-cold-thread" }));
  await f.h.settle();
  assert.equal(f.actions.length, 0);
  f.guards.current.delete(guard);
  f.h.value().flush();
  assert.equal(f.actions.length, 1);
  assert.ok(JSON.stringify(f.actions[0]).includes(C));
  assert.doesNotMatch(JSON.stringify(f.actions[0]), /stale-cold-thread/);
  f.h.unmount();
});

test("warm and toast taps report only link_type once and stale cold reads do not report", async () => {
  const f = setup();
  await f.signIn();
  f.tap(response({ type: "approval_request", request_id: "secret-id" }));
  f.tap(response({ type: "approval_request", request_id: "secret-id" }));
  f.h.value().open("https://nyx.example/assistant?c=secret-thread");
  f.cached.resolve(response({ conversation_id: "stale" }, "cold"));
  await f.h.settle();
  assert.deepEqual(JSON.parse(JSON.stringify(f.telemetry)), [
    { name: "mobile.deep_link_opened", props: { link_type: "challenge" } },
    { name: "mobile.deep_link_opened", props: { link_type: "other" } },
  ]);
  f.h.unmount();
});
for (const delayed of [false, true]) {
  test(`${delayed ? "delayed cold read" : "pending tap"} accepted signed out survives the next sign-in's real epoch advances`, async () => {
    const f = setup();
    if (!delayed) {
      f.cached.resolve(response({ conversation_id: "signed-out-thread" }));
      await f.h.settle();
    }
    const before = authEpoch.getAuthEpoch();
    await f.signIn();
    assert.equal(authEpoch.getAuthEpoch(), before + 2);
    if (delayed) {
      f.cached.resolve(response({ conversation_id: "signed-out-thread" }));
      await f.h.settle();
    }
    assert.equal(f.actions.length, 1);
    assert.match(JSON.stringify(f.actions[0]), /signed-out-thread/);
    f.h.unmount();
  });
  for (const transition of [
    "sign-out",
    "account-switch",
    "sign-out-and-back",
  ]) {
    test(`${delayed ? "delayed cold read" : "pending tap"} bound to A is dropped on ${transition}`, async () => {
      const f = setup("account-a");
      await f.signIn();
      const guard = Symbol();
      f.guards.current.add(guard);
      if (!delayed) f.tap(response({ conversation_id: "private-a-thread", type: "chat_update", notification_id: "private-row" }));
      if (transition !== "account-switch") await f.signOut();
      if (transition !== "sign-out")
        await f.signIn(
          transition === "account-switch" ? "account-b" : "account-a",
        );
      if (delayed) {
        f.cached.resolve(response({ conversation_id: "private-a-thread", type: "chat_update", notification_id: "private-row" }));
        await f.h.settle();
        assert.equal(f.telemetry.length, 0);
        assert.equal(
          f.cleared(),
          1,
          "a discarded cold response cannot replay after a restart",
        );
      }
      f.guards.current.delete(guard);
      f.h.value().flush();
      assert.equal(f.actions.length, 0);
      assert.equal(f.reads.length, 0);
      f.h.unmount();
    });
  }
  test(`${delayed ? "delayed cold read" : "pending tap"} survives a real same-account token refresh`, async () => {
    const f = setup("account-a");
    await f.signIn();
    const guard = Symbol();
    f.guards.current.add(guard);
    if (!delayed) f.tap(response({ conversation_id: "refresh-thread" }));
    const before = authEpoch.getAuthEpoch();
    await f.refresh();
    assert.equal(authEpoch.getAuthEpoch(), before);
    if (delayed) {
      f.cached.resolve(response({ conversation_id: "refresh-thread" }));
      await f.h.settle();
    }
    f.guards.current.delete(guard);
    f.h.value().flush();
    assert.equal(f.actions.length, 1);
    assert.match(JSON.stringify(f.actions[0]), /refresh-thread/);
    f.h.unmount();
  });
}
test("an anonymous delayed cold read binds to the first sign-in, not a later account", async () => {
  const f = setup();
  await f.signIn();
  await f.signIn("account-b");
  f.cached.resolve(response({ conversation_id: "first-account-thread" }));
  await f.h.settle();
  assert.equal(f.actions.length, 0);
  assert.equal(f.telemetry.length, 0);
  assert.equal(f.cleared(), 1);
  f.h.unmount();
});
test("sign-out and same-account admission invalidate a tap even without a React render between them", async () => {
  const f = setup("account-a");
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.tap(response({ conversation_id: "old-session-thread" }));
  authEpoch.advanceAuthEpoch();
  authAccount.setAuthAccountId(null);
  authEpoch.advanceAuthEpoch();
  authAccount.setAuthAccountId("account-a");
  f.guards.current.delete(guard);
  f.h.value().flush();
  assert.equal(f.actions.length, 0);
  f.h.unmount();
});
test("HTTP credential invalidation drops account-bound taps without waiting for auth UI", async () => {
  const f = setup("account-a");
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.tap(response({ conversation_id: "invalidated-thread" }));
  const before = authEpoch.getAuthEpoch();
  await f.clearCredentials();
  assert.equal(authEpoch.getAuthEpoch(), before + 1);
  assert.equal(authAccount.getAuthAccountId(), null);
  await f.signIn();
  f.guards.current.delete(guard);
  f.h.value().flush();
  assert.equal(f.actions.length, 0);
  f.h.unmount();
});
test("unrecognized destinations and empty payload taps fall back to native Activity", async () => {
  const f = setup();
  await f.signIn();
  f.h.value().open("https://nyx.example/no-native-route");
  f.tap(response({}));
  assert.equal(f.actions.length, 2);
  assert.ok(
    f.actions.every((action) => /Activity/.test(JSON.stringify(action))),
  );
  f.h.value().flush();
  assert.equal(f.actions.length, 2);
  f.h.unmount();
});

for (const cold of [false, true]) {
  for (const known of [false, true]) {
    test(`${cold ? "cold" : "warm"} malformed-relative notification uses ${known ? "known type" : "Activity"} fallback`, async () => {
      const f = setup();
      const tap = response({ type: known ? "channel_bot_failed" : "unknown", url: "//[" });
      if (cold) f.cached.resolve(tap);
      else { f.cached.resolve(null); f.tap(tap); }
      await f.h.settle();
      await f.signIn();
      assert.equal(f.actions.length, 1);
      assert.match(JSON.stringify(f.actions[0]), known ? /Plugins/ : /Activity/);
      f.h.unmount();
    });
  }
}

for (const cold of [false, true]) {
  test(`NyxBot ${cold ? "cold" : "warm"} tap waits for auth and guards, then dispatches before marking read once`, async () => {
    const f = setup();
    const guard = Symbol();
    f.guards.current.add(guard);
    const push = response({ type: "needs_decision", notification_id: "row-1", deeplink: `https://nyx.example/assistant?c=${C}&card=decision-1` });
    if (cold) { f.cached.resolve(push); await f.h.settle(); }
    else f.tap(push);
    assert.equal(f.reads.length, 0);
    await f.signIn();
    assert.equal(f.actions.length, 0);
    assert.equal(f.reads.length, 0);
    f.guards.current.delete(guard);
    f.h.value().flush();
    assert.equal(f.actions.length, 1);
    assert.ok(JSON.stringify(f.actions[0]).includes(C));
    assert.match(JSON.stringify(f.actions[0]), /decision-1/);
    assert.deepEqual(f.reads, [{ ids: ["row-1"], dispatches: 1, account: "account-a" }]);
    await f.h.settle();
    assert.equal(f.invalidations.length, 1);
    f.tap(push);
    f.h.value().flush();
    assert.equal(f.reads.length, 1);
    f.h.unmount();
  });
}
test("NyxBot taps share latest-intent ownership with approval, toast and direct links", async () => {
  const f = setup();
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.tap(response({ type: "chat_update", notification_id: "old", deeplink: `nyxid://assistant?c=${C}` }));
  f.tap(response({ request_id: "new-approval", type: "approval_request" }, "approval"));
  f.guards.current.delete(guard); f.h.value().flush();
  assert.match(JSON.stringify(f.actions[0]), /new-approval/);
  assert.equal(f.reads.length, 0);
  f.guards.current.add(guard);
  f.tap(response({ type: "chat_update", notification_id: "old-2", deeplink: `nyxid://assistant?c=${C}` }, "old-2"));
  f.h.value().open(`https://nyx.example/assistant?c=${G}`, "toast-row");
  f.guards.current.delete(guard); f.h.value().flush();
  assert.match(JSON.stringify(f.actions[1]), /GroupChat/);
  assert.deepEqual(f.reads.map(x => x.ids), [["toast-row"]]);
  f.guards.current.add(guard);
  f.h.value().open(`nyxid://assistant?c=${C}`, "superseded-by-direct");
  const unsubscribe = f.linking.appLinking.subscribe(() => {});
  f.directLink(`nyxid://assistant?c=${C}`);
  f.guards.current.delete(guard); f.h.value().flush();
  assert.equal(f.actions.length, 2);
  assert.equal(f.reads.length, 1);
  unsubscribe(); f.h.unmount();
});
test("supported NyxBot destinations use canonical agent, crew, automation and card stacks even if read fails", async () => {
  const f = setup(); await f.signIn(); f.failRead();
  for (const [index, [query, expected]] of [
    [`assistant?agent=agent-two&details=channels`, "AgentDetail"],
    [`assistant?c=${G}`, "GroupChat"],
    ["assistant/automations?agent=agent-two", "Automations"],
    [`assistant?c=${C}&card=card-7`, "card-7"],
  ].entries()) {
    f.h.value().open(`https://nyx.example/${query}`, `row-${index}`);
    assert.ok(JSON.stringify(f.actions[index]).includes(expected!));
    assert.equal(f.reads[index]!.dispatches, index + 1);
    await f.h.settle();
    assert.equal(f.invalidations.length, index + 1);
  }
  f.h.unmount();
});
test("foreign/malformed links and fallback Activity never mark a NyxBot row read", async () => {
  const f = setup(); await f.signIn();
  for (const url of ["https://evil.example/assistant", "not a url", `nyxid://assistant?c=${C}#fragment`, "nyxid://unsupported-route"]) {
    f.h.value().open(url, "unopened-row");
  }
  assert.equal(f.actions.length, 1);
  assert.match(JSON.stringify(f.actions[0]), /Activity/);
  assert.equal(f.reads.length, 0);
  f.tap(response({ type: "chat_update", notification_id: "foreign-row", deeplink: "https://evil.example/assistant" }));
  assert.equal(f.actions.length, 2);
  assert.match(JSON.stringify(f.actions[1]), /Activity/);
  assert.equal(f.reads.length, 0, "an extracted Activity fallback is not the row's destination");
  f.h.unmount();
});
for (const trigger of [
  { type: "push", payload: { type: "chat_update", notification_id: "apns-row", deeplink: `nyxid://assistant?c=${C}` } },
  { type: "push", remoteMessage: { data: { type: "chat_update", notification_id: "fcm-row", deeplink: `nyxid://assistant?c=${C}` } } },
]) {
  test("wrapped native push keeps its notification ID through the shared router", async () => {
    const f = setup(); await f.signIn(); f.tap(response({}, "wrapped", trigger));
    assert.equal(f.actions.length, 1);
    assert.equal(f.reads.length, 1);
    assert.equal(f.reads[0]!.dispatches, 1);
    assert.ok(["apns-row", "fcm-row"].includes(f.reads[0]!.ids[0]!));
    f.h.unmount();
  });
}


test("service OAuth returns never navigate or supersede a queued notification, warm or cold", async () => {
  const f = setup();
  await f.signIn();
  const guard = Symbol();
  f.guards.current.add(guard);
  f.tap(response({ conversation_id: "queued-thread" }));
  const beforeTelemetry = [...f.telemetry];
  const routed: string[] = [];
  let direct = 0;
  const stop = f.linking.subscribeDirectLinkOpened(() => direct++);
  const unsubscribe = f.linking.appLinking.subscribe((url: string) => routed.push(url));
  f.directLink("nyxid://services/oauth-return?status=success");
  f.setInitialUrl("nyxid://services/oauth-return?status=error&code=access_denied");
  assert.equal(await f.linking.appLinking.getInitialURL(), null);
  assert.deepEqual(routed, []);
  assert.equal(direct, 0);
  assert.deepEqual(f.telemetry, beforeTelemetry);
  f.guards.current.delete(guard);
  f.h.value().flush();
  assert.equal(f.actions.length, 1);
  assert.match(JSON.stringify(f.actions[0]), /queued-thread/);
  stop(); unsubscribe(); f.h.unmount();
});

test("unsupported first-party HTTPS pages open in-app warm and cold, deduplicate, and preserve native delivery", async () => {
  const f = setup();
  const routed: string[] = [];
  const unsubscribe = f.linking.appLinking.subscribe((url: string) => routed.push(url));
  f.setInitialUrl("https://api.nyx.example/developer/apps?tab=oauth");
  assert.equal(await f.linking.appLinking.getInitialURL(), null);
  f.directLink("https://api.nyx.example/developer/apps?tab=oauth");
  f.directLink("https://nyx.example/settings/advanced?tab=limits");
  assert.deepEqual(f.browsers, ["https://nyx.example/developer/apps?tab=oauth", "https://nyx.example/settings/advanced?tab=limits"]);
  assert.deepEqual(routed, []);
  for (const url of ["https://evil.example/developer/apps", "https://nyx.onelink.me/developer/apps"]) f.directLink(url);
  assert.equal(f.browsers.length, 2);
  f.directLink("https://nyx.example/services");
  assert.equal(routed.at(-1), "https://nyx.example/services");
  assert.equal(f.browsers.length, 2);
  unsubscribe(); f.h.unmount();
});
