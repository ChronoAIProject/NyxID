import { setAppTranslationLanguage, translateApp } from "../../i18n/appTranslation";
import assert from "node:assert/strict";
import { URL, fileURLToPath } from "node:url";
import test from "node:test";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import * as contracts from "./agentContracts";
import type { AgentPermissions } from "./AgentPermissionsField";

type Element = { type: unknown; props: Record<string, any> };
type ApiCall = { method: string; args: unknown[] };
const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value));
const agent = contracts.agentSchema.parse({
  id: "agent-exact-7",
  kind: "specialist",
  name: "researcher",
  description: "Research documents",
  status: "idle",
  can_maintain: true,
  can_use: true,
  owner_kind: "person",
  services: ["github"],
  account_read: false,
  guest_access: { github: "read" },
});

function elements(root: Element): Element[] {
  return [
    root,
    ...[root.props.children]
      .flat(Infinity)
      .flatMap((child) =>
        child && typeof child === "object" && "props" in child
          ? elements(child)
          : [],
      ),
  ];
}

// Execute only the permission form wrapper, preserving a stable hook order.
// The permissions field remains mocked at the native presentation boundary.
function renderPermissionForm(root: Element): Element {
  if (
    typeof root.type === "function" &&
    ["AgentGrantsForm", "CreateAgentForm", "RememberForm"].includes(root.type.name)
  ) {
    return root.type(root.props);
  }
  const children = root.props.children;
  const renderChild = (child: unknown): unknown =>
    Array.isArray(child)
      ? child.map(renderChild)
      : child && typeof child === "object" && "props" in child
        ? renderPermissionForm(child as Element)
        : child;
  return { ...root, props: { ...root.props, children: renderChild(children) } };
}

