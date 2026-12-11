import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { ApiError } from "../../lib/api/ApiError";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import * as contracts from "./billingContracts";
import * as credits from "./credits";
import { allowanceFixture, grantFixture, ORG_ADMIN, usageFixture, walletFixture } from "./billingFixtures";

type Element = { type: unknown; props: Record<string, any> };
type Query = { queryKey: unknown[]; enabled: boolean; queryFn: (context: { signal: AbortSignal }) => Promise<unknown> };
type State = { data?: unknown; isPending?: boolean; isError?: boolean; isFetching?: boolean; error?: unknown };
const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value));
function elements(root: Element): Element[] {
  return [root, ...[root.props.children].flat(Infinity).flatMap((child) => child && typeof child === "object" && "props" in child ? elements(child) : [])];
}
const text = (root: Element) => elements(root).flatMap((item) => [item.props.children, item.props.message, item.props.label].flat(Infinity)).filter((value) => typeof value === "string").join(" ");
const ready = (data: unknown) => ({ data: { kind: "ready", data } });

function setup({ params = {}, states = {}, accountId = null }: { params?: { period?: string; ownerId?: string }; states?: Record<string, State>; accountId?: string | null } = {}) {
  let online = true;
  let authenticated = true;
  let focused = true;
  let epoch = 4;
  let recheck = async () => true;
  const reads: Array<{ method: string; args: unknown[] }> = [];
  const refreshed: string[] = [];
  const cancelled: unknown[][] = [];
  const queries = new Map<string, Query>();
  const listeners = new Set<(state: string) => void>();
  const appState = { currentState: "active", addEventListener: (_event: string, listener: (state: string) => void) => {
    listeners.add(listener);
    return { remove: () => { listeners.delete(listener); } };
  } };
  const queryClient = { cancelQueries: async ({ queryKey }: { queryKey: unknown[] }) => { cancelled.push(plain(queryKey)); } };
  const defaults: Record<string, State> = {
    organizations: ready([]),
    readiness: ready({ status: "ready", reason: null, retryable: false, retryAfterSeconds: null }),
    wallet: ready(contracts.walletSchema.parse(walletFixture)),
    usage: ready(contracts.usageSchema.parse(usageFixture)),
    grants: ready(contracts.grantsSchema.parse({ grants: [grantFixture] })),
    allowances: ready(contracts.allowancesSchema.parse({ allowances: [allowanceFixture] })),
  };
  const jsx = (type: unknown, props: Record<string, any>) => ({ type, props });
  const mocks: Record<string, unknown> = {
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "react-native": { AppState: appState, View: "View", StyleSheet: { create: (styles: unknown) => styles } },
    "@react-navigation/native": { useIsFocused: () => focused },
    "@tanstack/react-query": {
      useQueryClient: () => queryClient,
      useQuery: (query: Query) => {
        const kind = String(query.queryKey[3] === "organization" ? query.queryKey[6] : query.queryKey[3]);
        queries.set(kind, query);
        const state = states[kind] ?? defaults[kind]!;
        return { dataUpdatedAt: 1, isPending: false, isFetching: false, isError: false, ...state, refetch: async () => { refreshed.push(kind); } };
      },
    },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(["ActionButton", "Card", "Label", "Notice", "WorkspacePage"].map((name) => [name, name])),
    "../../components/SegmentControl": { SegmentControl: "SegmentControl" },
    "../../components/settings/SettingsList": { SettingsPage: "SettingsPage", SettingsGroup: "SettingsGroup", SettingsRow: "SettingsRow", SettingsMenuRow: "SettingsMenuRow" },
    "../../hooks/useNetworkStatus": { useNetworkStatus: () => ({ isConnected: online, recheckConnection: () => recheck() }) },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
    "../../lib/auth/authAccount": { getAuthAccountId: () => accountId },
    "../auth/AuthSessionContext": { useAuthSession: () => ({ isAuthenticated: authenticated }) },
    "../../lib/api/ApiError": { ApiError },
    "../../lib/api/billingApi": { billingApi: Object.fromEntries(["readiness", "wallet", "organizations", "usage", "grants", "allowances"].map((method) => [method, async (...args: unknown[]) => { reads.push({ method, args }); }])) },
    "./billingContracts": contracts,
    "./credits": credits,
    "./BillingRecords": { BillingRecords: "BillingRecords", useBillingRecords: () => ({ fetching: false, refresh: () => [], setInvoicePage: () => {}, setTopupPage: () => {} }) },
    "./BillingPresentation": Object.fromEntries(["BillingHistoryRow", "BillingServiceCard", "BillingWalletCard"].map((name) => [name, name])),
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
  };
  const harness = hookHarness<Element>(mocks);
  // The real pull-refresh hook runs on the harness's React.
  mocks["../../hooks/usePullRefresh"] = harness.load(fileURLToPath(new URL("../../hooks/usePullRefresh.ts", import.meta.url)));
  mocks["./useWalletReadiness"] = harness.load(fileURLToPath(new URL("./useWalletReadiness.ts", import.meta.url)));
  const { UsageCreditsScreen } = harness.load(fileURLToPath(new URL("./UsageCreditsScreen.tsx", import.meta.url))) as { UsageCreditsScreen: (props: unknown) => Element };
  harness.mount(() => UsageCreditsScreen({ route: { params } }));
  const all = () => elements(harness.value());
  const find = (type: string, label?: string) => {
    const item = all().find((item) => item.type === type && (label === undefined || item.props.label === label));
    assert.ok(item, `Expected ${type} ${label ?? ""}`);
    return item;
  };
  return {
    harness, queries, reads, refreshed, cancelled, all, find,
    text: () => text(harness.value()),
    states,
    toggle: () => { find("BillingHistoryRow").props.onPress(); harness.flush(); },
    refresh: async () => { harness.value().props.onRefresh(); await harness.settle(); },
    setOnline: (value: boolean) => { online = value; harness.render(); },
    setFocused: (value: boolean) => { focused = value; harness.render(); },
    setAuthenticated: (value: boolean) => { authenticated = value; harness.render(); },
    setEpoch: (value: number) => { epoch = value; harness.render(); },
    setRecheck: (value: () => Promise<boolean>) => { recheck = value; },
    appState: (value: string) => { appState.currentState = value; for (const listener of listeners) listener(value); harness.flush(); },
    readEnabled: async () => {
      const signal = new AbortController().signal;
      await Promise.all([...queries.values()].filter((query) => query.enabled).map((query) => query.queryFn({ signal })));
    },
  };
}

