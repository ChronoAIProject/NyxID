import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { URL, fileURLToPath } from "node:url";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import { lightColors } from "../../theme/mobileTheme";
import { notificationSchema, type NotificationFilter } from "./notificationContracts";

type E = { type: unknown; props: Record<string, any> };
const nodes = (n: any): E[] =>
  n?.props ? [n, ...[n.props.children].flat(Infinity).flatMap(nodes)] : [];
const text = (n: any): string =>
  typeof n === "string" || typeof n === "number"
    ? String(n)
    : n?.props
      ? [n.props.children].flat(Infinity).map(text).join(" ")
      : "";
const C = `nyxa-${"a".repeat(32)}`;
const G = `nyxg-${"b".repeat(32)}`;
const T = "7f6b2b3c-1c4a-4c33-9d1e-0a1b2c3d4e5f";
const AS_OF = "2026-11-10T08:06:00Z";
const row = (id: string, overrides: Record<string, unknown>) =>
  notificationSchema.parse({
    id,
    kind: "agent_update",
    source: { type: "conversation", id: C },
    created_at: "2026-11-10T08:00:00Z",
    updated_at: "2026-11-10T08:05:00Z",
    ...overrides,
  });

function setup(options: {
  platform?: "ios" | "android";
  enabled?: boolean;
  cornerWindow?: boolean;
  pages?: unknown[];
  pending?: boolean;
  error?: Error;
  hasNextPage?: boolean;
  summary?: unknown;
  active?: boolean;
  online?: boolean;
  marking?: boolean;
} = {}) {
  const reads: unknown[] = [];
  const opened: unknown[] = [];
  const pushed: unknown[] = [];
  const filters: NotificationFilter[] = [];
  const fetched: string[] = [];
  const alerts: { text: string; onPress?: () => void }[][] = [];
  let headerOptions: any;
  let sheet: { options: any; select: (index: number) => void } | undefined;
  let epoch = 1;
  const h = hookHarness<E>({
    "../../components/workspace/WorkspaceLayoutContext": {WorkspaceCornerSensorContext:{value:options.cornerWindow ?? false}},
    "react/jsx-runtime": {
      Fragment: "Fragment",
      jsx: (type: unknown, props: unknown) => ({ type, props }),
      jsxs: (type: unknown, props: unknown) => ({ type, props }),
    },
    "expo-web-browser": { openBrowserAsync: async (url: string) => opened.push(url) },
    "react-native": {
      Alert: { alert: (_title: string, _message: undefined, buttons: typeof alerts[number]) => alerts.push(buttons) },
      ActionSheetIOS: { showActionSheetWithOptions: (options: any, select: (index: number) => void) => { sheet = { options, select }; } },
      Platform: { OS: options.platform ?? "ios" },
      Keyboard: { dismiss() {} },
      TextInput: "TextInput",
      ActivityIndicator: "ActivityIndicator",
      FlatList: "FlatList",
      Pressable: "Pressable",
      RefreshControl: "RefreshControl",
      View: "View",
      StyleSheet: { create: (v: unknown) => v, hairlineWidth: 0.5 },
    },
    "lucide-react-native": new Proxy({}, { get: (_t, name) => (name === "__esModule" ? false : String(name)) }),
    "../../app/WorkspaceHeader": {
      useOpenWorkspaceChat: () => (params: unknown) => opened.push(params),
      useWorkspaceBack: (props: any) => { headerOptions = props.options; },
      WorkspaceHeaderVisibility: "HeaderVisibility",
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
    "../../components/FloatingControl": { FloatingButton: "FloatingButton" },
    "../../components/DynamicTypeText": { DynamicTypeText: "Text" },
    "../../components/AgentAvatar": { AgentAvatar: "AgentAvatar", AgentAvatarStack: "AgentAvatarStack" },
    "../../components/ChannelPlatformGlyph": { ChannelPlatformGlyph: "ChannelPlatformGlyph" },
    "../../components/SegmentControl": { SegmentControl: "SegmentControl" },
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
    "../../components/settings/SettingsList": {
      SettingsGroup: "SettingsGroup",
      SettingsRow: "SettingsRow",
    },
    "../../components/workspace/WorkspaceUI": { Notice: "Notice", WorkspacePage: "WorkspacePage" },
    "../../hooks/usePullRefresh": {
      usePullRefresh: (refetch: () => unknown) => ({ refreshing: false, onRefresh: refetch }),
    },
    "../../lib/env": { firstPartyFrontendUrls: () => ["https://app.nyxid.test"] },
    "../../theme/ThemeContext": { useTheme: () => ({ colors: lightColors }) },
    "./useNotifications": {
      useNotificationRuntime: () => ({ active: options.active ?? true, online: options.online ?? true }),
      useNotificationsEnabled: () => options.enabled ?? true,
      useNotificationsLive: () => false,
      useNotificationFeed: (filter: NotificationFilter) => {
        filters.push(filter);
        return {
          data: options.pages ? { pages: options.pages } : undefined,
          isPending: options.pending ?? false,
          isError: !!options.error,
          error: options.error,
          hasNextPage: options.hasNextPage ?? false,
          isFetchingNextPage: false,
          fetchNextPage: () => {
            fetched.push(filter);
            return Promise.resolve();
          },
          refetch: () => Promise.resolve(),
        };
      },
      useNotificationSummary: () => ({ data: options.summary, refetch: () => Promise.resolve() }),
      useMarkNotificationsRead: () => ({ mutate: (scope: unknown) => reads.push(scope), isPending: options.marking ?? false }),
    },
  });
  const module = h.load(fileURLToPath(new URL("./NotificationsScreen.tsx", import.meta.url))) as Record<string, any>;
  const navigation = { goBack: () => {}, push: (...args: unknown[]) => pushed.push(args), setOptions: () => {} };
  // Our own function components (rows, chips) render inline so the tree holds real rows.
  const expand = (node: any): any => {
    if (Array.isArray(node)) return node.map(expand);
    if (!node || typeof node !== "object" || !("props" in node)) return node;
    if (typeof node.type === "function") return expand(node.type(node.props));
    const props = typeof node.props?.style === "function" ? { ...node.props, style: node.props.style({ pressed: false }) } : node.props;
    const children = expand(props?.children);
    const next = { ...node, props: { ...props, children } };
    if (next.props.ListEmptyComponent) next.props.ListEmptyComponent = expand(next.props.ListEmptyComponent);
    return next;
  };
  h.mount(() => expand(module.NotificationsScreen({ navigation, route: { params: undefined } })));
  const all = () => nodes(h.value());
  const list = () => all().find((n) => n.type === "FlatList")!;
  const renderedRows = () => (list().props.data as any[]).map((item) => expand(list().props.renderItem({ item })));
  const optionsButton = () => nodes(expand(headerOptions.headerRight())).find(n => n.props.testID === "notifications-options")!;
  const menuReadAction = () => {
    optionsButton().props.onPress();
    assert.ok(sheet);
    const current = sheet;
    return {
      label: current.options.options[0],
      enabled: !current.options.disabledButtonIndices.includes(0),
      onPress: () => current.select(0),
      cancel: () => current.select(1),
    };
  };
  return { h, module, all, list, renderedRows, reads, opened, pushed, filters, fetched, alerts, menuReadAction, optionsButton, options, changeEpoch: () => { epoch++; } };

}

test("the page leaves its title to the navigation header and shows filter labels without counts", () => {
  const x = setup({ summary: { unread_count: 123, needs_decision_count: 2 } });
  const page = x.all().find(n => n.type === "WorkspacePage")!;
  assert.equal(page.props.showHeading, false);
  const filters = x.all().find(n => n.type === "SegmentControl")!;
  assert.deepEqual(JSON.parse(JSON.stringify(filters.props.segments.slice(0, 2))), [
    { id: "all", label: "All" },
    { id: "needs_you", label: "Needs you" },
  ]);
  assert.equal(x.all().some(n => n.props.testID === "notification-bell"), false);
  x.h.unmount();
});

test("an open options menu cannot mark read after leaving the page, changing accounts, or starting a mutation", () => {
  for (const change of ["blur", "account", "pending", "offline", "unmount"] as const) {
    const x = setup({ pages: [{ items: [], as_of: AS_OF, next_cursor: null }], summary: { unread_count: 3 } });
    const action = x.menuReadAction();
    assert.equal(action.enabled, true);
    if (change === "blur") x.options.active = false;
    if (change === "pending") x.options.marking = true;
    if (change === "offline") x.options.online = false;
    if (change === "account") x.changeEpoch();
    if (change === "unmount") x.h.unmount();
    else x.h.render();
    action.onPress();
    assert.deepEqual(x.reads, [], change);
    if (change !== "unmount") x.h.unmount();
  }
});

test("search filters the loaded pages without marking anything read and clearing restores the feed", () => {
  const x = setup({ pages: [{ as_of: AS_OF, next_cursor: null, items: [
    row("match", { title: "Daily report", preview: "Booking verified", actor: { type: "automation", name: "Jolly A2" } }),
    row("other", { title: "Weekly summary" }),
  ] }] });
  const input = () => x.all().find(n => n.type === "TextInput")!;
  input().props.onChangeText("ＪＯＬＬＹ verified");
  x.h.flush();
  assert.deepEqual(Array.from(x.list().props.data, (item: any) => item.id), ["match"]);
  assert.deepEqual(x.reads, []);
  x.all().find(n => n.props.accessibilityLabel === "Clear notification search")!.props.onPress();
  x.h.flush();
  assert.equal(x.list().props.data.length, 2);
  x.h.unmount();
});

test("rows show title, preview, counts and unread state; tapping marks read and opens the thread", () => {
  const x = setup({
    pages: [
      {
        as_of: AS_OF,
        next_cursor: null,
        items: [
          row("n1", { kind: "chat_update", title: "Support chat", preview: "Thanks!", count: 3,
            source: { type: "channel_chat", id: C, channel_id: "ch", agent_id: "agent-one" } }),
          row("n2", { kind: "needs_decision", title: "Delete repo?", read: true, source: { type: "conversation", id: C } }),
          row("n3", { kind: "group_mention", read: true, source: { type: "group", id: G } }),
          row("n4", { kind: "automation_problem", title: "Digest", source: { type: "trigger", id: T } }),
        ],
      },
    ],
    summary: { unread_count: 2, needs_decision_count: 1, by_source: [], by_source_truncated: false },
  });
  const rows = x.renderedRows();
  assert.equal(rows.length, 4);
  const first = nodes(rows[0]);
  assert.ok(first.some((n) => n.type === "Text" && n.props.children === "Support chat"));
  assert.ok(first.some((n) => n.type === "Text" && n.props.children === "Thanks!"));
  assert.ok(first.some((n) => n.type === "Text" && n.props.children === "3 new"));
  assert.equal(first.some((n) => n.props.testID === "notification-unread-dot"), false);
  assert.equal(rows[0].props.accessibilityState.selected, true);
  assert.equal(rows[0].props.style[1].backgroundColor, lightColors.cardSoft);
  assert.match(rows[0].props.accessibilityLabel, /^Support chat, Thanks!, .*3 new, unread$/);
  const decision = nodes(rows[1]);
  assert.ok(decision.some((n) => n.type === "Text" && n.props.children === "Needs you"));
  assert.equal(decision.some((n) => n.props.testID === "notification-unread-dot"), false, "a seen card has no unread dot");
  rows[0].props.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.reads)), [{ ids: ["n1"] }]);
  assert.deepEqual(JSON.parse(JSON.stringify(x.opened)), [
    { conversationId: C, agentId: "agent-one", home: false, draft: false, openLatest: false },
  ]);
  rows[1].props.onPress();
  assert.equal(x.reads.length, 1, "an already-read row is not marked again");
  assert.equal(x.opened.length, 2);
  rows[2].props.onPress();
  rows[3].props.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.pushed)), [["GroupChat", { groupId: G }], ["AutomationDetail", { id: T }]]);
  assert.deepEqual(JSON.parse(JSON.stringify(x.reads.at(-1))), { ids: ["n4"] });
  x.h.unmount();
});

