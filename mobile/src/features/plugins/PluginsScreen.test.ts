import { translate, type TranslationValues } from "../../i18n/translate";
import type { Language } from "../../i18n/language";
import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import { renderSegmentControl } from "../../components/SegmentControl.testHarness";
import {
  connectionAuthLabel,
  connectionState,
  deriveConnectorItems,
  matchesPluginQuery,
} from "./pluginConnectors";
import * as designTokens from "../../theme/designTokens";
import type {
  CatalogEntry,
  ServiceConnection,
} from "../services/serviceContracts";

type Element = { type: unknown; props: Record<string, any> };
type QueryOptions = {
  queryKey: unknown[];
  enabled: boolean;
  queryFn: (context: { signal: AbortSignal }) => Promise<unknown>;
};

function elements(root: Element): Element[] {
  if (typeof root.type === "function") return elements(root.type(root.props));
  // Settings rows carry brand icons and controls outside their children.
  const children = [
    root.props.children,
    root.props.leading,
    root.props.accessory,
  ];
  if (root.type === "SectionList") {
    children.push(
      root.props.ListHeaderComponent,
      root.props.ListFooterComponent,
    );
    if (!root.props.sections.length)
      children.push(root.props.ListEmptyComponent);
    for (const section of root.props.sections)
      children.push(
        root.props.renderSectionHeader({ section }),
        section.data.map((item: unknown, index: number) =>
          root.props.renderItem({ item, index, section }),
        ),
        root.props.renderSectionFooter({ section }),
      );
  }
  if (root.type === "FlatList") {
    children.push(
      root.props.ListHeaderComponent,
      root.props.ListFooterComponent,
      root.props.data.length
        ? root.props.data.map((item: unknown, index: number) =>
            root.props.renderItem({ item, index }),
          )
        : root.props.ListEmptyComponent,
    );
  }
  return [
    root,
    ...children
      .flat(Infinity)
      .flatMap((child) =>
        child && typeof child === "object" && "props" in child
          ? elements(child)
          : [],
      ),
  ];
}

function text(root: Element): string {
  return [root.props.children]
    .flat(Infinity)
    .map((child) =>
      child && typeof child === "object" && "props" in child
        ? text(child)
        : typeof child === "string" || typeof child === "number"
          ? String(child)
          : "",
    )
    .join("");
}

const github: CatalogEntry = {
  slug: "api-github",
  name: "GitHub",
  description: "Issues and source code",
  service_type: "http",
  auth_method: "bearer",
  auth_key_name: "Authorization",
  requires_credential: true,
  requires_gateway_url: false,
  provider_type: "oauth2",
};
const cloudflare: CatalogEntry = {
  ...github,
  slug: "api-cloudflare",
  name: "Cloudflare",
  description: "DNS and websites",
};
const slack: CatalogEntry = {
  ...github,
  slug: "api-slack",
  name: "Slack",
  description: "Team messages",
};
const personal: ServiceConnection = {
  id: "github-personal",
  label: "Personal GitHub",
  slug: "github-proxy",
  catalog_service_slug: github.slug,
  credential_type: "oauth2",
  is_active: true,
  auto_connected: false,
  status: "active",
  credential_source: { type: "personal" },
};
const dnsPersonal: ServiceConnection = {
  ...personal,
  id: "cloudflare-personal",
  label: "Personal Cloudflare",
  catalog_service_slug: cloudflare.slug,
};
const dnsWork: ServiceConnection = {
  ...dnsPersonal,
  id: "cloudflare-work",
  label: "Work Cloudflare",
  credential_source: {
    type: "org",
    org_id: "org-opaque",
    org_name: "Work",
    role: "admin",
    allowed: true,
  },
};

test("Added rows render catalog brand slugs for suffixed production instances even before catalog loads", () => {
  const slugs = ["api-github", "api-notion", "api-google-workspace"];
  const view = setup({
    connections: slugs.map((slug, index) => ({
      ...personal,
      id: `production-key-${index}`,
      slug: `${slug}-${index + 2}`,
      catalog_service_slug: slug,
    })),
    catalog: [],
  });
  assert.deepEqual(
    view
      .all()
      .filter((row) => row.type === "ServiceIcon")
      .map((row) => row.props.slug),
    slugs,
  );
  view.connector("service:api-github");
  assert.equal(
    view.all().find((row) => row.type === "ServiceIcon")?.props.slug,
    "api-github",
  );
  view.harness.unmount();
});

