import assert from "node:assert/strict";
import test from "node:test";
import { URL, fileURLToPath } from "node:url";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
type Element = { type: unknown; props: Record<string, any> };
const nodes = (root: Element): Element[] => [
  root,
  // Settings rows carry controls (switches) in their accessory slot.
  ...[root.props.children, root.props.accessory]
    .flat(Infinity)
    .flatMap((child) =>
      child && typeof child === "object" && "props" in child
        ? nodes(child)
        : [],
    ),
];
const PENDING = Symbol("pending");
function setup(
  component: string,
  props: Record<string, unknown>,
  values: Record<string, unknown>,
  platform = "ios",
  opening?: Promise<{ type: string }>,
) {
  const calls: unknown[][] = [];
  const appStateListeners = new Set<(state: string) => void>();
  const focusListeners = new Map<string, Set<() => void>>();
  let allowed = true;
  let activation = 0;
  let beforeDispatch: Promise<void> | null = null;
  let afterDispatch: Promise<void> | null = null;
  let stepUpRetry: (() => Promise<void>) | null = null;
  let stepUpError = false;
  let resets = 0;
  let failListReload = false;
  let focusRefresh: (() => void) | undefined;
  let confirm: (() => void) | undefined;
  const refetch = async () => {
    calls.push(["refetch"]);
    return { data: [], error: null };
  };
  const jsx = (type: unknown, props: Element["props"]) => ({ type, props });
  const api = new Proxy(
    {},
    {
      get:
        (_target, name) =>
        async (...args: unknown[]) => {
          if (beforeDispatch) await beforeDispatch;
          const guard = args.at(-1) as { authorityGuard?: () => void };
          guard?.authorityGuard?.();
          calls.push([name, ...args]);
          if (afterDispatch) await afterDispatch;
          if (stepUpError) throw new Error("Verification required");
          if (name === "organizations") return values[`live:${args[0]}`];
          return name === "createOrganization"
            ? { id: "org" }
            : name === "joinOrganization"
              ? { org_id: "org" }
              : {};
        },
    },
  );
  const harness = hookHarness<Element>({
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "react-native": {
      Switch: "Switch",
      Platform: { OS: platform },
      AppState: {
        currentState: "active",
        addEventListener: (event: string, listener: (state: string) => void) => {
          if (event === "blur" || event === "focus") {
            const callbacks = focusListeners.get(event) ?? new Set();
            callbacks.add(listener as () => void);
            focusListeners.set(event, callbacks);
            return { remove: () => callbacks.delete(listener as () => void) };
          }
          if (event === "change") appStateListeners.add(listener);
          return { remove: () => appStateListeners.delete(listener) };
        },
      },
      Alert: {
        alert: (_title: string, _body: string, actions: any[]) => {
          confirm = actions.at(-1).onPress;
        },
      },
    },
    "expo-web-browser": {
      openBrowserAsync: async (url: string) => {
        calls.push(["browser", url]);
        return opening ?? { type: platform === "android" ? "opened" : "dismiss" };
      },
    },
    "@tanstack/react-query": {
      useQuery: ({ queryKey }: { queryKey: string[] }) =>
        values[queryKey.at(-1)!] === PENDING
          ? { isPending: true, refetch }
          : { data: values[queryKey.at(-1)!], isFetching: false, refetch },
      useQueryClient: () => ({
        setQueryData: (key: string[], data: unknown) => {
          values[key.at(-1)!] = data;
        },
        invalidateQueries: async (filter: unknown) => {
          calls.push(["invalidate", filter]);
        },
        resetQueries: async (filter: { queryKey: string[] }) => {
          calls.push(["reset", filter]);
          if (failListReload && filter.queryKey[0] === "account")
            throw new Error("offline");
        },
      }),
    },
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(
      ["ActionButton", "Card", "Field", "Label", "Notice", "Section"].map(
        (name) => [name, name],
      ),
    ),
    "../../components/settings/SettingsList": Object.fromEntries(
      [
        "SettingsCheckRow",
        "SettingsGroup",
        "SettingsRow",
        "SettingsTextField",
      ].map((name) => [name, name]),
    ),
    "../../theme/ThemeContext": { useTheme: () => ({ colors: {} }) },
    "../../lib/api/accountApi": { accountApi: api },
    "../../lib/env": { getFrontendUrl: () => "https://nyxid.example" },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: true }),
    },
    "../auth/useMfaStepUp": {
      useMfaStepUp: () => ({
        busy: false,
        prompt: null,
        handle: async (_error: unknown, retry: () => Promise<void>) => {
          if (!stepUpError) return false;
          stepUpRetry = retry;
          return true;
        },
        reset: () => {
          resets++;
        },
      }),
    },
    "./useAccountSecurityRefresh": {
      useAccountSecurityRefresh: (refresh: () => void) =>
        (focusRefresh = refresh) &&
        Object.assign(() => allowed, {
          capture: () => {
            const expected = activation;
            const admitted = allowed;
            const isCurrent = () =>
              admitted && allowed && expected === activation;
            return {
              isCurrent,
              assertCurrent: () => {
                if (!isCurrent())
                  throw Object.assign(new Error("Cancelled"), {
                    name: "AbortError",
                  });
              },
            };
          },
        }),
    },
  });
  harness.mock("./useAccountWebsite", harness.load(
    fileURLToPath(new URL("./useAccountWebsite.ts", import.meta.url)),
  ));
  const loaded = harness.load(
    fileURLToPath(new URL(`./${component}.tsx`, import.meta.url)),
  ) as Record<string, (props: Record<string, unknown>) => Element>;
  harness.mount(() => loaded[component]!(props));
  const find = (label: string) => {
    const node = nodes(harness.value()).find(
      (node) =>
        node.props.label === label ||
        node.props.accessibilityHint === label ||
        (node.type === "SettingsTextField" &&
          node.props.accessibilityLabel === label),
    );
    assert.ok(node, `Missing ${label}`);
    return node;
  };
  return {
    harness,
    calls,
    find,
    confirm: () => {
      assert.ok(confirm);
      confirm();
    },
    setAllowed: (value: boolean) => {
      if (!value) activation++;
      allowed = value;
    },
    queueDispatch: (promise: Promise<void> | null) => {
      beforeDispatch = promise;
    },
    holdResponse: (promise: Promise<void> | null) => {
      afterDispatch = promise;
    },
    requireStepUp: () => {
      stepUpError = true;
    },
    retryStepUp: async () => {
      assert.ok(stepUpRetry);
      await stepUpRetry();
    },
    resets: () => resets,
    refreshOnFocus: () => {
      assert.ok(focusRefresh);
      return focusRefresh;
    },
    failListReload: () => {
      failListReload = true;
    },
    emitFocus: (event: string) => {
      for (const listener of focusListeners.get(event) ?? []) listener();
    },
    emitAppState: (state: string) => {
      for (const listener of appStateListeners) listener(state);
    },
    values,
  };
}

