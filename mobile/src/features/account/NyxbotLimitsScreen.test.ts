import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import { translateApp } from "../../i18n/appTranslation";
import * as limits from "./nyxbotLimits";

type Element = { type: unknown; props: Record<string, any> };
const elements = (node: Element): Element[] => [
  node,
  ...[node.props.children].flat(Infinity).flatMap((child) =>
    child && typeof child === "object" && "props" in child
      ? elements(child)
      : [],
  ),
];

function setup() {
  const original: limits.NyxbotLimits = {
    max_auto_continuations: 8,
    max_auto_continuations_limit: 32,
    max_live_subagents: 8,
    max_live_subagents_limit: 32,
    max_concurrent_subagent_turns: 3,
    max_concurrent_subagent_turns_limit: 8,
    max_group_handoffs: 6,
    max_group_handoffs_limit: 24,
    max_group_handoffs_per_hour: 60,
    max_group_handoffs_per_hour_limit: 600,
  };
  const query = {
    data: { ...original },
    isPending: false,
    isError: false,
    isFetching: false,
  };
  const sent: unknown[] = [];
  const client = {
    invalidateQueries: async () => {},
    cancelQueries: async () => {},
    setQueryData: (_key: unknown, data: limits.NyxbotLimits) => {
      query.data = data;
    },
  };
  const scope = Object.assign(() => true, {
    capture: () => ({ assertCurrent: () => {}, isCurrent: () => true }),
  });
  const jsx = (type: unknown, props: unknown) => ({ type, props });
  const harness = hookHarness<Element>({
    "react/jsx-runtime": { jsx, jsxs: jsx },
    "@react-navigation/native": { useIsFocused: () => true },
    "@tanstack/react-query": {
      useQuery: () => query,
      useQueryClient: () => client,
    },
    "../../app/WorkspaceHeader": { useWorkspaceBack: () => {} },
    "../../components/settings/SettingsList": {
      SettingsPage: "SettingsPage",
      SettingsGroup: "SettingsGroup",
      SettingsRow: "SettingsRow",
    },
    "../../components/workspace/WorkspaceUI": {
      Field: "Field",
      Notice: "Notice",
    },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: true }),
    },
    "../../i18n/LanguageProvider": {
      useAppLanguage: () => ({ t: translateApp }),
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => 1 },
    "./useAccountSecurityRefresh": {
      useAccountSecurityRefresh: () => scope,
    },
    "./nyxbotLimits": limits,
    "../../lib/api/http": {
      requestJson: async (
        _path: string,
        options: { method?: string; body?: Record<string, number> } = {},
      ) => {
        if (options.method === "PUT") {
          sent.push(options.body);
          return { ...query.data, ...options.body };
        }
        return query.data;
      },
    },
  });
  const { NyxbotLimitsScreen } = harness.load(
    fileURLToPath(new URL("./NyxbotLimitsScreen.tsx", import.meta.url)),
  ) as { NyxbotLimitsScreen: (props: unknown) => Element };
  harness.mount(() => NyxbotLimitsScreen({ navigation: { goBack() {} } }));
  const fields = () => elements(harness.value()).filter((node) => node.type === "Field");
  return {
    harness,
    sent,
    fields,
    change(index: number, value: string) {
      fields()[index]!.props.onChangeText(value);
      harness.flush();
    },
    refresh(patch: Partial<limits.NyxbotLimits>) {
      query.data = { ...query.data, ...patch };
      harness.render();
    },
    save: () => elements(harness.value()).find((node) => node.props.label === "Save limits")!,
  };
}

test("saving includes a newly edited refreshed field even when it equals an older snapshot", async () => {
  const x = setup();
  try {
    x.change(0, "9");
    x.refresh({ max_live_subagents: 10 });
    assert.equal(x.fields()[1]!.props.value, "10");
    x.change(1, "8");
    assert.equal(x.save().props.disabled, false);
    x.save().props.onPress();
    await x.harness.settle();
    assert.deepEqual(JSON.parse(JSON.stringify(x.sent)), [
      { max_auto_continuations: 9, max_live_subagents: 8 },
    ]);
    assert.equal(x.fields()[1]!.props.value, "8");
  } finally {
    x.harness.unmount();
  }
});

test("a dirty field keeps its original baseline and refuses concurrent changes", () => {
  const x = setup();
  try {
    x.change(1, "9");
    x.refresh({ max_live_subagents: 10 });
    assert.equal(x.fields()[1]!.props.value, "9");
    x.change(1, "11");
    assert.equal(x.save().props.disabled, true);
    assert.deepEqual(x.sent, []);
  } finally {
    x.harness.unmount();
  }
});

test("reverting a field makes it pristine before a later refresh and edit", async () => {
  const x = setup();
  try {
    x.change(1, "9");
    x.change(1, "8");
    assert.equal(x.save().props.disabled, true);
    x.refresh({ max_live_subagents: 10 });
    assert.equal(x.fields()[1]!.props.value, "10");
    x.change(1, "8");
    x.save().props.onPress();
    await x.harness.settle();
    assert.deepEqual(JSON.parse(JSON.stringify(x.sent)), [{ max_live_subagents: 8 }]);
  } finally {
    x.harness.unmount();
  }
});
