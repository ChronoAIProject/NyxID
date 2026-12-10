import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { appLocale, setAppTranslationLanguage, translateApp } from "../../i18n/appTranslation";
import { renderSegmentControl } from "../../components/SegmentControl.testHarness";
import { deferred, hookHarness } from "../assistant/assistantHookTestHarness";
import * as connectionPresentation from "./connectionPresentation";
import * as serviceContracts from "./serviceContracts";
import * as designTokens from "../../theme/designTokens";
import type { CatalogEntry, ServiceConnection } from "./serviceContracts";

type Element = { type: unknown; props: Record<string, any> };
type ApiCall = { method: string; args: unknown[] };
class ApiError extends Error {
  errorCode?: number;
}

const renderElement = (type: unknown, props: unknown) =>
  type === renderSegmentControl
    ? renderSegmentControl(
        props as Parameters<typeof renderSegmentControl>[0],
      )
    : { type, props };

function elements(root: Element): Element[] {
  return [
    root,
    // Settings rows carry their icon and inline control outside children.
    ...[root.props.children, root.props.leading, root.props.accessory]
      .flat(Infinity)
      .flatMap((child) =>
        child && typeof child === "object" && "props" in child
          ? elements(child as Element)
          : [],
      ),
  ];
}

// Groups and rows carry their visible text in props.
const TEXT_PROPS = ["title", "label", "detail", "value", "footer", "message"];
function textContent(root: Element): string {
  return [
    ...TEXT_PROPS.map((name) =>
      typeof root.props[name] === "string" ? `${root.props[name]}\n` : "",
    ),
    root.props.children,
    root.props.accessory,
  ]
    .flat(Infinity)
    .map((child) =>
      child && typeof child === "object" && "props" in child
        ? textContent(child as Element)
        : typeof child === "string" || typeof child === "number"
          ? String(child)
          : "",
    )
    .join("");
}

const connection: ServiceConnection = {
  id: "existing-connection",
  label: "Cloudflare Personal",
  slug: "cloudflare-personal-2",
  status: "active",
  connection_status: "active",
  is_active: true,
  auto_connected: false,
  credential_type: "oauth2",
  credential_source: { type: "personal" },
  catalog_service_slug: "cloudflare",
  catalog_service_name: "Cloudflare",
  api_key_id: "stored-credential",
  granted_scopes: ["account:read", "zone:read", "account:read"],
  proxy_url: "https://nyxid.example/api/v1/proxy/cloudflare-personal-2",
};

const entry: CatalogEntry = {
  slug: "cloudflare",
  name: "Cloudflare",
  description: "Manage your Cloudflare account and zones.",
  auth_method: "bearer",
  auth_key_name: "Authorization",
  service_type: "http",
  provider_type: "oauth2",
  provider_config_id: "cloudflare-provider",
  requires_credential: true,
  requires_gateway_url: false,
  scope_catalog: [
    { scope: "account:read", label: "Read account details", required: true },
    { scope: "zone:read", label: "Read zones" },
    { scope: "zone:write", label: "Edit zones" },
  ],
};