function setup({
  connections = [personal, dnsPersonal, dnsWork],
  catalog = [github, cloudflare, slack],
  connected = true,
  language = "en",
}: {
  connections?: ServiceConnection[];
  catalog?: CatalogEntry[];
  connected?: boolean;
  language?: Language;
} = {}) {
  const calls: { method: string; args: unknown[] }[] = [];
  const queries = new Map<string, QueryOptions>();
  let back: { active: boolean; onBack: () => void; defaultRole?: string };
  let focused = true;
  let online = connected;
  let currentLanguage = language;
  let foreground: (state: string) => void = () => {};
  const record =
    (method: string) =>
    (...args: unknown[]) => {
      calls.push({ method, args });
    };
  const response = (data: unknown, name: string) => ({
    data,
    isPending: false,
    isFetching: false,
    isError: false,
    fetchStatus: "idle" as "idle" | "fetching" | "paused",
    error: undefined as Error | undefined,
    refetch: record(`refetch-${name}`),
  });
  const states = {
    plugins: response(connections, "plugins"),
    catalog: response(catalog, "catalog"),
  };
  const navigation = {
    push: record("push"),
    setOptions: record("setOptions"),
  };
  const openChat = record("openChat");
  const links = {
    create: async (...args: unknown[]) => {
      record("createLink")(...args);
      return { connect_url: "https://web.test/connect/nyx_clk_demo" };
    },
  };
  const mocks: Record<string, unknown> = {
    "expo-web-browser": {
      openBrowserAsync: async (href: string) => record("openBrowser")(href),
    },
    "../assistant/AssistantLinkContext": {
      AssistantLinkContext: {
        value: (href: string) => {
          record("openLink")(href);
          return true;
        },
      },
    },
    "../../lib/env": {
      firstPartyFrontendUrls: () => ["https://web.test"],
      getFrontendUrl: () => "https://web.test",
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => 1 },
    "../../lib/api/connectLinksApi": { connectLinksApi: links },
    "../../components/workspace/WorkspaceSelectionField": {
      WorkspaceSelectionSheet: "WorkspaceSelectionSheet",
    },
    "../../i18n/LanguageProvider": {
      useAppLanguage: () => {
        const renderedLanguage = currentLanguage;
        return {
          t: (phrase: string, values?: TranslationValues) =>
            translate(renderedLanguage, phrase, values),
        };
      },
    },
    "react/jsx-runtime": {
      jsx: (type: unknown, props: unknown) => ({ type, props }),
      jsxs: (type: unknown, props: unknown) => ({ type, props }),
      Fragment: "Fragment",
    },
    "react-native": {
      ...Object.fromEntries(
        [
          "ActivityIndicator",
          "FlatList",
          "SectionList",
          "Pressable",
          "ScrollView",
          "Text",
          "TextInput",
          "View",
        ].map((name) => [name, name]),
      ),
      AppState: {
        currentState: "active",
        addEventListener: (_: string, callback: typeof foreground) => {
          foreground = callback;
          return { remove: () => {} };
        },
      },
      Keyboard: { dismiss: record("dismissKeyboard") },
      StyleSheet: { create: (styles: unknown) => styles, hairlineWidth: 0.5 },
    },
    "@react-navigation/native": {
      useNavigation: () => navigation,
      useIsFocused: () => focused,
    },
    "@tanstack/react-query": {
      useQuery: (options: QueryOptions) => {
        const name = options.queryKey.at(-1) as keyof typeof states;
        queries.set(name, options);
        return states[name];
      },
    },
    "lucide-react-native": Object.fromEntries(
      ["ArrowRight", "Plus", "RefreshCw", "Search", "X"].map((name) => [
        name,
        name,
      ]),
    ),
    "../../components/settings/SettingsList": {
      SettingsGroup: "SettingsGroup",
      SettingsRow: "SettingsRow",
    },
    "../../app/WorkspaceHeader": {
      useOpenWorkspaceChat: () => openChat,
      useWorkspaceBack: (options: typeof back) => {
        back = options;
      },
    },
    "../../components/ServiceIcon": { ServiceIcon: "ServiceIcon" },
    "../../components/SegmentControl": {
      SegmentControl: renderSegmentControl,
    },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(
      ["Notice", "WorkspacePage"].map((name) => [name, name]),
    ),
    "../../lib/api/servicesApi": {
      servicesApi: {
        pluginConnections: record("pluginConnections"),
        catalog: record("catalog"),
      },
    },
    "../../theme/designTokens": designTokens,
    "../../theme/ThemeContext": { useTheme: () => ({ colors: {} }) },
    "../services/serviceContracts": {
      validateBrowserUrl: (url: string) => url,
      connectionOwner: (connection: ServiceConnection) =>
        connection.credential_source?.type === "org" ? "Work" : "Personal",
    },
    "./pluginConnectors": {
      connectionAuthLabel,
      connectionState,
      deriveConnectorItems,
      matchesPluginQuery,
    },
    "./PluginSkills": { PluginSkills: "PluginSkills" },
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
    "../../components/OfflineBanner": { OfflineBanner: "OfflineBanner" },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: online }),
    },
  };
  const harness = hookHarness<Element>(mocks);
  // The real pull-refresh hook runs on the harness's React.
  mocks["../../hooks/usePullRefresh"] = harness.load(
    fileURLToPath(new URL("../../hooks/usePullRefresh.ts", import.meta.url)),
  );
  const { PluginsScreen } = harness.load(
    fileURLToPath(new URL("./PluginsScreen.tsx", import.meta.url)),
  ) as { PluginsScreen: (props?: unknown) => Element };
  const screenProps: { connectorId?: string } = {};
  harness.mount(() => PluginsScreen(screenProps));
  const all = () => elements(harness.flush());
  const find = (predicate: (element: Element) => boolean) => {
    const result = all().find(predicate);
    assert.ok(result, "Expected a Plugins control");
    return result;
  };
  return {
    harness,
    connector: (id?: string) => {
      screenProps.connectorId = id;
      harness.render();
    },
    calls,
    links,
    states,
    queries,
    all,
    back: () => back,
    list: () => find((item) => item.type === "SectionList").props,
    added: () =>
      find((item) => item.type === "SectionList")
        .props.sections.find(
          (section: { key: string }) => section.key === "added",
        )
        ?.data.flat() ?? [],
    discover: () =>
      find((item) => item.type === "SectionList")
        .props.sections.find(
          (section: { key: string }) => section.key === "discover",
        )
        ?.data.flat() ?? [],
    texts: () => all().map(text).join("\n"),
    control: (label: string) =>
      find(
        (item) =>
          item.props.accessibilityLabel === label || item.props.label === label,
      ),
    tab: (title: string) =>
      find(
        (item) =>
          item.props.accessibilityRole === "tab" && text(item) === title,
      ),
    focused: (value: boolean) => {
      focused = value;
      harness.render();
    },
    online: (value: boolean) => {
      online = value;
      harness.render();
    },
    foreground: (value: boolean) => {
      foreground(value ? "active" : "background");
      harness.flush();
    },
    language: (value: Language) => {
      currentLanguage = value;
      harness.render();
    },
    unmount: () => harness.unmount(),
  };
}