function setup(
  creating = false,
  listing = false,
  options: {
    initialCreate?: boolean;
    createError?: string;
    memoryError?: string;
    online?: boolean;
    maxLiveSubagents?: number;
    listedAgents?: contracts.AssistantAgent[];
    onCreated?: (id: string) => void;
    onClose?: () => void;
    memory?: { id: string; text: string }[];
  } = {},
) {
  const calls: ApiCall[] = [];
  const translations: string[] = [];
  const alerts: Array<{
    title: string;
    buttons: Array<{ text: string; onPress?: () => void }>;
  }> = [];
  let guard: Record<string, any> = {};
  const edits: unknown[][] = [];
  const channelWebOpens: unknown[] = [];
  let latest = plain(agent);
  let routeAgentId = agent.id;
  const selectionsKept: string[] = [];
  const client = {
    invalidateQueries: async () => {
      calls.push({ method: "invalidate", args: [] });
    },
  };
  const harness = hookHarness<Element>({
    "../../i18n/LanguageProvider": { useAppLanguage: () => ({ t: (phrase: string, values?: Record<string, unknown>) => { translations.push(phrase); return translateApp(phrase, values); } }) },
    "./OrgGuestControls": { OrgGuestChannel: "OrgGuestChannel", OrgGuestGrantsAdoption: "OrgGuestGrantsAdoption" },
    "./useChannelWebHandoff": {
      canManageAgentChannels: (item: contracts.AssistantAgent) => item.can_maintain === true,
      useChannelWebHandoff: () => ({
        opening: false,
        openChannels: (target: unknown) => channelWebOpens.push(plain(target)),
      }),
    },
    "./AgentCollaborationPanel": {
      AgentCollaborationPanel: "AgentCollaborationPanel",
      AgentOperationControls: "AgentOperationControls",
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => 1 },
    "../../components/AgentAvatar": {
      AgentAvatar: "AgentAvatar",
      AgentAvatarStack: "AgentAvatarStack",
    },
    "react/jsx-runtime": {
      jsx: (type: unknown, props: unknown) => ({ type, props }),
      jsxs: (type: unknown, props: unknown) => ({ type, props }),
      Fragment: "Fragment",
    },
    "react-native": {
      ...Object.fromEntries(
        ["ActivityIndicator", "Pressable", "Text", "TextInput", "View"].map(
          (name) => [name, name],
        ),
      ),
      AppState: {
        currentState: "active",
        addEventListener: () => ({ remove: () => {} }),
      },
      Keyboard: { dismiss: () => {} },
      Alert: {
        alert: (
          title: string,
          _message: string,
          buttons: Array<{ text: string; onPress?: () => void }>,
        ) => alerts.push({ title, buttons }),
      },
      StyleSheet: { create: (styles: unknown) => styles },
    },
    "@react-navigation/native": { useIsFocused: () => true },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: options.online !== false }),
    },
    "@tanstack/react-query": {
      useQueryClient: () => client,
      useQuery: ({ queryKey }: { queryKey: string[] }) => ({
        isPending: false,
        isError: false,
        refetch: async () => {},
        data:
          queryKey[2] === "detail"
            ? { agent: { ...latest, id: queryKey[3] }, memory: options.memory ?? [], threads: [] }
            : queryKey[2] === "list"
              ? {
                  agents: options.listedAgents ?? [agent],
                  limits: {
                    max_live_subagents: options.maxLiveSubagents ?? 10,
                  },
                }
              : queryKey[2] === "grant-services"
                ? [
                    {
                      id: "connection-github",
                      slug: "github",
                      label: "GitHub",
                      executable: true,
                    },
                    {
                      id: "connection-docs",
                      slug: "documents",
                      label: "Documents",
                      executable: true,
                    },
                  ]
                : [],
      }),
    },
    "lucide-react-native": Object.fromEntries(
      ["Bot", "ChevronRight", "Search", "SlidersHorizontal", "Users", "X"].map(
        (name) => [name, name],
      ),
    ),
    "../../components/Skeleton": {
      SkeletonCards: "SkeletonCards",
      SkeletonRows: "SkeletonRows",
    },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(
      ["ActionButton", "Card", "Field", "Label", "Notice", "WorkspacePage"].map(
        (name) => [name, name],
      ),
    ),
    "../../lib/api/agentsApi": {
      agentsApi: {
        detail: async (id: string) => {
          calls.push({ method: "detail", args: [id] });
          return { agent: latest, memory: [], threads: [] };
        },
        grants: async (...args: unknown[]) => {
          calls.push({ method: "grants", args: plain(args) });
        },
        update: async (...args: unknown[]) => {
          calls.push({ method: "update", args: plain(args) });
        },
        destroy: async (...args: unknown[]) => {
          calls.push({ method: "destroy", args: plain(args) });
        },
        remember: async (...args: unknown[]) => {
          calls.push({ method: "remember", args });
          if (options.memoryError) throw new Error(options.memoryError);
        },
        forget: async (...args: unknown[]) => {
          calls.push({ method: "forget", args: plain(args) });
        },
        create: async (...args: unknown[]) => {
          calls.push({ method: "create", args: plain(args) });
          if (options.createError) throw new Error(options.createError);
          return { id: agent.id };
        },
      },
    },
    "../../lib/api/servicesApi": { servicesApi: {} },
    "../../app/WorkspaceHeader": {
      useWorkspaceBack: (value: Record<string, any>) => {
        guard = value;
      },
    },
    "../../theme/designTokens": { fonts: {} },
    "../../theme/ThemeContext": {
      useTheme: () => ({ colors: { primaryTone: {} } }),
    },
    "./agentContracts": contracts,
    "./AgentPermissionsField": {
      AgentPermissionsField: "AgentPermissionsField",
    },
    "../../components/workspace/WorkspaceSelectionField": {
      WorkspaceSelectionSheet: "WorkspaceSelectionSheet",
    },
    "../../components/settings/SettingsList": Object.fromEntries(
      [
        "SettingsGroup",
        "SettingsMenuRow",
        "SettingsPage",
        "SettingsRow",
        "SettingsTextField",
      ].map((name) => [name, name]),
    ),
    "../../lib/avatars/agentAvatarsFlag": { useAgentAvatarsEnabled: () => false },
    "./AgentProfileEditScreen": {
      agentProfileFieldTitle: (field: string, nyxbot?: boolean) =>
        field === "description" ? (nyxbot ? "Notes" : "Purpose") : field,
    },
  }, { Error });
  const { AgentsScreen } = harness.load(
    fileURLToPath(new URL("./AgentsScreen.tsx", import.meta.url)),
  ) as {
    AgentsScreen: (props: {
      onEditProfile?: (...args: unknown[]) => void;
      agentId?: string;
      initialCreate?: boolean;
      onCreated?: (id: string) => void;
      onSelectionKept?: (id: string) => void;
      onClose?: () => void;
    }) => Element;
  };
  harness.mount(() =>
    renderPermissionForm(
      AgentsScreen({
        agentId:
          creating || listing || options.initialCreate ? undefined : routeAgentId,
        initialCreate: options.initialCreate,
        onCreated: options.onCreated,
        onClose: options.onClose,
        onSelectionKept: (id) => {
          selectionsKept.push(id);
          routeAgentId = id;
          harness.render();
        },
        onEditProfile: (...args: unknown[]) => edits.push(args),
      }),
    ),
  );
  const all = () => elements(harness.value());
  const one = (predicate: (row: Element) => boolean) => {
    const rows = all().filter(predicate);
    assert.equal(rows.length, 1, "Expected one element");
    assert.ok(rows[0]);
    return rows[0];
  };
  const action = (label: string) =>
    one((row) => row.type === "ActionButton" && row.props.label === label);
  if (creating) {
    action("Create an agent").props.onPress();
    harness.flush();
  }
  return {
    harness,
    translations,
    calls,
    alerts,
    guard: () => guard,
    routeAgentId: () => routeAgentId,
    selectionsKept,
    selectAgent: (id: string) => {
      routeAgentId = id;
      latest = { ...latest, id };
      harness.render();
    },
    edits,
    channelWebOpens,
    all,
    one,
    action,
    field: () => one((row) => row.type === "AgentPermissionsField"),
    latest: (patch: Partial<contracts.AssistantAgent>) => {
      latest = { ...latest, ...patch };
    },
  };
}