test("approved sign-in policy requests confirmation for the weaker setting and ignores stale screen actions", async () => {
  const env = setup(
    "AccountSecurityControls",
    {
      profile: {
        id: "owner",
        has_password: true,
        mfa_enabled: true,
        profile_config: { security: { skip_mfa_for_approved_sign_ins: false } },
      },
    },
    {},
  );
  // Password changes are not offered in the app.
  assert.equal(
    nodes(env.harness.value()).some((node) =>
      /password/i.test(String(node.props.label ?? "")),
    ),
    false,
  );
  const toggle = nodes(env.harness.value()).find(
    (node) => node.type === "Switch",
  )!;
  toggle.props.onValueChange(true);
  assert.equal(
    env.calls.some((call) => call[0] === "saveSecurityPreferences"),
    false,
  );
  env.confirm();
  await env.harness.settle();
  assert.ok(env.calls.some((call) => call[0] === "saveSecurityPreferences"));
  const count = env.calls.length;
  env.setAllowed(false);
  toggle.props.onValueChange(false);
  await env.harness.settle();
  assert.equal(env.calls.length, count);
  env.harness.unmount();
});

test("OAuth/broker revocation confirms the exact source then re-reads server lists", async () => {
  const env = setup(
    "AccountAuthorizations",
    { accountId: "owner" },
    {
      apps: [
        {
          client_id: "client",
          client_name: "Test app",
          scopes: "openid",
          allowed_services: [],
          granted_at: "now",
          expires_at: null,
        },
      ],
      bindings: [
        {
          binding_hash: "hash",
          client_id: "client",
          client_name: "Broker",
          scopes: ["read"],
          created_at: "now",
          last_used_at: null,
        },
      ],
    },
  );
  env.find("Revoke Test app").props.onPress();
  assert.equal(env.calls.length, 0);
  env.confirm();
  await env.harness.settle();
  assert.equal(env.calls[0]?.[0], "revokeConsent");
  assert.equal(env.calls[0]?.[1], "owner");
  assert.equal(env.calls[0]?.[2], "client");
  assert.equal(env.calls[1]?.[0], "reset");
  env.find("Revoke Broker").props.onPress();
  env.confirm();
  await env.harness.settle();
  assert.ok(
    env.calls.some(
      (call) => call[0] === "revokeBrokerBinding" && call[2] === "hash",
    ),
  );
  env.harness.unmount();
});