function setup({
  row = connection,
  catalogEntry = entry,
  add = false,
  browse = false,
  sharedGrant = false,
  latest = row,
}: {
  row?: ServiceConnection;
  catalogEntry?: CatalogEntry;
  add?: boolean;
  browse?: boolean;
  /** The first removal reports a provider grant shared with other services. */
  sharedGrant?: boolean;
  latest?: ServiceConnection;
} = {}) {
  let shared = sharedGrant;
  const calls: ApiCall[] = [];
  let navigationDisabled = false;
  let pendingAction: Promise<unknown> | undefined;
  const alerts: {
    title: string;
    message: string;
    buttons: { text: string; style?: string; onPress?: () => void }[];
  }[] = [];
  const browsers: string[] = [];
  const copied: string[] = [];
  const queryClient = {
    invalidateQueries: async () => {},
    setQueryData: () => {},
  };
  let blur = () => {};
  let focused = true;
  const navigation = {
    setOptions: () => {},
    addListener: (_event: string, listener: () => void) => {
      blur = listener;
      return () => {};
    },
    isFocused: () => focused,
  };
  const record =
    (method: string, result?: unknown) =>
    async (...args: unknown[]) => {
      calls.push({ method, args });
      await pendingAction;
      return result;
    };
  const harness = hookHarness<Element>({
    "../../i18n/LanguageProvider": {
      useAppLanguage: () => ({ language: appLocale(), t: translateApp }),
    },
    "react/jsx-runtime": {
      jsx: renderElement,
      jsxs: renderElement,
    },
    "../../components/SegmentControl": {
      SegmentControl: renderSegmentControl,
    },
    "../../components/ServiceIcon": { ServiceIcon: "ServiceIcon" },
    "react-native": {
      AppState: {
        currentState: "active",
        addEventListener: () => ({ remove: () => {} }),
      },
      Keyboard: { dismiss: () => {} },
      Linking: {
        openURL: async () => {
          await pendingAction;
        },
      },
      Alert: {
        alert: (title: string, message: string, buttons: never) =>
          alerts.push({ title, message, buttons }),
      },
      ...Object.fromEntries(
        [
          "ActivityIndicator",
          "Pressable",
          "Switch",
          "Text",
          "TextInput",
          "View",
        ].map((name) => [name, name]),
      ),
      StyleSheet: { create: (styles: unknown) => styles, hairlineWidth: 0.5 },
    },
    "@react-navigation/native": {
      useIsFocused: () => focused,
      useNavigation: () => navigation,
    },
    "@tanstack/react-query": {
      useQueryClient: () => queryClient,
      useQuery: ({ queryKey }: { queryKey: string[] }) => ({
        isPending: false,
        isFetching: false,
        isError: false,
        refetch: async () => {
          await pendingAction;
        },
        data:
          queryKey[2] === "connections"
            ? [row]
            : queryKey[2] === "catalog"
              ? [catalogEntry]
              : queryKey[2] === "connection"
                ? row
                : catalogEntry,
      }),
    },
    "expo-web-browser": {
      openAuthSessionAsync: async (url: string) => {
        browsers.push(url);
        return { type: "dismiss" };
      },
      openBrowserAsync: async (url: string) => {
        browsers.push(url);
        await pendingAction;
        return { type: "dismiss" };
      },
    },
    "expo-clipboard": {
      setStringAsync: async (value: string) => {
        copied.push(value);
        await pendingAction;
      },
    },
    "lucide-react-native": Object.fromEntries(
      ["ChevronRight", "ChevronDown", "KeyRound", "PlugZap", "ShieldCheck"].map(
        (name) => [name, name],
      ),
    ),
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(
      ["Notice", "WorkspacePage"].map((name) => [name, name]),
    ),
    "../../components/settings/SettingsList": Object.fromEntries(
      ["SettingsGroup", "SettingsRow", "SettingsTextField"].map((name) => [
        name,
        name,
      ]),
    ),
    "../../lib/api/ApiError": { ApiError },
    "../../lib/api/servicesApi": {
      servicesApi: {
        initiateOAuth: record("initiateOAuth", {
          authorization_url: "https://provider.example/authorize?state=bound",
        }),
        connection: async (id: string) => {
          calls.push({ method: "connection", args: [id] });
          await pendingAction;
          return {
            ...latest,
            id,
            status: "active",
            last_authorized_at: "2026-10-15T06:00:00Z",
          };
        },
        create: record("create", { ...row, id: "created-connection" }),
        setActive: record("setActive"),
        checkCredential: record("checkCredential"),
        replaceCredential: record("replaceCredential"),
        remove: async (...args: unknown[]) => {
          calls.push({ method: "remove", args });
          if (shared) {
            shared = false;
            throw Object.assign(new ApiError("shared"), { errorCode: 11500 });
          }
          return { deleted: true };
        },
      },
    },
    "../../lib/env": { NYXID_APP_SCHEME: "nyxid", getFrontendUrl: () => "https://nyxid.example" },
    "../../app/WorkspaceHeader": {
      useWorkspaceBack: (input: { disabled: boolean }) => {
        navigationDisabled = input.disabled;
      },
    },
    "../../theme/designTokens": designTokens,
    "../../theme/ThemeContext": { useTheme: () => ({ colors: {} }) },
    "./serviceContracts": serviceContracts,
    "./connectionPresentation": connectionPresentation,
    "./console/ServiceMonitoringCard": { ServiceMonitoringCard: "ServiceMonitoringCard" },
    "../plugins/PluginConnectionHistory": {
      PluginConnectionHistory: "PluginConnectionHistory",
    },
  });
  let pending: string | null = null;
  harness.mock("@react-native-async-storage/async-storage", { default: {
    getItem: async () => pending,
    setItem: async (_key: string, value: string) => { pending = value; },
    removeItem: async () => { pending = null; },
  }, __esModule: true });
  harness.mock("../../lib/auth/authAccount", { getAuthAccountId: () => "account", subscribeAuthAccount: () => () => {} });
  harness.mock("./serviceOAuthStore", harness.load(fileURLToPath(new URL("./serviceOAuthStore.ts", import.meta.url))));
  harness.mock("./useServiceOAuth", harness.load(fileURLToPath(new URL("./useServiceOAuth.ts", import.meta.url))));
  const { ServicesScreen } = harness.load(
    fileURLToPath(new URL("./ServicesScreen.tsx", import.meta.url)),
  ) as { ServicesScreen: (props: unknown) => Element };
  // React keeps the state setter passed to the form stable across parent renders.
  let setFormDirty: (dirty: boolean) => void;
  const onDirty = (dirty: boolean) => setFormDirty(dirty);
  harness.mount(() => {
    const screen = ServicesScreen(
      add || browse
        ? { initialCatalogSlug: catalogEntry.slug, preferPlatformKey: browse }
        : { initialConnectionId: row.id },
    );
    if (browse && typeof screen.type === "function") {
      setFormDirty = screen.props.onDirty;
      return screen.type({ ...screen.props, onDirty });
    }
    return screen;
  });
  const find = (predicate: (item: Element) => boolean) => {
    const item = elements(harness.flush()).find(predicate);
    assert.ok(item, "Expected a matching control in the rendered screen");
    return item;
  };
  // Actions are tinted settings rows; their label is the visible text.
  const isAction = (item: Element, label: string) =>
    item.type === "SettingsRow" &&
    item.props.label === label &&
    typeof item.props.onPress === "function";
  const button = (label: string) => find((item) => isAction(item, label));
  return {
    harness,
    navigationDisabled: () => navigationDisabled,
    blur: () => {
      focused = false;
      blur();
    },
    defer: (promise: Promise<unknown>) => {
      pendingAction = promise;
    },
    calls,
    alerts,
    browsers,
    copied,
    button,
    find,
    text: () => textContent(harness.flush()),
    hasButton: (label: string) =>
      elements(harness.flush()).some((item) => isAction(item, label)),
    header: (label: string) =>
      find((item) => item.props.accessibilityLabel === label),
    tab: (label: string) =>
      find(
        (item) =>
          item.props.accessibilityRole === "tab" &&
          item.props.accessibilityLabel === label,
      ).props.onPress(),
  };
}

