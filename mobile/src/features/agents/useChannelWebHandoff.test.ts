import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import { agentSchema } from "./agentContracts";
import type * as ChannelWeb from "./useChannelWebHandoff";

const connectionId = "22222222-2222-4222-8222-222222222222";

function setup() {
  const opened: string[] = [];
  const alerts: string[] = [];
  const refreshed: Array<Array<string | number>> = [];
  const browser = deferred<{ type: string }>();
  let listener: (state: string) => void = () => {};
  let epoch = 7;
  const appState = {
    currentState: "active",
    addEventListener(_event: string, onChange: typeof listener) {
      listener = onChange;
      return {
        remove() {
          listener = () => {};
        },
      };
    },
  };
  const harness = hookHarness<
    ReturnType<typeof ChannelWeb.useChannelWebHandoff>
  >(
    {
      "react-native": {
        AppState: appState,
        Alert: { alert: (title: string) => alerts.push(title) },
      },
      "expo-web-browser": {
        WebBrowserResultType: { OPENED: "opened" },
        openBrowserAsync: (href: string) => {
          opened.push(href);
          return browser.promise;
        },
      },
      "@tanstack/react-query": {
        useQueryClient: () => client,
      },
      "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
      "../../lib/domains": {
        getFrontendUrl: () => "https://nyx.example/dashboard",
      },
    },
    { URL },
  );
  const client = {
    invalidateQueries: ({ queryKey }: { queryKey: Array<string | number> }) => {
      refreshed.push(Array.from(queryKey));
    },
  };
  const module = harness.load(
    fileURLToPath(new URL("./useChannelWebHandoff.ts", import.meta.url)),
  ) as typeof ChannelWeb;
  harness.mount(module.useChannelWebHandoff);
  return {
    ...module,
    ...harness,
    opened,
    alerts,
    refreshed,
    browser,
    switchAccount: () => epoch++,
    moveTo(state: string) {
      appState.currentState = state;
      listener(state);
    },
  };
}

test("iOS cancellation refreshes the original agent and its chat list once", async () => {
  const handoff = setup();
  const opening = handoff
    .flush()
    .openChannels({ agentId: "first", connectionId });
  await handoff.flush().openChannels({ agentId: "other" });
  assert.deepEqual(handoff.opened, [
    `https://nyx.example/assistant?agent=first&details=channels&connection=${connectionId}`,
  ]);
  assert.deepEqual(handoff.refreshed, []);
  handoff.browser.resolve({ type: "cancel" });
  await opening;
  handoff.moveTo("active");
  assert.deepEqual(handoff.refreshed, [
    ["workspace", "agents"],
    ["workspace", "drawer-chats", 7, "first"],
  ]);
  assert.equal(handoff.flush().opening, false);
  assert.deepEqual(handoff.alerts, []);
});

test("Android launches the global channel settings and refreshes on return", async () => {
  const handoff = setup();
  const opening = handoff.flush().openChannels();
  handoff.browser.resolve({ type: "opened" });
  await opening;
  assert.deepEqual(handoff.opened, [
    "https://nyx.example/assistant?panel=nyxbot&panelTab=channels",
  ]);
  assert.deepEqual(handoff.refreshed, []);
  handoff.moveTo("background");
  handoff.moveTo("active");
  assert.deepEqual(handoff.refreshed, [
    ["workspace", "agents"],
    ["workspace", "drawer-chats", 7],
  ]);
});

test("a browser result arriving after the app returns still refreshes", async () => {
  const handoff = setup();
  const opening = handoff.flush().openChannels();
  handoff.moveTo("background");
  handoff.moveTo("active");
  assert.equal(handoff.refreshed.length, 0);
  handoff.browser.resolve({ type: "opened" });
  await opening;
  assert.equal(handoff.refreshed.length, 2);
});

test("an obsolete account's dismissal leaves the current account's caches alone", async () => {
  const handoff = setup();
  const opening = handoff.flush().openChannels({ agentId: "first" });
  handoff.switchAccount();
  handoff.browser.resolve({ type: "dismiss" });
  await opening;
  assert.deepEqual(handoff.refreshed, []);
  assert.equal(handoff.flush().opening, false);
});

test("browser launch failure releases the handoff and offers a retry", async () => {
  const handoff = setup();
  const opening = handoff.flush().openChannels({ agentId: "first" });
  handoff.browser.reject(new Error("Unavailable"));
  await opening;
  assert.deepEqual(handoff.alerts, [
    "Could not open channel management. Try again.",
  ]);
  assert.deepEqual(handoff.refreshed, []);
  assert.equal(handoff.flush().opening, false);
});

test("only server-authorized personal maintainers and organization admins get the agent action", () => {
  const { canManageAgentChannels } = setup();
  const personal = agentSchema.parse({
    id: "agent",
    name: "helper",
    description: "",
    kind: "specialist",
    status: "idle",
    owner_kind: "person",
    can_maintain: true,
  });
  const org = { ...personal, owner_kind: "org" as const };
  assert.equal(canManageAgentChannels(personal), true);
  assert.equal(canManageAgentChannels({ ...org, org_role: "admin" }), true);
  assert.equal(canManageAgentChannels({ ...org, org_role: "member" }), false);
  assert.equal(canManageAgentChannels({ ...org, org_role: "viewer" }), false);
  assert.equal(
    canManageAgentChannels({ ...personal, share_role: "manager" }),
    false,
  );
  assert.equal(
    canManageAgentChannels({ ...personal, can_maintain: false }),
    false,
  );
  assert.equal(
    canManageAgentChannels({ ...personal, status: "destroyed" }),
    false,
  );
});