test("organizations expose native create/join and owner-specific browser actions; revoked admin role removes management controls", async () => {
  const org = {
    id: "org",
    slug: "example",
    display_name: "Team",
    your_role: "admin",
  };
  const env = setup(
    "AccountOrganizations",
    { accountId: "owner", email: "person@example.test" },
    { owner: [org] },
  );
  env.find("Team").props.onPress();
  env.harness.flush();
  env.find("Role permissions").props.onPress();
  await env.harness.settle();
  assert.ok(
    env.calls.some(
      (call) =>
        call[0] === "browser" &&
        call[1] === "https://nyxid.example/orgs/org?tab=role-permissions",
    ),
  );
  assert.ok(
    nodes(env.harness.value()).some((node) =>
      /no browser action is assumed completed/.test(node.props.message ?? ""),
    ),
  );
  env.values.owner = [{ ...org, your_role: "viewer" }];
  env.harness.render();
  assert.equal(
    nodes(env.harness.value()).some(
      (node) => node.props.label === "Invitations",
    ),
    false,
  );
  env.find("New organization name").props.onChangeText("New Team");
  env.harness.flush();
  env.find("Create Organization").props.onPress();
  await env.harness.settle();
  assert.ok(
    env.calls.some(
      (call) =>
        call[0] === "createOrganization" &&
        call[1] === "owner" &&
        call[2] === "New Team",
    ),
  );
  env.find("Organization invitation code").props.onChangeText("nonce");
  env.harness.flush();
  env.find("Accept Invitation").props.onPress();
  env.confirm();
  await env.harness.settle();
  assert.ok(
    env.calls.some(
      (call) => call[0] === "joinOrganization" && call[2] === "nonce",
    ),
  );
  env.harness.unmount();
});

test("Android organization handoff refreshes the selected membership and workspace queries on return", async () => {
  const org = { id: "org-2", slug: "team", display_name: "Team", your_role: "admin" };
  const env = setup(
    "AccountOrganizations",
    { accountId: "person", email: "person@example.test" },
    { person: [{ ...org, id: "org-1", display_name: "Other team" }, org] },
    "android",
  );
  env.find("Team").props.onPress();
  env.harness.flush();
  env.find("Invitations").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.calls, [["browser", "https://nyxid.example/orgs/org-2?tab=invites"]]);
  env.emitAppState("background");
  env.values.person = [{ ...org, your_role: "member" }];
  env.emitAppState("active");
  await env.harness.settle();
  assert.deepEqual(env.calls.slice(1).map((call) => JSON.parse(JSON.stringify(call))), [
    ["reset", { queryKey: ["account", "organizations", "person"] }],
    ["reset", { queryKey: ["workspace", "services"] }],
    ["reset", { queryKey: ["workspace", "agents"] }],
    ["reset", { queryKey: ["workspace", "groups"] }],
  ]);
  assert.equal(env.find("Your role").props.value, "member");
  assert.equal(nodes(env.harness.value()).some((node) => node.props.label === "Invitations"), false);
  env.find("Members & roles");
  env.harness.unmount();
});