test("agent details opens its channel tab and targets the selected bot connection", () => {
  const state = setup();
  const row = (label: string) =>
    state.one((node) => node.type === "SettingsRow" && node.props.label === label);
  row("Manage channels on the web").props.onPress();
  state.latest({
    channels: [
      { id: "telegram-connection", platform: "telegram", bot_label: "QA Telegram", status: "pending" },
      { id: "slack-connection", platform: "slack", bot_label: "QA Slack", status: "active" },
    ],
  });
  state.harness.render();
  row("QA Slack").props.onPress();
  assert.deepEqual(state.channelWebOpens, [
    { agentId: agent.id },
    { agentId: agent.id, connectionId: "slack-connection" },
  ]);
  state.latest({ can_maintain: false });
  state.harness.render();
  assert.equal(row("QA Slack").props.onPress, undefined);
});

test("the permissions form returns successful save and submits the exact changed grants", async () => {
  const state = setup();
  const permissions: AgentPermissions = {
    services: ["github", "documents"],
    account_read: true,
    guest_access: { github: "all", documents: "use" },
  };
  const result = await state.field().props.onSave(permissions);
  state.harness.flush();
  assert.equal(result, true);
  assert.deepEqual(state.calls, [
    { method: "detail", args: [agent.id] },
    {
      method: "grants",
      args: [
        agent.id,
        {
          services: ["github", "documents"],
          account_read: true,
          guest_access: { github: "all" },
        },
      ],
    },
    { method: "invalidate", args: [] },
  ]);
});

test("concurrent permission changes, revoked maintenance and destroyed state return false without writing grants", async () => {
  for (const patch of [
    { services: ["github", "other-access"] },
    { can_maintain: false },
    { status: "destroyed" as const },
  ]) {
    const state = setup();
    state.latest(patch);
    const result = await state
      .field()
      .props.onSave({ ...plain(agent), services: ["documents"] });
    state.harness.flush();
    assert.equal(result, false);
    assert.deepEqual(state.calls, [{ method: "detail", args: [agent.id] }]);
    assert.ok(state.field().props.saveError);
  }
});

test("creation permission confirmation updates only the local draft until Create agent", async () => {
  const state = setup(true);
  const result = await state.field().props.onSave({
    services: ["documents"],
    account_read: true,
    guest_access: {},
  });
  state.harness.flush();
  assert.equal(result, true);
  assert.equal(state.calls.length, 0);
  assert.deepEqual(plain(state.field().props.value), {
    services: ["documents"],
    account_read: true,
    guest_access: {},
  });
  state
    .one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    )
    .props.onChange({ name: "researcher", description: "Review documents" });
  state.harness.flush();
  assert.equal(state.action("Create agent").props.disabled, false);
  state.action("Create agent").props.onPress();
  await state.harness.settle();
  const creates = state.calls.filter((call) => call.method === "create");
  assert.equal(creates.length, 1);
  assert.deepEqual(creates[0]!.args, [
    {
      name: "researcher",
      display_name: "",
      description: "Review documents",
      persona: "",
      services: ["documents"],
      account_read: true,
    },
  ]);
});