test("rows follow their canonical link: an organization bot's public transcript opens the agent's details, never a hidden thread", () => {
  const AGENT = "7c0f6a8e-2b2e-4a1a-9f1f-0d2c5a6b7c8d";
  const x = setup({
    pages: [
      {
        as_of: AS_OF,
        next_cursor: null,
        items: [
          row("n1", { kind: "chat_update", title: "Sales room",
            source: { type: "channel_chat", id: "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d", channel_id: "ch", agent_id: AGENT },
            url: `https://app.nyxid.test/assistant?agent=${AGENT}&details=channels` }),
          row("n2", { kind: "chat_update", title: "Elsewhere",
            source: { type: "channel_chat", id: "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d", channel_id: "ch", agent_id: AGENT },
            url: `https://evil.example/assistant?agent=${AGENT}&details=channels` }),
          row("n3", { kind: "needs_decision", source: { type: "conversation", id: C }, url: `https://app.nyxid.test/assistant?c=${C}&card=card-2` }),
          row("n4", { kind: "automation_problem", source: { type: "trigger", id: "legacy", agent_id: AGENT }, url: `https://app.nyxid.test/assistant/automations?agent=${AGENT}` }),
          row("n5", { kind: "group_mention", source: { type: "group", id: G }, url: `https://app.nyxid.test/assistant?c=${G}` }),
        ],
      },
    ],
    summary: { unread_count: 5, needs_decision_count: 1, by_source: [], by_source_truncated: false },
  });
  const rows = x.renderedRows();
  rows[0].props.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.pushed)), [["AgentDetail", { agentId: AGENT }]]);
  rows[1].props.onPress();
  assert.equal(x.pushed.length, 1, "a link on another origin opens nothing");
  assert.equal(x.opened.length, 0, "and the hidden thread id never becomes a chat target");
  assert.deepEqual(JSON.parse(JSON.stringify(x.reads)), [{ ids: ["n1"] }, { ids: ["n2"] }], "both taps still mark their row read");
  rows[2].props.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.opened)), [
    { conversationId: C, acknowledgementId: "card-2", home: false, draft: false, openLatest: false },
  ]);
  rows[3].props.onPress();
  rows[4].props.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.pushed.slice(1))), [["Automations", { agentId: AGENT }], ["GroupChat", { groupId: G }]]);
  x.h.unmount();
});

