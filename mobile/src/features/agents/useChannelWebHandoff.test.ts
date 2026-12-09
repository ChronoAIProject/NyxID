import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import { agentSchema } from "./agentContracts";
import { orgGuestSettingsSchema } from "./orgGuestContracts";
import type * as ChannelWeb from "./useChannelWebHandoff";

const connectionId = "22222222-2222-4222-8222-222222222222";

function setup() {
  const opened: string[] = [];
  const alerts: string[] = [];
  const refreshed: unknown[][] = [];
  const browser = deferred<{ type: string }>();
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  const invalidate = client.invalidateQueries.bind(client);
  client.invalidateQueries = (filters, options) => {
    if (filters?.queryKey) refreshed.push(Array.from(filters.queryKey));
    return invalidate(filters, options);
  };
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
    client,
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
    ["workspace", "collaboration", 7, "org-guest-settings"],
  ]);
  assert.equal(handoff.flush().opening, false);
  assert.deepEqual(handoff.alerts, []);
});

test("iOS browser dismissal refreshes an open organization guest policy and revision without an AppState transition", async (t) => {
  const handoff = setup();
  const key = [
    "workspace",
    "collaboration",
    7,
    "org-guest-settings",
    connectionId,
  ];
  const otherAccountKey = [
    "workspace",
    "collaboration",
    8,
    "org-guest-settings",
    connectionId,
  ];
  const unrelatedKey = ["workspace", "collaboration", 7, "identity"];
  const previous = orgGuestSettingsSchema.parse({
    channel_id: connectionId,
    org_id: "office",
    can_manage: true,
    guest_enabled: false,
    guest_revision: "before-web-edit",
    grants_ready: true,
    guest_policy_mode: "grants",
  });
  const saved = {
    ...previous,
    guest_enabled: true,
    guest_revision: "after-web-edit",
    effective_guest_services: [
      {
        id: "calendar",
        label: "Calendar",
        access: "read" as const,
        limited_operations: false,
      },
    ],
  };
  handoff.client.setQueryData(key, previous);
  handoff.client.setQueryData(otherAccountKey, previous);
  handoff.client.setQueryData(unrelatedKey, { user_id: "current" });
  let reads = 0;
  const observer = new QueryObserver(handoff.client, {
    queryKey: key,
    queryFn: async () => {
      reads++;
      return saved;
    },
  });
  const unsubscribe = observer.subscribe(() => {});
  t.after(() => {
    unsubscribe();
    handoff.client.clear();
  });
  assert.equal(
    observer.getCurrentResult().data?.guest_revision,
    previous.guest_revision,
  );
  const opening = handoff
    .flush()
    .openChannels({ agentId: "first", connectionId });
  handoff.browser.resolve({ type: "dismiss" });
  await opening;
  await new Promise<void>((resolve) => setImmediate(resolve));

  assert.equal(reads, 1);
  assert.deepEqual(observer.getCurrentResult().data, saved);
  assert.equal(
    handoff.client.getQueryState(otherAccountKey)?.isInvalidated,
    false,
  );
  assert.equal(
    handoff.client.getQueryState(unrelatedKey)?.isInvalidated,
    false,
  );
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
    ["workspace", "collaboration", 7, "org-guest-settings"],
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
  assert.equal(handoff.refreshed.length, 3);
});

test("an obsolete account's dismissal leaves the current account's caches alone", async () => {
  const handoff = setup();
  const previousKey = [
    "workspace",
    "collaboration",
    7,
    "org-guest-settings",
    connectionId,
  ];
  const newKey = [
    "workspace",
    "collaboration",
    8,
    "org-guest-settings",
    connectionId,
  ];
  handoff.client.setQueryData(previousKey, { guest_revision: "previous" });
  handoff.client.setQueryData(newKey, { guest_revision: "current" });
  const opening = handoff.flush().openChannels({ agentId: "first" });
  handoff.switchAccount();
  handoff.browser.resolve({ type: "dismiss" });
  await opening;
  assert.deepEqual(handoff.refreshed, []);
  assert.equal(handoff.client.getQueryState(previousKey)?.isInvalidated, false);
  assert.equal(handoff.client.getQueryState(newKey)?.isInvalidated, false);
  handoff.client.clear();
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