test("the direct create route opens the real form and reports its created agent only after saving", async () => {
  const created: string[] = [];
  const state = setup(false, false, {
    initialCreate: true,
    onCreated: (id) => created.push(id),
  });
  state
    .one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    )
    .props.onChange({ name: "researcher", description: "Review documents" });
  state.harness.flush();
  assert.equal(state.action("Create agent").props.disabled, false);
  state.action("Create agent").props.onPress();
  assert.deepEqual(created, []);
  await state.harness.settle();
  assert.equal(
    state.calls.filter((call) => call.method === "create").length,
    1,
  );
  assert.ok(state.calls.some((call) => call.method === "invalidate"));
  assert.deepEqual(created, [agent.id]);
});

test("a new agent draft confirms Back and protects outer drawer dismissal", async () => {
  let closed = 0;
  const state = setup(false, false, {
    initialCreate: true,
    onClose: () => closed++,
  });
  state
    .one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    )
    .props.onChange({ name: "unfinished" });
  state.harness.flush();
  assert.equal(state.guard().active, true);
  assert.equal(state.guard().discardOnClose.title, "Discard new agent?");
  state.guard().onBack();
  assert.equal(closed, 0);
  assert.equal(state.alerts[0]!.title, "Discard new agent?");
  state.alerts[0]!.buttons.find(
    (button) => button.text === "Discard",
  )?.onPress?.();
  await state.harness.settle();
  assert.equal(closed, 1);
  assert.equal(state.calls.length, 0);
});

test("a direct new agent draft stays editable offline but cannot submit", async () => {
  const state = setup(false, false, { initialCreate: true, online: false });
  state
    .one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    )
    .props.onChange({ name: "researcher", description: "Review documents" });
  state.harness.flush();
  assert.equal(state.action("Create agent").props.disabled, true);
  state.action("Create agent").props.onPress();
  await state.harness.settle();
  assert.equal(state.calls.length, 0);
  assert.equal(state.guard().discardOnClose.title, "Discard new agent?");
});

test("a direct new agent draft stays editable at the personal limit without calling create", async () => {
  const state = setup(false, false, {
    initialCreate: true,
    maxLiveSubagents: 1,
  });
  const profile = () =>
    state.one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    );
  profile().props.onChange({
    name: "researcher",
    description: "Review documents",
  });
  await state.field().props.onSave({
    services: ["documents"],
    account_read: true,
    guest_access: {},
  });
  state.harness.flush();
  assert.equal(profile().props.disabled, false);
  assert.equal(state.action("Create agent").props.disabled, true);
  state.action("Create agent").props.onPress();
  await state.harness.settle();
  assert.equal(state.calls.length, 0);
  assert.equal(profile().props.value.name, "researcher");
  assert.equal(profile().props.value.description, "Review documents");
  assert.deepEqual(plain(state.field().props.value), {
    services: ["documents"],
    account_read: true,
    guest_access: {},
  });
  assert.equal(state.guard().discardOnClose.title, "Discard new agent?");
});

test("agent filters open in a sheet and apply only after confirmation", () => {
  const state = setup(false, true);
  const filter = () =>
    state.one((row) => row.props.accessibilityLabel === "Filter agents");
  const sheet = () =>
    state.one((row) => row.type === "WorkspaceSelectionSheet");
  filter().props.onPress();
  state.harness.flush();
  assert.deepEqual(plain(sheet().props.value), []);
  sheet().props.onClose();
  state.harness.flush();
  assert.equal(filter().props.accessibilityState.selected, false);
  filter().props.onPress();
  state.harness.flush();
  sheet().props.onChange(["destroyed"]);
  sheet().props.onClose();
  state.harness.flush();
  assert.equal(filter().props.accessibilityState.selected, true);
  filter().props.onPress();
  state.harness.flush();
  assert.deepEqual(plain(sheet().props.value), ["destroyed"]);
  assert.equal(state.calls.length, 0);
});