test("mark all read uses the server fence, filters re-query by kind and the end of the list loads more", () => {
  const x = setup({
    pages: [{ as_of: AS_OF, next_cursor: "more", items: [row("n1", {})] }],
    hasNextPage: true,
    summary: { unread_count: 1, needs_decision_count: 2, by_source: [], by_source_truncated: false },
  });
  const header = x.menuReadAction();
  assert.equal(header.label, "Mark all as read");
  assert.equal(header.enabled, true);
  header.onPress();
  assert.deepEqual(JSON.parse(JSON.stringify(x.reads)), [{ all: true, before: AS_OF }]);
  const segments = x.all().find((n) => n.type === "SegmentControl")!;
  assert.deepEqual(segments.props.segments.map((s: any) => s.label), ["All", "Needs you", "Automations", "Chats"]);
  assert.equal(segments.props.segments[1].count, undefined);
  assert.equal(segments.props.activeIndex, 0);
  segments.props.onPress(1);
  x.h.flush();
  assert.equal(x.filters.at(-1), "needs_you");
  assert.equal(x.all().find((n) => n.type === "SegmentControl")!.props.activeIndex, 1);
  // The agent_update row leaves Needs you empty while a cursor remains, so the
  // list walks on by itself once; the end of the list then asks for more.
  assert.deepEqual(x.fetched, ["needs_you"]);
  x.list().props.onEndReached();
  assert.deepEqual(x.fetched, ["needs_you", "needs_you"]);
  x.h.unmount();
  const none = setup({ pages: [{ as_of: AS_OF, next_cursor: null, items: [] }], summary: { unread_count: 0, needs_decision_count: 0, by_source: [], by_source_truncated: false } });
  assert.equal(none.menuReadAction().enabled, false, "nothing to mark");
  assert.ok(nodes(none.list().props.ListEmptyComponent).some((n) => n.type === "Text" && n.props.children === "You're all caught up."));
  assert.deepEqual(none.fetched, [], "an exhausted feed asks for nothing more");
  none.h.unmount();
});