test("Simplified Chinese connector tabs, credential and removal guidance follow the selected view", () => {
  const before = appLocale();
  setAppTranslationLanguage("zh-CN");
  try {
    for (const revokesGrant of [false, true]) {
      const env = setup({
        row: { ...connection, credential_type: "api_key", revocation: { revokes_grant: revokesGrant } },
      });
      env.tab("概览");
      assert.match(env.text(), /个人 · API 密钥/);
      assert.match(env.text(), /连接已启用/);
      env.tab("高级");
      const footer = env.find(item =>
        typeof item.props.footer === "string" && item.props.footer.includes("智能体将失去访问权限")
      ).props.footer;
      assert.match(footer, /在“概览”中关闭“连接已启用”开关/);
      assert.match(footer, revokesGrant ? /保留授权，仅移除此连接/ : /撤销为此连接保存的令牌/);
      assert.doesNotMatch(footer.replaceAll("NyxID", ""), /[a-z]/i);
      env.button("移除连接").props.onPress();
      const alert = env.alerts.at(-1)!;
      assert.equal(alert.title, "移除“Cloudflare Personal”？");
      assert.equal(alert.buttons[0]?.text, "取消");
      alert.buttons[0]?.onPress?.();
      env.tab("历史记录");
      assert.equal(env.find(item => item.type === "PluginConnectionHistory").props.serviceId, connection.id);
      assert.deepEqual(env.calls, []);
      env.harness.unmount();
    }
  } finally {
    setAppTranslationLanguage(before);
  }
});