test("shared specialists do not consume the owner's personal creation limit", () => {
  const state = setup(false, false, {
    initialCreate: true,
    maxLiveSubagents: 1,
    listedAgents: [{ ...agent, share_role: "user" }],
  });
  state
    .one(
      (row) =>
        typeof row.type === "function" && row.type.name === "ProfileFields",
    )
    .props.onChange({ name: "new-specialist", description: "Personal work" });
  state.harness.flush();
  assert.equal(state.action("Create agent").props.disabled, false);
  state.harness.unmount();
});

test("agent details retain their actual name and personal or organization ownership heading", () => {
  const state = setup();
  const page = () =>
    state.one(
      (row) =>
        typeof row.type === "function" &&
        row.type.name === "AgentIdentityHeader",
    );
  assert.equal(page().props.title, "researcher");
  assert.equal(page().props.subtitle, "Personal agent");
  state.latest({
    display_name: "Research specialist",
    owner_kind: "org",
    owner_name: "Design review",
    org_role: "admin",
  });
  state.harness.render();
  assert.equal(page().props.title, "Research specialist");
  assert.equal(page().props.subtitle, "Design review · admin");
  state.latest({
    owner_kind: "person",
    owner_name: "Teammate",
    share_role: "manager",
  });
  state.harness.render();
  assert.equal(page().props.subtitle, "Teammate · shared manager");
  assert.ok(
    state.one(
      (row) =>
        row.type === "Notice" &&
        row.props.message.startsWith("Shared Manager access"),
    ),
  );
  state.harness.unmount();
});

const row = (state: ReturnType<typeof setup>, label: string) =>
  state.one((item) => item.type === "SettingsRow" && item.props.label === label);

test("profile values are label/value rows that open their focused edit pages", () => {
  const state = setup();
  assert.equal(row(state, "Handle").props.value, "@researcher");
  assert.equal(row(state, "Purpose").props.value, "Research documents");
  assert.equal(row(state, "Display name").props.value, "None");
  for (const label of ["Handle", "Display name", "Purpose", "Personality and tone"])
    row(state, label).props.onPress();
  assert.deepEqual(plain(state.edits), [
    [agent.id, "name"],
    [agent.id, "display_name"],
    [agent.id, "description"],
    [agent.id, "persona"],
  ]);
  assert.equal(
    state.all().some((item) => item.type === "Field"),
    false,
    "the detail page has no inline profile fields",
  );
  state.latest({ can_maintain: false });
  state.harness.render();
  assert.equal(row(state, "Handle").props.onPress, undefined);
  assert.equal(row(state, "Confirmation mode").props.value, "Follow workspace");
  assert.equal(
    state.all().some((item) => item.type === "SettingsMenuRow"),
    false,
  );
  state.harness.unmount();
});

test("confirmation mode is one pop-up menu row that saves the choice with live conflict checks", async () => {
  const state = setup();
  const menu = () =>
    state.one(
      (item) =>
        item.type === "SettingsMenuRow" &&
        item.props.label === "Confirmation mode",
    );
  assert.equal(menu().props.value, "workspace");
  assert.deepEqual(
    plain(menu().props.options.map((option: { label: string }) => option.label)),
    [
      "Follow workspace",
      "NyxMode · sensitive actions",
      "Ask · every change",
      "Autopilot",
    ],
  );
  menu().props.onChange("workspace");
  await state.harness.settle();
  assert.equal(state.calls.length, 0, "re-choosing the current mode is a no-op");
  menu().props.onChange("autopilot");
  await state.harness.settle();
  assert.deepEqual(
    state.calls.filter((call) => call.method !== "invalidate"),
    [
      { method: "detail", args: [agent.id] },
      {
        method: "update",
        args: [agent.id, { access_mode_override: "autopilot" }],
      },
    ],
  );
  const conflicted = setup();
  const stale = conflicted.one(
    (item) => item.type === "SettingsMenuRow",
  ).props.onChange;
  conflicted.latest({ access_mode_override: "nyxmode" });
  stale("ask_every_time");
  await conflicted.harness.settle();
  assert.deepEqual(conflicted.calls, [{ method: "detail", args: [agent.id] }]);
  assert.ok(
    conflicted
      .all()
      .some(
        (item) =>
          item.type === "Notice" && /changed elsewhere/.test(item.props.message),
      ),
  );
});