test("the flag, loading and failures each have their own state, and resolved cards leave Needs you", () => {
  const off = setup({ enabled: false });
  const notice = nodes(off.list().props.ListEmptyComponent).find((n) => n.type === "Notice")!;
  assert.equal(notice.props.message, "Notifications are not available for this account yet.");
  off.h.unmount();
  const loading = setup({ pending: true });
  assert.ok(nodes(loading.list().props.ListEmptyComponent).some((n) => n.type === "SkeletonRows"));
  loading.h.unmount();
  const failed = setup({ error: new Error("Boom") });
  const empty = nodes(failed.list().props.ListEmptyComponent);
  assert.equal(empty.find((n) => n.type === "Notice")!.props.message, "Boom");
  assert.equal(empty.find((n) => n.type === "Notice")!.props.tone, "error");
  assert.ok(empty.some((n) => n.type === "SettingsRow" && n.props.label === "Retry"));
  failed.h.unmount();
  const pages = [
    { as_of: AS_OF, next_cursor: null, items: [
      row("n1", { kind: "needs_decision", resolved: true }),
      row("n2", { kind: "needs_decision", resolved: false }),
      row("n2", { kind: "needs_decision", resolved: false }),
    ] },
  ];
  const all = setup({ pages });
  assert.deepEqual(Array.from(all.list().props.data, (item: any) => item.id), ["n1", "n2"], "duplicates across pages collapse");
  const keep = all.module.notificationRows(pages, "needs_you");
  assert.deepEqual(Array.from(keep, (item: any) => item.id), ["n2"]);
  all.h.unmount();
});