test("a healthy OAuth connection explains provider access without asking to reauthorize", () => {
  const env = setup();
  assert.equal(env.hasButton("Reconnect"), false);
  assert.equal(env.hasButton("Continue authentication"), false);
  assert.equal(env.hasButton("Authorize again"), false);
  assert.match(env.text(), /2 granted permissions/);
  assert.match(env.text(), /Service permissions/);
  assert.match(env.text(), /does not decide which agents/);
  const permissions = env.header("Provider permissions");
  assert.equal(permissions.props.accessibilityState.expanded, false);
  permissions.props.onPress();
  assert.equal(
    env.header("Provider permissions").props.accessibilityState.expanded,
    true,
  );
  assert.match(env.text(), /Read account details/);
  assert.match(env.text(), /Read zones/);
  assert.doesNotMatch(env.text(), /Edit zones/);
  assert.equal(env.hasButton("Manage permissions in Web"), true);
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});

test("failed and missing OAuth credentials offer recovery even with active connection metadata", () => {
  for (const override of [
    { status: "failed" },
    { status: "refresh_failed" },
    { credential_missing: true },
  ]) {
    const env = setup({ row: { ...connection, ...override } });
    assert.equal(env.hasButton("Reconnect"), true);
    assert.equal(env.hasButton("Continue authentication"), false);
    assert.notEqual(
      env.find(
        (item) => item.type === "SettingsRow" && item.props.label === "Status",
      ).props.value,
      "Connected",
    );
    assert.deepEqual(env.calls, []);
    env.harness.unmount();
  }
  const pending = setup({ row: { ...connection, status: "pending_auth" } });
  assert.equal(pending.hasButton("Continue authentication"), true);
  assert.equal(pending.hasButton("Reconnect"), false);
  pending.harness.unmount();
});

test("readonly and platform connections cannot launch credential recovery", () => {
  for (const override of [
    { can_edit_configuration: false },
    { auto_connected: true },
    { credential_binding: "platform" as const },
    {
      credential_source: {
        type: "org" as const,
        org_id: "org-1",
        org_name: "Team",
        role: "viewer" as const,
        allowed: true,
      },
    },
  ]) {
    const env = setup({
      row: { ...connection, status: "failed", ...override },
    });
    assert.equal(env.hasButton("Reconnect"), false);
    assert.equal(env.hasButton("Continue authentication"), false);
    assert.equal(env.hasButton("Repair connection in Web"), false);
    assert.deepEqual(env.calls, []);
    env.harness.unmount();
  }
});

test("repair authorizes the existing organization connection and preserves its grant", async () => {
  const env = setup({
    row: {
      ...connection,
      status: "failed",
      granted_scopes: ["custom:legacy", "zone:read", "zone:read"],
      credential_source: {
        type: "org",
        org_id: "org-1",
        org_name: "Team",
        role: "admin",
        allowed: true,
      },
    },
  });
  env.button("Reconnect").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.calls, [
    {
      method: "initiateOAuth",
      args: [
        "cloudflare-provider",
        "existing-connection",
        "org-1",
        ["custom:legacy", "zone:read", "account:read"],
      ],
    },
    { method: "connection", args: ["existing-connection"] },
  ]);
  assert.deepEqual(env.browsers, [
    "https://provider.example/authorize?state=bound",
  ]);
  assert.equal(
    elements(env.harness.flush()).some(
      (item) =>
        item.type === "SettingsGroup" &&
        item.props.footer ===
          "Authorization completed. Your connection is ready.",
    ),
    false,
  );
  assert.equal(env.hasButton("Reconnect"), true);
  env.harness.unmount();
});