test("organization developer actions check the exact live membership before opening", async () => {
  const org = { id: "org-one", slug: "one", display_name: "Team", your_role: "owner" };
  const env = setup(
    "AccountOrganizations",
    { accountId: "person", email: "person@example.test" },
    { person: [org], "live:person": [org] },
  );
  env.find("Team").props.onPress();
  env.harness.flush();
  env.find("Service Accounts").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.calls.find((call) => call[0] === "browser"), [
    "browser",
    "https://nyxid.example/orgs/org-one?tab=service-accounts",
  ]);
  assert.ok(env.calls.some((call) => call[0] === "reset"));
  env.calls.length = 0;
  env.values["live:person"] = [
    { ...org, your_role: "member" },
    { ...org, id: "org-two", your_role: "admin" },
  ];
  env.find("Developer Apps").props.onPress();
  await env.harness.settle();
  assert.ok(env.calls.some((call) => call[0] === "organizations"));
  assert.ok(!env.calls.some((call) => call[0] === "browser"));
  const rows = nodes(env.harness.value());
  assert.ok(rows.some((row) => row.props.message === "Your organization role no longer allows this action."));
  assert.ok(!rows.some((row) => ["Service Accounts", "Developer Apps"].includes(row.props.label)));
  env.harness.unmount();
});

test("organization developer handoff refreshes after Android returns to the same account", async () => {
  const org = { id: "org", slug: "test", display_name: "Team", your_role: "admin" };
  const env = setup(
    "AccountOrganizations",
    { accountId: "person", email: "person@example.test" },
    { person: [org], "live:person": [org] },
    "android",
  );
  env.find("Team").props.onPress();
  env.harness.flush();
  env.find("Developer Apps").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.calls.find((call) => call[0] === "browser"), [
    "browser",
    "https://nyxid.example/orgs/org?tab=developer-apps",
  ]);
  assert.ok(!env.calls.some((call) => call[0] === "reset"));
  env.emitAppState("background");
  env.emitAppState("active");
  await env.harness.settle();
  assert.ok(env.calls.some((call) => call[0] === "reset"));
  env.harness.unmount();
});

test("a created organization is reported as created even when the list cannot reload", async () => {
  const env = setup(
    "AccountOrganizations",
    { accountId: "owner", email: "person@example.test" },
    { owner: [] },
  );
  env.failListReload();
  env.find("New organization name").props.onChangeText("New Team");
  env.harness.flush();
  env.find("Create Organization").props.onPress();
  await env.harness.settle();
  const notice = nodes(env.harness.value()).find(
    (node) => node.type === "Notice",
  );
  assert.equal(notice?.props.tone, "success");
  assert.match(
    notice?.props.message,
    /Organization created\..*pull to refresh/,
  );
  env.harness.unmount();
});

test("viewing organizations reloads only the organization list", () => {
  const env = setup(
    "AccountOrganizations",
    { accountId: "owner", email: "person@example.test" },
    { owner: [] },
  );
  const refreshOnFocus = env.refreshOnFocus();
  refreshOnFocus();
  const resets = env.calls
    .filter((call) => call[0] === "reset")
    .map((call) => (call[1] as { queryKey: string[] }).queryKey[0]);
  assert.deepEqual(resets, ["account"]);
  env.harness.unmount();
});

const securityProfile = {
  id: "owner",
  has_password: true,
  mfa_enabled: true,
  profile_config: { security: { skip_mfa_for_approved_sign_ins: false } },
};
test("old policy confirmation and step-up retries cannot become new writes after returning", async () => {
  const env = setup(
    "AccountSecurityControls",
    { profile: securityProfile },
    {},
  );
  const toggle = () =>
    nodes(env.harness.value()).find((node) => node.type === "Switch")!;
  toggle().props.onValueChange(true);
  env.setAllowed(false);
  env.setAllowed(true);
  env.confirm();
  await env.harness.settle();
  assert.equal(env.calls.length, 0, "old warning confirmation is discarded");
  env.requireStepUp();
  toggle().props.onValueChange(true);
  env.confirm();
  await env.harness.settle();
  assert.equal(env.calls.length, 1);
  env.setAllowed(false);
  env.setAllowed(true);
  await env.retryStepUp();
  await env.harness.settle();
  assert.equal(
    env.calls.length,
    1,
    "old MFA retry must retain its original ticket",
  );
  env.harness.unmount();
});