const names = (items: readonly { name: string }[]) =>
  Array.from(items, (item) => item.name);

test("automatic credentials cannot enter the mobile management picker or counts", () => {
  const env = setup({
    connections: [
      { ...personal, id: "auto-github", auto_connected: true },
      { ...dnsPersonal, is_active: false },
      { ...dnsWork, id: "auto-dns", auto_connected: true },
    ],
  });
  try {
    assert.equal(env.added().length, 1);
    assert.equal(
      env.control("Manage Cloudflare, Disabled · 1 connection").props.badge,
      "Disabled",
    );
    assert.deepEqual(Array.from(env.added()[0].manageKeyIds), [dnsPersonal.id]);
    assert.equal(env.added()[0].disabled, true);
    env.connector("service:api-cloudflare");
    assert.ok(env.control("Personal Cloudflare"));
    assert.ok(
      !env.all().some((node) => node.props.label === "Work Cloudflare"),
    );
    env.connector();
    assert.deepEqual(names(env.discover()), ["Slack"]);
  } finally {
    env.unmount();
  }
});

test("Connectors presents Connected, Models and Browse in one searchable catalog", () => {
  const env = setup();
  try {
    assert.equal(env.list().accessibilityLabel, "Connectors");
    assert.deepEqual(
      env
        .all()
        .filter((node) => node.type === "ServiceIcon")
        .map((node) => node.props.slug),
      ["api-github", "api-cloudflare", "api-slack"],
    );
    assert.deepEqual(names(env.added()), ["GitHub", "Cloudflare"]);
    assert.deepEqual(names(env.discover()), ["Slack"]);
    assert.match(env.texts(), /Connected[\s\S]*Models[\s\S]*Browse/);
    for (const title of ["Connected", "Models", "Browse"]) {
      assert.ok(
        env
          .all()
          .some(
            (node) =>
              node.props.accessibilityRole === "header" && text(node) === title,
          ),
      );
    }
    assert.deepEqual(
      env
        .all()
        .filter((item) => item.props.accessibilityRole === "tab")
        .map(text),
      ["Connectors", "Skills"],
    );
    assert.equal(
      env.calls.some((call) => call.method === "push"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("one search filters both Added and Discover and explains an empty section", () => {
  const env = setup();
  try {
    env.control("Search connectors").props.onChangeText("DNS");
    assert.deepEqual(names(env.added()), ["Cloudflare"]);
    assert.deepEqual(names(env.discover()), []);
    assert.doesNotMatch(env.texts(), /Browse/);
    env.control("Search connectors").props.onChangeText("slack");
    assert.deepEqual(names(env.added()), []);
    assert.deepEqual(names(env.discover()), ["Slack"]);
    assert.doesNotMatch(env.texts(), /No connected services yet/);
    env.control("Search connectors").props.onChangeText("unfindable");
    assert.match(env.texts(), /No plugins match this search/);
    env.control("Clear connector search").props.onPress();
    assert.equal(env.control("Search connectors").props.value, "");
    assert.equal(env.added().length, 2);
  } finally {
    env.unmount();
  }
});

test("single connections, grouped connections, and catalog services retain their distinct routes", async () => {
  const env = setup();
  try {
    env.control("Manage GitHub, Connected · 1 connection").props.onPress();
    const single = env.calls.filter((call) => call.method === "push").at(-1)!;
    assert.equal(single.args[0], "ServiceSetup");
    assert.equal(
      (single.args[1] as { connectionId: string }).connectionId,
      personal.id,
    );
    env.control("Manage Cloudflare, Connected · 2 connections").props.onPress();
    env.harness.flush();
    const groupPage = env.calls
      .filter((call) => call.method === "push")
      .at(-1)!;
    assert.equal(groupPage.args[0], "PluginConnections");
    env.connector((groupPage.args[1] as { connectorId: string }).connectorId);
    assert.equal(env.back().defaultRole, "back");
    env.control("Work Cloudflare").props.onPress();
    const grouped = env.calls.filter((call) => call.method === "push").at(-1)!;
    assert.equal(grouped.args[0], "ServiceSetup");
    assert.equal(
      (grouped.args[1] as { connectionId: string }).connectionId,
      dnsWork.id,
    );
    env.connector();
    env.harness.flush();
    assert.equal(env.back().defaultRole, "menu");
    env.control("Connect Slack, OAuth").props.onPress();
    const setup = env.calls.at(-1)!;
    assert.equal(setup.args[0], "ServiceSetup");
    assert.equal(
      (setup.args[1] as { catalogSlug: string }).catalogSlug,
      slack.slug,
    );
    assert.equal(
      env.calls.some((call) => call.method === "createLink"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("a restricted organization sibling stays visible in the picker without overriding personal credential health", () => {
  const env = setup({
    connections: [
      {
        ...dnsPersonal,
        credential_type: "api_key",
        credential_verification: {
          state: "verified",
          reason_code: "provider_accepted",
          can_check: false,
        },
      },
      {
        ...dnsWork,
        credential_type: "api_key",
        credential_source: {
          type: "org",
          org_id: "work",
          org_name: "Work",
          role: "viewer",
          allowed: false,
        },
        credential_verification: {
          state: "rejected",
          reason_code: "provider_forbidden",
          can_check: false,
        },
      },
    ],
  });
  try {
    const group = env.control("Manage Cloudflare, Verified · 2 connections");
    group.props.onPress();
    env.connector("service:api-cloudflare");
    assert.equal(env.control("Personal Cloudflare").props.value, "Verified");
    assert.equal(env.control("Work Cloudflare").props.value, "Restricted");
    env.control("Work Cloudflare").props.onPress();
    assert.equal(
      (env.calls.at(-1)?.args[1] as { connectionId: string }).connectionId,
      dnsWork.id,
    );
  } finally {
    env.unmount();
  }
});

test("a specialized non-model service opens its native catalog setup by slug", () => {
  const entry = {
    ...slack,
    name: "AWS Cost Explorer",
    slug: "aws-cost-explorer",
    auth_method: "aws_sigv4",
    provider_type: null,
  };
  const env = setup({ connections: [], catalog: [entry] });
  try {
    env.control("AWS Cost Explorer").props.onPress();
    const route = env.calls.at(-1)!;
    assert.equal(route.args[0], "ServiceSetup");
    assert.equal(
      (route.args[1] as { catalogSlug: string }).catalogSlug,
      entry.slug,
    );
    assert.equal(
      env.calls.some((call) => call.method === "createLink"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("an empty Added library points at Discover without automatically connecting a service", () => {
  const env = setup({ connections: [] });
  try {
    assert.equal(env.added().length, 0);
    assert.match(env.texts(), /No connected services yet\./);
    assert.equal(env.discover().length, 3);
    assert.equal(
      env.calls.some((call) => call.method === "push"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("a failed connections read fails closed with absent or stale cached connections", () => {
  for (const keepStaleData of [false, true]) {
    const env = setup();
    try {
      Object.assign(env.states.plugins, {
        data: keepStaleData ? env.states.plugins.data : undefined,
        isError: true,
        error: new Error("Connections unavailable"),
      });
      env.harness.render();
      assert.equal(env.discover().length, 0);
      assert.equal(
        env
          .all()
          .some((item) =>
            String(item.props.accessibilityLabel).startsWith("Connect GitHub"),
          ),
        false,
      );
      env.control("Retry loading plugins").props.onPress();
      assert.deepEqual(
        env.calls
          .filter((call) => call.method.startsWith("refetch-"))
          .map((call) => call.method),
        ["refetch-plugins", "refetch-catalog"],
      );
    } finally {
      env.unmount();
    }
  }
});

test("ready inventory stays manageable while the provider catalog is pending or failed", () => {
  for (const state of ["pending", "failed", "failed with cached catalog"]) {
    const env = setup({ catalog: [{ ...github, inference: {} }] });
    try {
      Object.assign(env.states.catalog, {
        data:
          state === "failed with cached catalog"
            ? env.states.catalog.data
            : undefined,
        isPending: state === "pending",
        isError: state !== "pending",
        error:
          state === "pending" ? undefined : new Error("Catalog unavailable"),
      });
      env.harness.render();
      const row = env.control(env.added()[0].name);
      assert.equal(row.props.disabled, false);
      row.props.onPress();
      assert.equal(env.calls.at(-1)?.args[0], "ServiceSetup");
      assert.equal(env.control("Add a model connection").props.disabled, true);
      assert.deepEqual(names(env.discover()), []);
      assert.match(
        env.texts(),
        state === "pending"
          ? /Loading service catalog/
          : /catalog could not be confirmed/,
      );
      env.control("Search connectors").props.onChangeText("unknown");
      assert.doesNotMatch(
        env.texts(),
        /No plugins match|No services available/,
      );
    } finally {
      env.unmount();
    }
  }
});

test("an empty catalog offers custom model setup and an empty Browse section", () => {
  const env = setup({ catalog: [] });
  try {
    assert.match(env.texts(), /Browse[\s\S]*No services available/);
    const model = env.control("Add a model connection");
    assert.equal(model.props.disabled, false);
    model.props.onPress();
    const sheet = env
      .all()
      .find((node) => node.type === "WorkspaceSelectionSheet")!;
    assert.deepEqual(
      Array.from(
        sheet.props.options,
        (option: { label: string }) => option.label,
      ),
      ["Custom OpenAI-compatible endpoint"],
    );
  } finally {
    env.unmount();
  }
});

test("manual platform bindings open native management and platform services retain default credential choice", async () => {
  const env = setup({
    connections: [
      {
        ...personal,
        credential_binding: "platform",
        can_edit_configuration: false,
      },
    ],
    catalog: [github, { ...slack, platform_key: { available: true } }],
  });
  try {
    env
      .control("Manage GitHub, Platform credential · 1 connection")
      .props.onPress();
    const route = env.calls.at(-1)!;
    assert.equal(route.args[0], "ServiceSetup");
    assert.equal(
      (route.args[1] as { connectionId: string }).connectionId,
      personal.id,
    );
    env.control("Connect Slack, Platform key").props.onPress();
    const setup = env.calls.at(-1)!;
    assert.equal(setup.args[0], "ServiceSetup");
    assert.deepEqual(JSON.parse(JSON.stringify(setup.args[1])), {
      catalogSlug: slack.slug,
      preferPlatformKey: true,
    });
  } finally {
    env.unmount();
  }
});

test("pending or failed keys keep the independent model provider picker available", () => {
  for (const isError of [false, true]) {
    const env = setup({
      catalog: [
        { ...slack, slug: "private-model", inference: {}, name: "Demo model" },
      ],
    });
    try {
      Object.assign(env.states.plugins, {
        data: undefined,
        isPending: !isError,
        isError,
        error: isError ? new Error("Connections unavailable") : undefined,
      });
      env.harness.render();
      const card = env.control("Add a model connection");
      assert.equal(card.props.disabled, false);
      card.props.onPress();
      const sheet = env
        .all()
        .find((node) => node.type === "WorkspaceSelectionSheet");
      assert.equal(sheet?.props.disabled, false);
      assert.equal(sheet?.props.options[0].label, "Demo model");
    } finally {
      env.unmount();
    }
  }
});

test("a rejected connection link shows a visible error and the same card can retry", async () => {
  const env = setup({ connections: [dnsWork] });
  try {
    const create = env.links.create;
    env.links.create = async () => ({
      connect_url: "https://other.test/connect/nyx_clk_demo",
    });
    env.control("Connect your own Cloudflare").props.onPress();
    await env.harness.settle();
    assert.equal(
      env.all().find((node) => node.type === "Notice")?.props.message,
      "Could not create connection link",
    );
    assert.equal(
      env.calls.some((call) => call.method === "openLink"),
      false,
    );
    env.links.create = create;
    env.control("Connect your own Cloudflare").props.onPress();
    await env.harness.settle();
    assert.equal(
      env.all().some((node) => node.type === "Notice"),
      false,
    );
    assert.ok(env.calls.some((call) => call.method === "openLink"));
  } finally {
    env.unmount();
  }
});

test("disabled services remain manageable in Added and never appear in Discover", () => {
  const env = setup({ connections: [{ ...personal, is_active: false }] });
  try {
    assert.equal(env.added()[0].status, "Disabled");
    env.control("Manage GitHub, Disabled · 1 connection").props.onPress();
    assert.equal(env.calls.filter((call) => call.method === "push").length, 1);
    assert.equal(
      env.discover().some((item: { name: string }) => item.name === "GitHub"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("Skills switches to the agent-scoped manager and connector queries pause when inactive", () => {
  const env = setup();
  try {
    env.tab("Skills").props.onPress();
    env.harness.flush();
    assert.equal(
      env.all().some((item) => item.type === "PluginSkills"),
      true,
    );
    assert.equal(
      env.all().some((item) => item.type === "SectionList"),
      false,
    );
    env.tab("Connectors").props.onPress();
    assert.equal(env.list().accessibilityLabel, "Connectors");
    env.focused(false);
    assert.equal(env.queries.get("plugins")?.enabled, false);
    assert.equal(env.queries.get("catalog")?.enabled, false);
    env.focused(true);
    env.foreground(false);
    assert.equal(env.queries.get("plugins")?.enabled, false);
    env.foreground(true);
    assert.equal(env.queries.get("plugins")?.enabled, true);
  } finally {
    env.unmount();
  }
});

test("native rows show connector identity, state and count and omit the general browser footer", () => {
  const env = setup({
    connections: [personal, { ...dnsPersonal, status: "failed" }],
  });
  try {
    assert.ok(env.control("Manage GitHub, Connected · 1 connection"));
    assert.ok(env.control("Manage Cloudflare, Needs attention · 1 connection"));
    assert.ok(env.control("Connect Slack, OAuth"));
    const row = env.control("Manage GitHub, Connected · 1 connection");
    assert.equal(row.type, "SettingsRow");
    assert.equal(row.props.detail, "Personal · OAuth · 1 connection");
    assert.equal(row.props.accessibilityHint, "Issues and source code");
    assert.equal(
      env.control("Connect Slack, OAuth").props.detail,
      slack.description,
    );
    assert.equal(env.list().ListFooterComponent, undefined);
  } finally {
    env.unmount();
  }
});

test("model providers and organization connections start personal setup and custom endpoints enter advanced setup", async () => {
  const model = {
    ...slack,
    slug: "private-model",
    inference: {},
    name: "Demo models",
  };
  const env = setup({ catalog: [cloudflare, model], connections: [dnsWork] });
  try {
    env.control("Connect your own Cloudflare").props.onPress();
    await env.harness.settle();
    env.control("Search connectors").props.onChangeText(model.name);
    env.control("Add a model connection").props.onPress();
    const sheet = env
      .all()
      .find((node) => node.type === "WorkspaceSelectionSheet")!;
    assert.deepEqual(
      Array.from(sheet.props.options, (option: any) => option.label),
      ["Demo models", "Custom OpenAI-compatible endpoint"],
    );
    sheet.props.onChange([model.slug]);
    await env.harness.settle();
    const requests = env.calls.filter((call) => call.method === "createLink");
    assert.deepEqual(
      requests.map((call) => [
        call.args[0],
        (call.args[3] as { personal: boolean }).personal,
      ]),
      [
        [cloudflare.slug, true],
        [model.slug, true],
      ],
    );
    sheet.props.onChange([sheet.props.options[1].value]);
    await env.harness.settle();
    assert.equal(
      env.calls.find((call) => call.method === "openBrowser")?.args[0],
      "https://web.test/keys?tab=services&action=add-service",
    );
  } finally {
    env.unmount();
  }
});

test("SSH uses advanced setup with its catalog slug and stale hosted link responses cannot open after leaving", async () => {
  const env = setup({
    catalog: [
      cloudflare,
      { ...github, service_type: "ssh", slug: "shell", name: "Demo SSH" },
    ],
    connections: [dnsWork],
  });
  try {
    env.control("Advanced setup Demo SSH, SSH").props.onPress();
    await env.harness.settle();
    assert.equal(
      env.calls.find((call) => call.method === "openBrowser")?.args[0],
      "https://web.test/keys?tab=services&action=add-service&slug=shell",
    );
    let finish!: () => void;
    env.links.create = async () => {
      await new Promise<void>((resolve) => {
        finish = resolve;
      });
      return { connect_url: "https://web.test/connect/nyx_clk_demo" };
    };
    env.control("Connect your own Cloudflare").props.onPress();
    env.focused(false);
    finish();
    await env.harness.settle();
    assert.equal(
      env.calls.some((call) => call.method === "openLink"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("first load shows a skeleton of connector rows, not a spinner", () => {
  const env = setup();
  try {
    Object.assign(env.states.plugins, { data: undefined, isPending: true });
    env.harness.render();
    const skeleton = env.all().find((node) => node.type === "SkeletonRows");
    assert.equal(skeleton?.props.accessibilityLabel, "Loading plugins");
    assert.equal(
      env.all().some((node) => node.type === "ActivityIndicator"),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("background refetches never show the pull or Refresh spinner; the user's own refresh does", async () => {
  const env = setup();
  try {
    Object.assign(env.states.plugins, { isFetching: true });
    Object.assign(env.states.catalog, { isFetching: true });
    env.harness.render();
    assert.equal(env.list().refreshing, false);
    assert.equal(
      env.all().some((node) => node.type === "ActivityIndicator"),
      false,
    );
    let finish!: () => void;
    env.states.plugins.refetch = (() =>
      new Promise<void>((resolve) => {
        finish = resolve;
      })) as never;
    env.harness.render();
    env.list().onRefresh();
    env.harness.flush();
    assert.equal(env.list().refreshing, true);
    assert.equal(
      env.all().some((node) => node.type === "ActivityIndicator"),
      true,
    );
    finish();
    await env.harness.settle();
    assert.equal(env.list().refreshing, false);
  } finally {
    env.unmount();
  }
});

test("offline cold loads show reconnection guidance instead of an endless pending skeleton", async () => {
  const env = setup({ connected: false });
  try {
    for (const state of Object.values(env.states))
      Object.assign(state, {
        data: undefined,
        isPending: true,
        fetchStatus: "paused",
      });
    env.harness.render();
    assert.equal(env.queries.get("plugins")?.enabled, false);
    assert.equal(env.queries.get("catalog")?.enabled, false);
    assert.equal(
      env.all().some((row) => row.type === "SkeletonRows"),
      false,
    );
    assert.equal(
      env.all().some((row) => row.type === "OfflineBanner"),
      true,
    );
    assert.match(env.texts(), /Reconnect to load/);
    assert.doesNotMatch(
      env.texts(),
      /No connectors added yet|All available connectors are already added/,
    );
    assert.equal(env.control("Refresh plugins").props.disabled, true);
    env.list().onRefresh();
    env.foreground(false);
    env.foreground(true);
    await env.harness.settle();
    assert.equal(env.list().refreshing, false);
    assert.equal(
      env.calls.some((call) => call.method.startsWith("refetch-")),
      false,
    );
  } finally {
    env.unmount();
  }
});

test("offline connectors retain cached rows even when the missing catalog remains pending", () => {
  const env = setup({ connected: false });
  try {
    Object.assign(env.states.catalog, {
      data: undefined,
      isPending: true,
      fetchStatus: "paused",
    });
    env.harness.render();
    assert.deepEqual(names(env.added()), [
      "Personal GitHub",
      "Personal Cloudflare",
    ]);
    assert.ok(env.control("Search connectors"));
    assert.equal(
      env.all().some((row) => row.type === "SkeletonRows"),
      false,
    );
    assert.match(
      env.all().find((row) => row.type === "OfflineBanner")?.props.subtitle,
      /cached/i,
    );
  } finally {
    env.unmount();
  }
});

test("reconnecting enables normal queries and refresh without replaying offline refreshes", async () => {
  const env = setup({ connected: false });
  try {
    for (const state of Object.values(env.states))
      Object.assign(state, {
        data: undefined,
        isPending: true,
        fetchStatus: "paused",
      });
    env.harness.render();
    env.list().onRefresh();
    await env.harness.settle();
    assert.equal(
      env.calls.some((call) => call.method.startsWith("refetch-")),
      false,
    );
    env.online(true);
    assert.equal(env.queries.get("plugins")?.enabled, true);
    assert.equal(env.queries.get("catalog")?.enabled, true);
    assert.equal(
      env.all().some((row) => row.type === "OfflineBanner"),
      false,
    );
    Object.assign(env.states.plugins, {
      data: [personal],
      isPending: false,
      fetchStatus: "idle",
    });
    Object.assign(env.states.catalog, {
      data: [github, slack],
      isPending: false,
      fetchStatus: "idle",
    });
    env.harness.render();
    assert.deepEqual(names(env.added()), ["GitHub"]);
    assert.deepEqual(names(env.discover()), ["Slack"]);
    env.list().onRefresh();
    await env.harness.settle();
    assert.deepEqual(
      env.calls
        .filter((call) => call.method.startsWith("refetch-"))
        .map((call) => call.method),
      ["refetch-plugins", "refetch-catalog"],
    );
  } finally {
    env.unmount();
  }
});

test("offline connector management does not claim an uncached connection was removed", () => {
  const env = setup({ connected: false });
  try {
    for (const state of Object.values(env.states))
      Object.assign(state, {
        data: undefined,
        isPending: true,
        fetchStatus: "paused",
      });
    env.connector("service:api-github");
    assert.equal(
      env.all().some((row) => row.type === "OfflineBanner"),
      true,
    );
    const group = env.all().find((row) => row.type === "SettingsGroup");
    assert.match(group?.props.footer, /Reconnect/);
    assert.doesNotMatch(group?.props.footer, /no longer/);
    assert.equal(env.control("Refresh plugins").props.disabled, true);
  } finally {
    env.unmount();
  }
});

test("offline connector guidance follows app language changes without refreshing cached data", () => {
  const env = setup({ connected: false, language: "zh-CN" });
  try {
    assert.equal(
      env.all().find((row) => row.type === "OfflineBanner")?.props.subtitle,
      "正在显示缓存的插件。重新联网后可刷新。",
    );
    env.language("zh-TW");
    assert.equal(
      env.all().find((row) => row.type === "OfflineBanner")?.props.subtitle,
      "正在顯示快取的外掛。重新連線後可重新整理。",
    );
    assert.deepEqual(names(env.added()), ["GitHub", "Cloudflare"]);
    assert.equal(
      env.calls.some((call) => call.method.startsWith("refetch-")),
      false,
    );
  } finally {
    env.unmount();
  }
});