test("personal balance alone is visible, without headings, account selectors or eager usage", async (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  assert.equal(screen.harness.value().type, "SettingsPage");
  assert.equal(screen.find("BillingWalletCard").props.wallet.balance, "-0.000000000001");
  assert.equal(screen.find("BillingWalletCard").props.grants.length, 1);
  assert.equal(screen.find("BillingWalletCard").props.allowances.length, 1);
  assert.equal(screen.find("BillingHistoryRow").props.expanded, false);
  // App Review 3.1.1/3.1.3: no purchase call to action outside In-App Purchase, not even text.
  assert.doesNotMatch(screen.text(), /add credits|on the web|top.?up|buy|purchase/i);
  assert.doesNotMatch(screen.text(), /Personal usage|Credit grants|account selection|Personal account/);
  assert.equal(screen.all().some((item) => item.type === "SegmentControl" || item.type === "BillingServiceCard"), false);
  assert.equal(screen.all().some((item) => item.props.accessibilityRole === "link" || item.props.href || item.props.url), false);
  assert.equal(screen.all().some((item) => item.type === "ActionButton" && /top.?up|buy|purchase|checkout|add credits/i.test(item.props.label)), false);
  await screen.readEnabled();
  assert.deepEqual(screen.reads.map((read) => read.method).sort(), ["allowances", "grants", "organizations", "readiness", "wallet"]);
  for (const method of ["grants", "allowances"]) assert.equal(screen.reads.find((read) => read.method === method)!.args[0], undefined);
  await screen.refresh();
  assert.deepEqual(screen.refreshed.sort(), ["allowances", "grants", "organizations", "readiness", "wallet"]);
});