test("a missing credential uses Web repair instead of initiating OAuth on a missing key", async () => {
  const env = setup({ row: { ...connection, credential_missing: true } });
  env.button("Reconnect").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.browsers, [
    "https://nyxid.example/keys/existing-connection?tab=overview",
  ]);
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});

test("new OAuth setup still creates first and leaves provider scope defaults untouched", async () => {
  const env = setup({ add: true });
  const form = env.find((item) => typeof item.type === "function");
  form.props.onSubmit({
    label: "  New Cloudflare  ",
    credential: "",
    endpointUrl: "",
    fields: {},
    platform: false,
  });
  await env.harness.settle();
  assert.equal(env.calls[0]?.method, "create");
  assert.deepEqual(JSON.parse(JSON.stringify(env.calls[0]?.args)), [
    { service_slug: "cloudflare", label: "New Cloudflare" },
  ]);
  assert.deepEqual(env.calls[1], {
    method: "initiateOAuth",
    args: ["cloudflare-provider", "created-connection", undefined, undefined],
  });
  env.harness.unmount();
});

test("Browse offers native OAuth with an editable connection name and an optional platform credential", async () => {
  const env = setup({ browse: true, catalogEntry: { ...entry, platform_key: { available: true } } });
  const choice = env.find(node => node.type === "Switch" && node.props.accessibilityLabel === "Use platform key");
  assert.equal(choice.props.value, true);
  choice.props.onValueChange(false);
  env.header("Connection name").props.onChangeText("My Cloudflare");
  env.button("Continue to authorization").props.onPress();
  await env.harness.settle();
  assert.deepEqual(JSON.parse(JSON.stringify(env.calls[0])), {
    method: "create", args: [{ service_slug: entry.slug, label: "My Cloudflare" }],
  });
  assert.deepEqual(env.calls[1], {
    method: "initiateOAuth", args: [entry.provider_config_id, "created-connection", undefined, undefined],
  });
  assert.deepEqual(env.browsers, ["https://provider.example/authorize?state=bound"]);
  env.harness.unmount();
});

test("Browse offers the AWS service-specific Web form for a specialized credential", async () => {
  const env = setup({ browse: true, catalogEntry: {
    ...entry, slug: "aws-cost-explorer", auth_method: "aws_sigv4", provider_type: null, provider_config_id: null,
  } });
  assert.equal(env.hasButton("Add connection"), false);
  env.button("Open Web setup").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.browsers, ["https://nyxid.example/keys?slug=aws-cost-explorer"]);
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});

test("a no-auth service omits provider permission controls", () => {
  const env = setup({
    row: { ...connection, credential_type: "none", granted_scopes: [] },
    catalogEntry: { ...entry, provider_type: null, requires_credential: false },
  });
  assert.equal(
    elements(env.harness.flush()).some(
      (item) => item.props.accessibilityLabel === "Provider permissions",
    ),
    false,
  );
  assert.doesNotMatch(env.text(), /Last authorized/);
  assert.equal(env.hasButton("Reconnect"), false);
  env.harness.unmount();
});

test("paused and restricted connections explain their access prerequisite before Chat", () => {
  const paused = setup({ row: { ...connection, is_active: false } });
  assert.match(
    paused.text(),
    /Turn on Connection enabled above before using it in Chat/,
  );
  assert.equal(paused.header("Connection enabled").props.value, false);
  assert.deepEqual(paused.calls, []);
  paused.harness.unmount();

  const restricted = setup({
    row: {
      ...connection,
      credential_source: {
        type: "org",
        org_id: "org-1",
        org_name: "Team",
        role: "viewer",
        allowed: false,
      },
    },
  });
  assert.match(
    restricted.text(),
    /Ask an organization admin to grant you access/,
  );
  assert.doesNotMatch(restricted.text(), /Select this connection and save/);
  assert.deepEqual(restricted.calls, []);
  restricted.harness.unmount();
});