test("OAuth and Broker confirmations expire on leaving the screen", async () => {
  const env = setup(
    "AccountAuthorizations",
    { accountId: "owner" },
    {
      apps: [
        {
          client_id: "client",
          client_name: "App",
          scopes: "openid",
          allowed_services: [],
          granted_at: "now",
        },
      ],
      bindings: [
        {
          binding_hash: "hash",
          client_name: "Broker",
          scopes: [],
          created_at: "now",
        },
      ],
    },
  );
  for (const label of ["Revoke App", "Revoke Broker"]) {
    env.find(label).props.onPress();
    env.setAllowed(false);
    env.setAllowed(true);
    env.confirm();
    await env.harness.settle();
  }
  assert.equal(env.calls.length, 0);
  env.harness.unmount();
});

test("organization join confirmation and queued creation retain their originating activation", async () => {
  const env = setup(
    "AccountOrganizations",
    { accountId: "owner", email: "person@example.test" },
    { owner: [] },
  );
  env.find("Organization invitation code").props.onChangeText("nonce");
  env.harness.flush();
  env.find("Accept Invitation").props.onPress();
  env.setAllowed(false);
  env.setAllowed(true);
  env.confirm();
  await env.harness.settle();
  assert.equal(env.calls.length, 0);
  const queued = deferred<void>();
  env.queueDispatch(queued.promise);
  env.find("New organization name").props.onChangeText("Team");
  env.harness.flush();
  env.find("Create Organization").props.onPress();
  env.setAllowed(false);
  env.setAllowed(true);
  queued.resolve();
  await env.harness.settle();
  assert.equal(env.calls.length, 0);
  env.harness.unmount();
});

test("authorizations and memberships load as skeleton groups, not loading rows", () => {
  const access = setup(
    "AccountAuthorizations",
    { accountId: "owner" },
    { apps: PENDING, bindings: PENDING },
  );
  const skeletons = nodes(access.harness.value()).filter(
    (node) => node.type === "SkeletonRows",
  );
  assert.deepEqual(
    skeletons.map((node) => node.props.accessibilityLabel),
    ["Loading authorized apps", "Loading broker authorizations"],
  );
  assert.equal(
    nodes(access.harness.value()).some((node) =>
      /Loading/.test(String(node.props.label)),
    ),
    false,
  );
  access.harness.unmount();
  const orgs = setup(
    "AccountOrganizations",
    { accountId: "owner", email: "person@example.test" },
    { owner: PENDING },
  );
  const skeleton = nodes(orgs.harness.value()).find(
    (node) => node.type === "SkeletonRows",
  );
  assert.equal(skeleton?.props.accessibilityLabel, "Loading memberships");
  orgs.harness.unmount();
});


for (const failed of [false, true])
  test(`manual Android organization return releases a lost focus cycle (refresh fails: ${failed})`, async (t) => {
    const opening = deferred<{ type: string }>();
    const env = setup(
      "AccountOrganizations",
      { accountId: "owner", email: "person@example.test" },
      { owner: [{ id: "org", display_name: "Team", your_role: "admin" }] },
      "android",
      opening.promise,
    );
    t.after(env.harness.unmount);
    env.find("Team").props.onPress();
    env.harness.flush();
    env.find("Invitations").props.onPress();
    env.emitFocus("blur");
    env.emitFocus("focus");
    opening.resolve({ type: "opened" });
    await env.harness.settle();
    assert.equal(env.calls.filter((call) => call[0] === "reset").length, 0);
    const back = env.find("I'm back");
    assert.ok(!back.props.disabled);
    if (failed) env.failListReload();
    back.props.onPress();
    await env.harness.settle();
    assert.equal(env.calls.filter((call) => call[0] === "reset").length, 4);
    assert.equal(env.find("Refresh Memberships").props.disabled, false);
    assert.equal(env.find("Invitations").props.disabled, false);
    assert.equal(nodes(env.harness.value()).some((node) => node.props.label === "I'm back"), false);
    const notice = nodes(env.harness.value()).find((node) => node.type === "Notice");
    assert.match(notice!.props.message, failed ? /could not reload/ : /Membership refreshed/);
  });