test("an organization route follows live roles and never substitutes personal financial reads", async (t) => {
  const organization = { id: ORG_ADMIN, slug: "fixture", your_role: "admin" };
  const states: Record<string, State> = { organizations: ready([organization]) };
  const screen = setup({ params: { ownerId: ORG_ADMIN }, states, accountId: "fixture-person" });
  t.after(screen.harness.unmount);
  assert.equal(screen.find("BillingWalletCard").props.wallet, undefined);
  assert.equal(screen.find("SettingsMenuRow").props.value, ORG_ADMIN);
  assert.ok(screen.find("SettingsRow", "Billing records"));
  screen.toggle();
  await screen.readEnabled();
  assert.deepEqual(screen.reads.map(({ method }) => method).sort(), ["allowances", "grants", "organizations", "usage"]);
  assert.equal(screen.reads.find(({ method }) => method === "grants")?.args[0], ORG_ADMIN);
  assert.equal((screen.reads.find(({ method }) => method === "usage")?.args[2] as { organizationId?: string }).organizationId, ORG_ADMIN);

  states.organizations = { ...ready([organization]), isFetching: true };
  screen.harness.render();
  assert.equal(screen.all().some(({ type }) => type === "BillingWalletCard"), false);
  assert.equal(screen.queries.get("usage")?.enabled, false);

  states.organizations = ready([{ ...organization, your_role: "member" }]);
  screen.harness.render();
  assert.equal(screen.queries.get("usage")?.enabled, false);
  assert.equal(screen.queries.get("grants")?.enabled, true);
  assert.match(screen.text(), /Organization admins can view/);
  await screen.refresh();
  assert.deepEqual(screen.refreshed, ["organizations"]);
});

test("history expansion enables usage and period selection; collapse cancels and excludes it from refresh", async (t) => {
  const screen = setup({ params: { period: "7d" } });
  t.after(screen.harness.unmount);
  assert.equal(screen.queries.get("usage")!.enabled, false);
  screen.toggle();
  assert.equal(screen.queries.get("usage")!.enabled, true);
  assert.deepEqual(plain(screen.queries.get("usage")!.queryKey), ["workspace", "billing", 4, "usage", "7d"]);
  assert.equal(screen.find("BillingServiceCard").props.service.cost, "9007199254740993.000000000003");
  screen.find("SegmentControl").props.onPress(0);
  screen.harness.flush();
  await screen.readEnabled();
  assert.equal(screen.reads.find((call) => call.method === "usage")!.args[0], "24h");
  await screen.refresh();
  assert.ok(screen.refreshed.includes("usage"));
  screen.toggle();
  assert.equal(screen.queries.get("usage")!.enabled, false);
  assert.equal(screen.all().some((item) => item.type === "BillingServiceCard"), false);
  assert.ok(screen.cancelled.some((key) => key[3] === "usage"));
  screen.refreshed.length = 0;
  await screen.refresh();
  assert.equal(screen.refreshed.includes("usage"), false);
});