test("an empty page with a cursor keeps paging on its own, stops on a repeated cursor and offers Load more, and ends only when exhausted", () => {
  const options: {
    pages: { as_of: string; next_cursor: string | null; items: unknown[] }[];
    hasNextPage: boolean;
    summary: unknown;
  } = {
    pages: [{ as_of: AS_OF, next_cursor: "p2", items: [] }],
    hasNextPage: true,
    summary: { unread_count: 1, needs_decision_count: 0, by_source: [], by_source_truncated: false },
  };
  const x = setup(options);
  x.h.flush();
  assert.deepEqual(x.fetched, ["all"], "the empty first page is followed automatically");
  const emptyNodes = () => nodes(x.list().props.ListEmptyComponent);
  assert.ok(emptyNodes().some((n) => n.type === "SkeletonRows" && n.props.accessibilityLabel === "Looking for updates"));
  assert.equal(emptyNodes().some((n) => n.type === "Text" && n.props.children === "You're all caught up."), false, "not exhausted yet");
  x.h.render();
  x.h.flush();
  assert.deepEqual(x.fetched, ["all"], "the same cursor is never followed twice");
  options.pages.push({ as_of: AS_OF, next_cursor: "p2", items: [] });
  x.h.render();
  x.h.flush();
  assert.deepEqual(x.fetched, ["all"], "an unchanged cursor stops the automatic walk");
  const loadMore = emptyNodes().find((n) => n.type === "SettingsRow" && n.props.label === "Load more");
  assert.ok(loadMore, "pagination stays reachable by hand");
  loadMore!.props.onPress();
  assert.deepEqual(x.fetched, ["all", "all"]);
  options.pages.push({ as_of: AS_OF, next_cursor: "p3", items: [] });
  x.h.render();
  x.h.flush();
  assert.deepEqual(x.fetched, ["all", "all", "all"], "a new cursor is followed again");
  options.pages.push({ as_of: AS_OF, next_cursor: null, items: [row("n9", { kind: "chat_update", title: "Found" })] });
  options.hasNextPage = false;
  x.h.render();
  x.h.flush();
  assert.equal(x.renderedRows().length, 1, "the visible row from a later page is reachable");
  assert.deepEqual(x.fetched, ["all", "all", "all"]);
  x.h.unmount();
  const hops = setup({ pages: [{ as_of: AS_OF, next_cursor: "c1", items: [] }], hasNextPage: true,
    summary: { unread_count: 0, needs_decision_count: 0, by_source: [], by_source_truncated: false } });
  assert.equal(hops.module.AUTO_EMPTY_PAGE_HOPS, 5);
  assert.equal(hops.module.nextEmptyPageHop("c6", ["c1", "c2", "c3", "c4", "c5"]), false, "the automatic walk is bounded");
  assert.equal(hops.module.nextEmptyPageHop("c2", ["c1"]), true);
  assert.equal(hops.module.nextEmptyPageHop(null, []), false);
  hops.h.unmount();
});