test("developer and destructive actions stay in Advanced and passive navigation never writes", async () => {
  const env = setup({
    row: {
      ...connection,
      credential_type: "bearer",
      granted_scopes: [],
    },
    catalogEntry: { ...entry, provider_type: "api_key" },
  });
  assert.equal(env.hasButton("Copy proxy address"), false);
  assert.equal(env.hasButton("Remove connection"), false);
  env.tab("Advanced");
  env.button("Copy proxy address").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.copied, [connection.proxy_url]);
  env.header("Replace API key or credential").props.onPress();
  const field = env.find(
    (item) =>
      item.type === "SettingsTextField" &&
      item.props.accessibilityLabel === "New credential",
  );
  assert.equal(field.props.secureTextEntry, true);
  field.props.onChangeText("temporary-credential-draft");
  const remove = env.button("Remove connection");
  assert.equal(remove.props.centered, true);
  assert.equal(remove.props.destructive, true);
  remove.props.onPress();
  assert.equal(env.alerts.length, 1, "removal asks for confirmation first");
  assert.match(env.alerts[0]!.title, /Remove “Cloudflare Personal”\?/);
  assert.deepEqual(
    JSON.parse(
      JSON.stringify(env.alerts[0]!.buttons.map((item) => [item.text, item.style])),
    ),
    [
      ["Cancel", "cancel"],
      ["Remove", "destructive"],
    ],
  );
  env.alerts[0]!.buttons[0]!.onPress!();
  await env.harness.settle();
  env.tab("Overview");
  assert.equal(env.hasButton("Copy proxy address"), false);
  assert.equal(env.hasButton("Remove connection"), false);
  env.tab("Advanced");
  assert.equal(
    env.header("Replace API key or credential").props.accessibilityState
      .expanded,
    false,
  );
  assert.equal(env.hasButton("Save new credential"), false);
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});

test("confirmed removal deletes the connection; a shared grant switches to removing only this service", async () => {
  const env = setup({
    row: { ...connection, credential_type: "bearer", granted_scopes: [] },
    catalogEntry: { ...entry, provider_type: "api_key" },
    sharedGrant: true,
  });
  env.tab("Advanced");
  env.button("Remove connection").props.onPress();
  env.alerts.at(-1)!.buttons[1]!.onPress!();
  await env.harness.settle();
  assert.deepEqual(env.calls.at(-1), {
    method: "remove",
    args: ["existing-connection", false],
  });
  assert.match(env.text(), /remove only this service below/);
  env.button("Remove only this service").props.onPress();
  const tokenOnly = env.alerts.at(-1)!;
  assert.equal(tokenOnly.title, "Remove only this service?");
  assert.equal(tokenOnly.buttons[1]!.text, "Remove only this service");
  tokenOnly.buttons[1]!.onPress!();
  await env.harness.settle();
  assert.deepEqual(env.calls.at(-1), {
    method: "remove",
    args: ["existing-connection", true],
  });
  env.harness.unmount();
});

test("overview reads as label/value rows with the enable switch inline", () => {
  const env = setup();
  const row = (label: string) =>
    env.find((item) => item.type === "SettingsRow" && item.props.label === label);
  assert.equal(row("Status").props.value, "Connected");
  assert.equal(row("Last used").props.value, "Never");
  assert.equal(row("Granted permissions").props.value, "2 granted permissions");
  assert.equal(row("Connection enabled").props.accessory.type, "Switch");
  assert.equal(row("Refresh status").props.tone, "action");
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});