test("destroy and forget remain behind explicit confirmations", async () => {
  const state = setup(false, false, {
    memory: [{ id: "note-1", text: "Prefers summaries" }],
  });
  const destroy = row(state, "Destroy Agent");
  assert.equal(destroy.props.destructive, true);
  assert.equal(destroy.props.centered, true);
  destroy.props.onPress();
  assert.equal(state.calls.length, 0);
  assert.match(state.alerts[0]!.title, /Destroy/);
  state.alerts[0]!.buttons.find((button) => button.text === "Destroy")!.onPress!();
  await state.harness.settle();
  assert.deepEqual(state.calls[0], { method: "destroy", args: [agent.id] });
  const memory = setup(false, false, {
    memory: [{ id: "note-1", text: "Prefers summaries" }],
  });
  row(memory, "Prefers summaries").props.onPress();
  assert.equal(memory.calls.length, 0);
  assert.equal(memory.alerts[0]!.title, "Forget this memory?");
  memory.alerts[0]!.buttons.find((button) => button.text === "Forget")!.onPress!();
  await memory.harness.settle();
  assert.deepEqual(memory.calls[0], {
    method: "forget",
    args: [agent.id, "note-1"],
  });
});


test("a refused starting grant keeps the create draft and exits saving without a partial agent", async () => {
  const created: string[] = [];
  const reason = "Validation error: Unknown service or no access: revoked-service";
  const state = setup(false, false, {initialCreate: true, createError: reason, onCreated: id => created.push(id)});
  await state.field().props.onSave({services:["revoked-service"],account_read:false,guest_access:{}});
  state.harness.flush();
  state.one(row => typeof row.type === "function" && row.type.name === "ProfileFields")
    .props.onChange({name:"researcher",description:"Keep this draft"});
  state.harness.flush();
  state.action("Create agent").props.onPress();
  await state.harness.settle();
  assert.deepEqual(created, []);
  assert.deepEqual(plain(state.field().props.value).services, ["revoked-service"]);
  assert.equal(state.action("Create agent").props.disabled, false);
  assert.ok(elements(state.harness.value()).some(row => row.props.message === reason));
});

test("nonblank memory drafts guard Back and dismissal with Keep editing and Discard", () => {
  const env = setup(false, false, { onClose: () => {} });
  const input = () =>
    env.one(
      (row) =>
        row.type === "SettingsTextField" &&
        row.props.accessibilityLabel === "Add a memory",
    );
  input().props.onChangeText("   ");
  env.harness.flush();
  assert.equal(env.guard().discardOnClose, undefined);
  input().props.onChangeText("Remember this draft");
  env.harness.flush();
  assert.equal(env.guard().active, true);
  assert.equal(env.guard().discardOnClose.title, "Discard memory draft?");
  env.guard().onBack();
  assert.equal(env.alerts.at(-1)?.title, "Discard memory draft?");
  assert.deepEqual(
    plain(env.alerts.at(-1)?.buttons.map((button) => button.text)),
    ["Keep editing", "Discard"],
  );
  env.alerts.at(-1)?.buttons[0]?.onPress?.();
  env.harness.flush();
  assert.equal(input().props.value, "Remember this draft");
  env.alerts.at(-1)?.buttons[1]?.onPress?.();
  env.harness.flush();
  assert.equal(env.guard().discardOnClose, undefined);
});

test("Remember success clears the memory draft guard, failure keeps it, and switching agents requires discarding drafts", async () => {
  for (const memoryError of [undefined, "Could not save memory"]) {
    const env = setup(false, false, { memoryError });
    const input = () =>
      env.one(
        (row) =>
          row.type === "SettingsTextField" &&
          row.props.accessibilityLabel === "Add a memory",
      );
    input().props.onChangeText("A memory draft");
    env.harness.flush();
    env
      .one(
        (row) => row.type === "SettingsRow" && row.props.label === "Remember",
      )
      .props.onPress();
    await env.harness.settle();
    assert.equal(input().props.value, memoryError ? "A memory draft" : "");
    assert.equal(!!env.guard().discardOnClose, !!memoryError);
    input().props.onChangeText("Another draft");
    env.harness.flush();
    env.selectAgent("different-agent");
    assert.equal(input().props.value, "Another draft");
    assert.equal(env.alerts.at(-1)?.title, "Discard memory draft?");
    env.alerts.at(-1)?.buttons.find(button => button.text === "Discard")?.onPress?.();
    env.harness.flush();
    assert.equal(input().props.value, "");
    assert.equal(env.guard().discardOnClose, undefined);
  }
});