for (const state of ["unsupported", "disabled"] as const) {
  test(`${state} billing preserves independent history access`, async (t) => {
    const screen = setup({ states: { readiness: { data: { kind: state } }, wallet: { data: { kind: state } }, grants: { data: { kind: state } }, allowances: { data: { kind: state } } } });
    t.after(screen.harness.unmount);
    assert.ok(screen.all().filter((item) => item.type === "Notice").length >= 1);
    assert.match(screen.text(), state === "unsupported" ? /Billing isn't available on this server/ : /Billing isn't enabled for this account/);
    assert.equal(screen.all().some((item) => item.type === "BillingWalletCard"), false);
    await screen.find("ActionButton", "Retry").props.onPress();
    await screen.harness.settle();
    assert.deepEqual(screen.refreshed.sort(), ["allowances", "grants", "organizations", "readiness", "wallet"]);
    screen.states.readiness = { data: { kind: "unsupported" } };
    screen.states.wallet = ready(null);
    screen.states.grants = ready({ grants: [] });
    screen.states.allowances = ready({ allowances: [] });
    screen.harness.render();
    assert.match(screen.text(), /No billing account yet/);
    assert.doesNotMatch(screen.text(), /isn't enabled/);
    assert.equal(screen.queries.get("usage")!.enabled, false);
  });
}

test("loading, offline without cache and empty balances do not show section placeholders", async (t) => {
  const screen = setup({ states: { wallet: { isPending: true, isFetching: true } } });
  t.after(screen.harness.unmount);
  const skeleton = screen.all().find((item) => item.type === "SkeletonRows");
  assert.equal(skeleton?.props.accessibilityLabel, "Loading balance");
  assert.doesNotMatch(screen.text(), /Loading…/);
  // A first load or background fetch never shows the pull spinner.
  assert.equal(screen.harness.value().props.refreshing, false);
  screen.setOnline(false);
  assert.match(screen.text(), /Offline. Connect to load your balance/);
  await screen.readEnabled();
  assert.equal(screen.reads.length, 0);
  screen.states.wallet = ready(contracts.walletSchema.parse(walletFixture));
  screen.states.grants = ready({ grants: [] });
  screen.states.allowances = ready({ allowances: [] });
  screen.harness.render();
  assert.match(screen.text(), /Offline. Showing your saved balance/);
  assert.equal(screen.all().some((item) => item.type === "BillingWalletCard"), true);
  assert.doesNotMatch(screen.text(), /No active credit grants|No usage allowances/);
});

test("only a pull shows the refresh spinner, never a background fetch", async (t) => {
  const screen = setup({ states: { wallet: { ...ready(contracts.walletSchema.parse(walletFixture)), isFetching: true } } });
  t.after(screen.harness.unmount);
  assert.equal(screen.harness.value().props.refreshing, false);
  screen.states.wallet = ready(contracts.walletSchema.parse(walletFixture));
  screen.harness.render();
  screen.harness.value().props.onRefresh();
  screen.harness.flush();
  assert.equal(screen.harness.value().props.refreshing, true);
  await screen.harness.settle();
  assert.equal(screen.harness.value().props.refreshing, false);
  assert.deepEqual(screen.refreshed.sort(), ["allowances", "grants", "organizations", "readiness", "wallet"]);
});

test("explicit wallet absence remains distinct even when benefit routes are unsupported", (t) => {
  const screen = setup({ states: { readiness: { data: { kind: "unsupported" } }, wallet: ready(null), grants: { data: { kind: "unsupported" } }, allowances: { data: { kind: "unsupported" } } } });
  t.after(screen.harness.unmount);
  assert.match(screen.text(), /No billing account yet/);
  assert.match(screen.text(), /Account setup status isn't available/);
});

test("collapsed history ignores cached errors; expanded history has one retry state or an empty list", async (t) => {
  const screen = setup({ states: { usage: { ...ready(contracts.usageSchema.parse(usageFixture)), isError: true, error: new Error("network") } } });
  t.after(screen.harness.unmount);
  assert.doesNotMatch(screen.text(), /Could not load/);
  screen.toggle();
  assert.match(screen.text(), /Could not load billing details/);
  assert.equal(screen.all().some((item) => item.type === "BillingServiceCard"), false);
  assert.equal(screen.all().filter((item) => item.type === "Notice").length, 1);
  screen.states.usage = ready(contracts.usageSchema.parse({ ...usageFixture, rows: [], billing: { charging_enabled: false, rates_are_approximate: true } }));
  screen.harness.render();
  assert.match(screen.text(), /No usage recorded for this period/);
  screen.toggle();
  assert.doesNotMatch(screen.text(), /No usage recorded/);
});

test("ACL errors hide stale balances and offer one concise retry", (t) => {
  const error = new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Denied" });
  const screen = setup({ states: { grants: { ...ready(contracts.grantsSchema.parse({ grants: [grantFixture] })), isError: true, error } } });
  t.after(screen.harness.unmount);
  assert.match(screen.text(), /do not have access/);
  assert.equal(screen.all().some((item) => item.type === "BillingWalletCard"), false);
  assert.equal(screen.all().filter((item) => item.type === "Notice").length, 1);
});

test("blur, background and signout disable queries; auth epochs separate cache keys", (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  screen.toggle();
  for (const transition of [() => screen.setFocused(false), () => screen.appState("background"), () => screen.setAuthenticated(false)]) {
    screen.setFocused(true);
    screen.appState("active");
    screen.setAuthenticated(true);
    transition();
    assert.equal([...screen.queries.values()].some((query) => query.enabled), false);
  }
  assert.match(screen.text(), /Sign in to review/);
  assert.equal(screen.all().some((item) => item.type === "BillingWalletCard"), false);
  screen.setEpoch(5);
  screen.setAuthenticated(true);
  assert.equal([...screen.queries.values()].every((query) => query.queryKey[2] === 5), true);
  assert.equal(screen.find("BillingHistoryRow").props.expanded, false);
  assert.equal(screen.queries.get("usage")!.enabled, false);
  assert.ok(screen.cancelled.some((key) => key[2] === 4));
});

for (const transition of ["background", "blur", "signout", "unmount"] as const) {
  test(`offline recheck finishing after ${transition} does not start billing reads`, async (t) => {
    const screen = setup();
    t.after(screen.harness.unmount);
    screen.setOnline(false);
    const pending = deferred<boolean>();
    screen.setRecheck(() => pending.promise);
    screen.harness.value().props.onRefresh();
    if (transition === "background") screen.appState("background");
    if (transition === "blur") screen.setFocused(false);
    if (transition === "signout") { screen.setEpoch(5); screen.setAuthenticated(false); }
    if (transition === "unmount") screen.harness.unmount();
    pending.resolve(true);
    await screen.harness.settle();
    assert.deepEqual(screen.refreshed, []);
  });
}

test("closing history during an offline recheck does not dispatch a usage refresh", async (t) => {
  const screen = setup();
  t.after(screen.harness.unmount);
  screen.toggle();
  screen.setOnline(false);
  const pending = deferred<boolean>();
  screen.setRecheck(() => pending.promise);
  screen.harness.value().props.onRefresh();
  screen.toggle();
  pending.resolve(true);
  await screen.harness.settle();
  assert.equal(screen.refreshed.includes("usage"), false);
});

test("large service lists expand only inside optional history", (t) => {
  const usage = contracts.usageSchema.parse({ ...usageFixture, rows: Array.from({ length: 11 }, (_, i) => ({ ...usageFixture.rows[0], service_id: `service-${i}`, service_slug: `Service ${i}` })) });
  const screen = setup({ states: { usage: ready(usage) } });
  t.after(screen.harness.unmount);
  assert.equal(screen.all().some((item) => item.type === "BillingServiceCard"), false);
  screen.toggle();
  assert.equal(screen.all().filter((item) => item.type === "BillingServiceCard").length, 10);
  screen.find("SettingsRow", "Show More Services").props.onPress();
  screen.harness.flush();
  assert.equal(screen.all().filter((item) => item.type === "BillingServiceCard").length, 11);
});

test("genuine pending setup keeps benefits and usage independently readable without a wallet zero", async (t) => {
  const screen = setup({ states: {
    readiness: ready({ status: "provisioning", reason: "setup_pending", retryable: true, retryAfterSeconds: 5 }), wallet: ready(null),
  } });
  t.after(screen.harness.unmount);
  assert.match(screen.text(), /Preparing your billing account/);
  assert.doesNotMatch(screen.text(), /No billing account yet|0 credits/);
  assert.equal(screen.find("BillingWalletCard").props.wallet, undefined);
  assert.equal(screen.find("BillingWalletCard").props.grants.length, 1);
  assert.equal(screen.find("BillingWalletCard").props.allowances.length, 1);
  screen.toggle();
  assert.equal(screen.queries.get("usage")!.enabled, true);
  assert.equal(screen.all().some((item) => item.type === "BillingServiceCard"), true);
  screen.states.readiness = ready({ status: "ready", reason: null, retryable: false, retryAfterSeconds: null });
  screen.harness.render();
  assert.deepEqual(screen.refreshed, ["wallet"], "ready observation refreshes a null minimal view once");
  screen.harness.render();
  assert.deepEqual(screen.refreshed, ["wallet"]);
  screen.states.wallet = ready(contracts.walletSchema.parse({ ...walletFixture, balance: "0", available: "0" }));
  screen.harness.render();
  assert.equal(screen.find("BillingWalletCard").props.wallet.available, "0");
  assert.doesNotMatch(screen.text(), /Preparing|unavailable/);
});

test("failed and ineligible readiness are truthful while independently returned benefits remain visible", (t) => {
  const screen = setup({ states: { wallet: ready(null), readiness: ready({ status: "failed", reason: "provider_unavailable", retryable: true, retryAfterSeconds: 60 }) } });
  t.after(screen.harness.unmount);
  assert.match(screen.text(), /temporarily unavailable/);
  assert.doesNotMatch(screen.text(), /Preparing|No billing account yet/);
  assert.equal(screen.find("BillingWalletCard").props.wallet, undefined);
  screen.states.readiness = ready({ status: "failed", reason: "setup_failed", retryable: false, retryAfterSeconds: null });
  screen.harness.render();
  assert.match(screen.text(), /Could not prepare your billing account/);
  screen.states.readiness = ready({ status: "not_eligible", reason: "account_ineligible", retryable: false, retryAfterSeconds: null });
  screen.harness.render();
  assert.match(screen.text(), /isn't eligible/);
  assert.equal(screen.find("BillingWalletCard").props.grants.length, 1);
});

test("unsupported readiness preserves an older server's minimal wallet and real empty usage", (t) => {
  const screen = setup({ states: {
    readiness: { data: { kind: "unsupported" } },
    usage: ready(contracts.usageSchema.parse({ ...usageFixture, rows: [] })),
  } });
  t.after(screen.harness.unmount);
  assert.match(screen.text(), /Account setup status isn't available/);
  assert.equal(screen.find("BillingWalletCard").props.wallet.available, "-1.334567890126");
  screen.toggle();
  assert.match(screen.text(), /No usage recorded/);
});

test("one failed resource leaves independently available balances and history accessible", async (t) => {
  const screen = setup({ states: { wallet: { isError: true, error: new Error("network") }, allowances: { isError: true, error: new Error("network") } } });
  t.after(screen.harness.unmount);
  assert.equal(screen.all().some((item) => item.type === "SkeletonRows" && item.props.accessibilityLabel === "Loading balance"), true);
  assert.doesNotMatch(screen.text(), /Could not load billing details/);
  await screen.harness.settle();
  assert.match(screen.text(), /Could not load billing details/);
  assert.match(screen.text(), /Could not load free usage/);
  assert.equal(screen.find("BillingWalletCard").props.wallet, undefined);
  assert.equal(screen.find("BillingWalletCard").props.grants.length, 1);
  screen.toggle();
  assert.equal(screen.queries.get("usage")!.enabled, true);
});