test("API-key status is honest and Refresh checks only the exact manageable connection", async () => {
  for (const state of [undefined, "rejected", "verified"]) {
    const env = setup({ row: { ...connection, credential_type: "api_key", credential_verification: state ? { state, reason_code: state === "rejected" ? "provider_forbidden" : "provider_accepted", can_check: true } : undefined } });
    const status = env.find(item => item.props.label === "Status");
    assert.equal(status.props.value, state === "verified" ? "Verified" : state === "rejected" ? "Rejected by provider" : "Saved, not verified");
    if (state === undefined) assert.match(env.text(), /You can try this saved connection in Chat/);
    assert.equal(env.calls.length, 0);
    env.button("Refresh status").props.onPress();
    await env.harness.settle();
    assert.deepEqual(env.calls, state ? [{ method: "checkCredential", args: [connection.id] }] : []);
    env.harness.unmount();
  }
});

test("read-only org viewers cannot trigger provider checks", async () => {
  const env = setup({ row: { ...connection, credential_type: "api_key", credential_source: { type: "org", org_id: "org", org_name: "Team", role: "viewer", allowed: true }, credential_verification: { state: "not_verified", reason_code: "not_checked", can_check: true } } });
  env.button("Refresh status").props.onPress();
  await env.harness.settle();
  assert.deepEqual(env.calls, []);
  env.harness.unmount();
});


test("service refresh, documentation, browser and clipboard actions do not register critical navigation guards", async () => {
  for (const label of [
    "Refresh status",
    "Read provider documentation",
    "Copy proxy address",
    "Edit advanced settings in Web",
  ]) {
    const env = setup({
      catalogEntry: {
        ...entry,
        documentation_url: "https://provider.example/docs",
      },
    });
    if (
      label === "Copy proxy address" ||
      label === "Edit advanced settings in Web"
    )
      env.tab("Advanced");
    const pending = deferred<void>();
    env.defer(pending.promise);
    env.button(label).props.onPress();
    await env.harness.settle();
    assert.equal(env.navigationDisabled(), false, label);
    pending.resolve();
    await env.harness.settle();
    env.harness.unmount();
  }
});

test("advanced handoff uses the exact connection and the current Web tab", async () => {
  for (const [label, tab, changes] of [
    ["Edit advanced settings in Web", "advanced", {}],
    ["View advanced settings in Web", "advanced", { can_edit_configuration: false }],
    ["View connection details in Web", "overview", { auto_connected: true }],
  ] as const) {
    const row = { ...connection, ...changes };
    const env = setup({ row });
    env.tab("Advanced");
    env.button(label).props.onPress();
    await env.harness.settle();
    assert.deepEqual(env.calls, [{ method: "connection", args: [row.id] }]);
    assert.deepEqual(env.browsers, [`https://nyxid.example/keys/${row.id}?tab=${tab}`]);
    env.harness.unmount();
  }
});

test("advanced handoff stops if edit access changes or the screen loses focus", async () => {
  const restricted = setup({ latest: { ...connection, can_edit_configuration: false } });
  restricted.tab("Advanced");
  restricted.button("Edit advanced settings in Web").props.onPress();
  await restricted.harness.settle();
  assert.match(restricted.text(), /Connection permissions changed/);
  assert.deepEqual(restricted.browsers, []);
  restricted.harness.unmount();

  const env = setup();
  const pending = deferred<void>();
  env.tab("Advanced");
  env.defer(pending.promise);
  env.button("Edit advanced settings in Web").props.onPress();
  env.blur();
  pending.resolve();
  await env.harness.settle();
  assert.deepEqual(env.browsers, []);
  env.harness.unmount();
});

test("service credential writes retain their critical guard until completion", async () => {
  const env = setup();
  const pending = deferred<void>();
  env.defer(pending.promise);
  env
    .find(
      (node) =>
        node.type === "Switch" &&
        node.props.accessibilityLabel === "Connection enabled",
    )
    .props.onValueChange(false);
  await env.harness.settle();
  assert.equal(env.navigationDisabled(), true);
  pending.resolve();
  await env.harness.settle();
  assert.equal(env.navigationDisabled(), false);
  env.harness.unmount();
});