test("each notification kind renders the source avatar, corner badge and client-owned sentence", () => {
  const actor = { type: "agent", id: "researcher", name: "researcher", display_name: "Researcher", kind: "specialist" };
  const cases = [
    ["automation_result", "Morning digest finished", "automation"],
    ["automation_problem", "Morning digest failed", "automation"],
    ["needs_decision", "Researcher needs your decision in Launch plan", "agent"],
    ["agent_update", "Researcher reported back in Launch plan", "agent"],
    ["chat_update", "Researcher replied in Launch plan on Lark", "agent"],
    ["group_mention", "Researcher mentioned you in Launch plan", "crew"],
  ] as const;
  const x = setup({ pages: [{ as_of: AS_OF, next_cursor: null, items: cases.map(([kind, , avatar], i) => row(`source-${i}`, {
    kind, count: 3, preview: "The release checklist is ready.", platform: "lark",
    actor: avatar === "automation" ? { type: "automation", name: "Morning digest", id: T } : actor,
    participants: avatar === "crew" ? [actor, { ...actor, id: "writer", name: "Writer" }] : [],
    source: { type: avatar === "crew" ? "collaboration_group" : avatar === "automation" ? "trigger" : "conversation", id: C, label: "Launch plan", ...(avatar === "crew" ? { group_id: G } : {}) },
  })) }] });
  x.renderedRows().forEach((rendered, i) => {
    const [kind, sentence, avatar] = cases[i]!;
    const all = nodes(rendered);
    assert.ok(rendered.props.accessibilityLabel.startsWith(sentence));
    assert.ok(all.some((n) => n.props.testID === `notification-avatar-${avatar}`));
    assert.ok(all.some((n) => n.props.testID === `notification-badge-${kind}`));
    assert.ok(all.some((n) => n.type === "Text" && n.props.children === "3 new"));
    assert.equal(all.some((n) => n.props.testID === "notification-unread-dot"), false);
    if (kind === "automation_result") assert.ok(all.some((n) => n.type === "CircleCheck"));
    if (kind === "automation_problem") assert.ok(all.some((n) => n.type === "AlertTriangle"));
    if (avatar === "agent") assert.ok(all.some((n) => n.type === "AgentAvatar" && n.props.size === "lg" && n.props.agent.id === "researcher"));
    if (avatar === "crew") assert.ok(all.some((n) => n.type === "AgentAvatarStack" && n.props.agents.length === 2));
    if (kind === "chat_update") assert.ok(all.some((n) => n.type === "ChannelPlatformGlyph" && n.props.platform === "lark"));
  });
  x.h.unmount();
});

test("Android filters expose the server summary counts with their labels", () => {
  const x = setup({
    platform: "android",
    summary: {
      unread_count: 52,
      needs_decision_count: 0,
      by_kind: { automation_result: 46, chat_update: 6 },
    },
  });
  const filters = x.all().find((node) => node.type === "SegmentControl")!;
  assert.equal(filters.props.compact, true);
  assert.deepEqual(JSON.parse(JSON.stringify(filters.props.segments)), [
    { id: "all", label: "All", count: 52, accessibilityLabel: "All, 52" },
    { id: "needs_you", label: "Needs you" },
    { id: "automations", label: "Automations", count: 46, accessibilityLabel: "Automations, 46" },
    { id: "chats", label: "Chats", count: 6, accessibilityLabel: "Chats, 6" },
  ]);
  x.h.unmount();
});

test("Android distinguishes partial activity from exact decisions", () => {
  const x = setup({
    platform: "android",
    summary: { unread_count: 12, unread_count_truncated: true, needs_decision_count: 2,
      by_kind: { automation_result: 10 } },
  });
  const filters = x.all().find((node) => node.type === "SegmentControl")!;
  const [all, decisions, automations] = filters.props.segments;
  assert.equal(all.accessibilityLabel, "All, 12+");
  assert.equal(decisions.accessibilityLabel, "Needs you, 2");
  assert.equal(automations.accessibilityLabel, "Automations, 10+");
  x.h.unmount();
});

test("older activity can still be marked read when the sampled rows are hidden", () => {
  const x = setup({
    platform: "android",
    pages: [{ items: [], as_of: AS_OF, next_cursor: null }],
    summary: { unread_count: 0, unread_count_truncated: true, needs_decision_count: 0 },
  });
  assert.equal(x.optionsButton().props.disabled, false);
  x.h.unmount();
});

test("Android notification options open only while mark-all is available", () => {
  const x = setup({
    platform: "android",
    pages: [{ items: [], as_of: AS_OF, next_cursor: null }],
    summary: { unread_count: 0 },
  });
  const openOptions = x.optionsButton().props.onPress;
  assert.equal(x.optionsButton().props.disabled, true);
  openOptions();
  assert.equal(x.alerts.length, 0);

  x.options.summary = { unread_count: 2 };
  x.h.render();
  assert.equal(x.optionsButton().props.disabled, false, "only the global unread count matters");
  openOptions();
  assert.equal(x.alerts.length, 1);
  const buttons = x.alerts[0]!;
  assert.deepEqual(Array.from(buttons, button => button.text), ["Mark all as read", "Cancel"]);
  buttons[0]!.onPress!();
  assert.deepEqual(JSON.parse(JSON.stringify(x.reads)), [{ all: true, before: AS_OF }]);

  x.options.summary = { unread_count: 0 };
  x.h.render();
  assert.equal(x.optionsButton().props.disabled, true);
  openOptions();
  assert.equal(x.alerts.length, 1, "a delayed press cannot open an empty menu");
  x.h.unmount();
});