test("mounted agentId changes keep the memory owner until Discard and ignore stale switch alerts", () => {
  const env = setup();
  const input = () =>
    env.one(
      (row) =>
        row.type === "SettingsTextField" &&
        row.props.accessibilityLabel === "Add a memory",
    );
  input().props.onChangeText("Keep this agent's draft");
  env.harness.flush();
  env.selectAgent("second-agent");
  const first = env.alerts.at(-1)!;
  assert.equal(first.title, "Discard memory draft?");
  first.buttons.find((button) => button.text === "Keep editing")?.onPress?.();
  env.harness.flush();
  assert.equal(input().props.value, "Keep this agent's draft");
  assert.ok(env.guard().discardOnClose);
  assert.equal(env.routeAgentId(), agent.id, "Keep editing resyncs the route to the memory owner");
  assert.deepEqual(env.selectionsKept, [agent.id]);
  const alertCount = env.alerts.length;
  env.selectAgent("second-agent");
  assert.equal(env.alerts.length, alertCount + 1, "opening the same link prompts again");
  env.selectAgent("third-agent");
  first.buttons.find((button) => button.text === "Discard")?.onPress?.();
  first.buttons.find((button) => button.text === "Keep editing")?.onPress?.();
  env.harness.flush();
  assert.deepEqual(env.selectionsKept, [agent.id], "a stale alert cannot resync a newer link");
  assert.equal(
    input().props.value,
    "Keep this agent's draft",
    "an old alert cannot switch the newer requested agent",
  );
  env.alerts
    .at(-1)
    ?.buttons.find((button) => button.text === "Discard")
    ?.onPress?.();
  env.harness.flush();
  assert.equal(input().props.value, "");
  assert.equal(env.guard().discardOnClose, undefined);
  assert.equal(env.routeAgentId(), "third-agent", "Discard keeps the requested route");
  row(env, "Handle").props.onPress();
  assert.deepEqual(env.edits.at(-1), ["third-agent", "name"], "Discard selects the requested agent");
  env.harness.unmount();
});

test("personal agent channel row explains retained Discord draining without a retry control", () => {
  const state = setup();
  state.latest({ channels: [{ id: "discord", bot_label: "Shop", platform: "discord", status: "active", gateway_native_activation: "gateway_native_draining" }] });
  const rows = elements(state.harness.render());
  const row = rows.find((r) => r.props.label === "Shop");
  assert.ok(row);
  assert.match(row.props.detail, /Discord intake is paused/);
  assert.match(row.props.detail, /cannot bypass/);
  assert.ok(!rows.some((r) => /Retry native/.test(r.props.label ?? "")));
});


test("personal channel slugs bypass translation", () => {
  for (const platform of ["x", "lark", "discord"]) {
    const state = setup();
    state.latest({ channels: [{ id: platform, bot_label: "Plain slug", platform, status: "active" }] });
    const rows = elements(state.harness.render());
    assert.equal(rows.find((r) => r.props.label === "Plain slug")?.props.detail, platform);
    assert.ok(!state.translations.includes(platform));
  }
});


test("NyxBot profile status follows the language while the account name stays verbatim", (t) => {
  const state = setup();
  t.after(state.harness.unmount);
  t.after(() => setAppTranslationLanguage("en"));
  state.latest({ kind: "nyxbot", name: "NyxBot", status: "idle", memory_count: 14 });
  for (const [language, status] of [["zh-CN", "空闲"], ["zh-TW", "閒置"]] as const) {
    setAppTranslationLanguage(language);
    state.harness.render();
    const heading = state.one(row => typeof row.type === "function" && row.type.name === "AgentIdentityHeader");
    const identity = (heading.type as (props: typeof heading.props) => Element)(heading.props);
    const labels = elements(identity).map(node => node.props.children).filter(value => typeof value === "string");
    assert.ok(labels.some(value => value.includes("@NyxBot") && value.includes(status)), labels.join(" | "));
  }
});