test("iOS filters omit unread counts and mark-all belongs to the header options", () => {
  const x = setup({ pages: [{ as_of: AS_OF, next_cursor: null, items: [] }], summary: { unread_count: 21, needs_decision_count: 3, by_source: [], by_kind: { automation_result: 2, automation_problem: 4, needs_decision: 3, agent_update: 5, chat_update: 6, group_mention: 1 } } });
  const segments = x.all().find((n) => n.type === "SegmentControl")!;
  for (const segment of segments.props.segments) {
    assert.equal("count" in segment, false);
  }
  const all = x.all();
  assert.equal(all.some(n => n.props.testID === "notifications-mark-all"), false);
  assert.equal(x.optionsButton().props.accessibilityLabel, "Notification options");
  x.h.unmount();
});

test("a Duo row grows with its text: two title lines and three body lines end in an ellipsis, the time always shows", () => {
  const x = setup({
    cornerWindow:true,
    pages: [
      {
        as_of: AS_OF,
        next_cursor: null,
        items: [
          row("n1", {
            kind: "automation_problem",
            title: "Simulator notification check failed",
            preview: "The assistant could not complete this turn. Try again.",
            source: { type: "trigger", id: T },
          }),
        ],
      },
    ],
    summary: { unread_count: 1, needs_decision_count: 0, by_source: [], by_source_truncated: false },
  });
  const [rendered] = x.renderedRows();
  const style = (n: E) => Object.assign({}, ...[n.props.style].flat(Infinity).filter(Boolean));
  const rowStyle = style(rendered!);
  // No fixed or capped height: the row is as tall as its text.
  assert.equal(rowStyle.height, undefined);
  assert.equal(rowStyle.maxHeight, undefined);
  assert.equal(rowStyle.alignItems, "flex-start", "the icon stays top-aligned");
  const texts = nodes(rendered).filter((n) => n.type === "Text");
  const title = texts.find((n) => text(n).includes("Simulator notification check failed"))!;
  assert.equal(title.props.numberOfLines, 2);
  assert.equal(title.props.ellipsizeMode, "tail");
  const body = texts.find((n) => n.props.children === "The assistant could not complete this turn. Try again.")!;
  assert.equal(body.props.numberOfLines, 3);
  assert.equal(body.props.ellipsizeMode, "tail");
  const time = nodes(rendered).find((n) => n.props.testID === "notification-time")!;
  assert.equal(time.props.numberOfLines, 1);
  assert.ok(text(time).length > 0);
  // The time may move to its own line but never shrinks away.
  assert.equal(style(time).flexShrink, 0);
  for (const n of texts) {
    assert.equal(style(n).height, undefined);
    assert.equal(n.props.adjustsFontSizeToFit, undefined);
  }
  assert.ok(x.optionsButton());
  x.h.unmount();
  // Live text-size changes re-measure every row (DynamicTypeText).
  const source = readFileSync(new URL("./NotificationsScreen.tsx", import.meta.url), "utf8");
  assert.match(source, /DynamicTypeText as Text/);
});


test("ordinary notifications retain the base title and preview scaling", () => {
  const x = setup({
    pages: [
      {
        as_of: AS_OF,
        next_cursor: null,
        items: [
          row("ordinary", {
            title: "Ordinary title",
            preview: "Ordinary preview",
          }),
        ],
      },
    ],
  });
  const [rendered] = x.renderedRows();
  const texts = nodes(rendered).filter((n) => n.type === "Text");
  assert.equal(
    texts.find((n) => text(n).includes("Ordinary title"))!.props.numberOfLines,
    3,
  );
  assert.equal(
    texts.find((n) => n.props.children === "Ordinary preview")!.props
      .numberOfLines,
    2,
  );
  assert.equal(x.all().some(n => n.props.testID === "notifications-mark-all"), false);
  x.h.unmount();
});
