import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { ApiError } from "../../lib/api/ApiError";
import type {
  WebhookDelivery,
  WebhookDeliveryHistory,
} from "../../lib/api/automationWebhookDeliveriesTransport";
import { hookHarness } from "../assistant/assistantHookTestHarness";

type Element = { type: unknown; props: Record<string, any> };
type AlertAction = { text: string; onPress: () => void };
type HarnessScreen = (props: {
  navigation: { isFocused: () => boolean };
  route: { params: { id: string } };
}) => { type: (props: Element["props"]) => Element; props: Element["props"] };

function nodes(root: Element): Element[] {
  const children = [root.props.children].flat(Infinity);
  return [
    root,
    ...children.flatMap((child) =>
      child && typeof child === "object" && "props" in child
        ? nodes(child)
        : [],
    ),
  ];
}

const triggerId = "edeb649c-c1bc-4811-a57b-af7f5debaf4c";
const delivery: WebhookDelivery = {
  event_id: "retained-event",
  status: "failed",
  attempts: 1,
  last_status_code: 503,
  replay_available: true,
  created_at: "2026-12-08T02:00:00Z",
  updated_at: "2026-12-08T02:00:00Z",
};
const history: WebhookDeliveryHistory = {
  webhook: {
    trigger_label: "QA Webhook",
    destination_origin: "https://receiver.example.test",
    revision: 123,
    can_redeliver: true,
  },
  deliveries: [delivery],
  page: 1,
  per_page: 20,
  total: 1,
};

function mountHistory({
  latest = history,
  postError,
}: {
  latest?: WebhookDeliveryHistory;
  postError?: Error;
} = {}) {
  let data = history;
  let actions: AlertAction[] = [];
  let alertMessage = "";
  const requests: Array<{ path: string; method: string; body?: unknown }> = [];
  const jsx = (type: unknown, props: Element["props"]) => ({ type, props });
  const harness = hookHarness<Element>({
    "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: "Fragment" },
    "react-native": {
      Alert: {
        alert: (_title: string, message: string, buttons: AlertAction[]) => {
          alertMessage = message;
          actions = buttons;
        },
      },
    },
    "@tanstack/react-query": {
      useQuery: () => ({
        data,
        refetch: async () => {
          data = latest;
          return { data, isError: false };
        },
      }),
      useQueryClient: () => ({
        setQueryData: (_key: unknown, next: WebhookDeliveryHistory) => {
          data = next;
        },
      }),
    },
    "../../components/settings/SettingsList": {
      SettingsGroup: "SettingsGroup",
      SettingsPage: "SettingsPage",
      SettingsRow: "SettingsRow",
    },
    "../../components/workspace/WorkspaceUI": { Notice: "Notice" },
    "../../hooks/usePullRefresh": { usePullRefresh: () => ({}) },
    "../../lib/api/ApiError": {
      isApiError: (error: unknown) => error instanceof ApiError,
    },
    "../../lib/api/http": {
      requestJson: async (
        path: string,
        options: { method?: string; body?: unknown },
      ) => {
        requests.push({
          path,
          method: options.method ?? "GET",
          body: options.body,
        });
        if (options.method !== "POST") return latest;
        if (postError) throw postError;
        const [selected] = latest.deliveries;
        assert(selected);
        return {
          delivery: {
            ...selected,
            status: "delivered",
            attempts: 2,
          },
        };
      },
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => 3 },
    "./AutomationUI": {
      useAutomationRuntime: () => ({ active: true, online: true }),
    },
  });
  const { AutomationWebhookDeliveriesScreen } = harness.load(
    fileURLToPath(
      new URL("./AutomationWebhookDeliveriesScreen.tsx", import.meta.url),
    ),
  ) as { AutomationWebhookDeliveriesScreen: HarnessScreen };
  const child = AutomationWebhookDeliveriesScreen({
    navigation: { isFocused: () => true },
    route: { params: { id: triggerId } },
  });
  harness.mount(() => child.type(child.props));
  return {
    requests,
    showConfirmation() {
      const replay = nodes(harness.value()).find(
        ({ props }) => props.label === "Replay delivery",
      );
      assert(replay);
      replay.props.onPress();
      assert.match(alertMessage, /https:\/\/receiver\.example\.test/);
      assert.deepEqual(
        Array.from(actions, ({ text }) => text),
        ["Cancel", "Replay delivery"],
      );
      const [cancel, confirm] = actions;
      assert(cancel && confirm);
      return { cancel, confirm };
    },
    async notices() {
      await new Promise<void>((resolve) => setImmediate(resolve));
      harness.render();
      return nodes(harness.value())
        .filter(({ type }) => type === "Notice")
        .map(({ props }) => props.message);
    },
    unmount: harness.unmount,
  };
}

test("replay requires confirmation and refuses an attempt changed since review", async () => {
  const screen = mountHistory({
    latest: {
      ...history,
      deliveries: [{ ...delivery, attempts: 2 }],
    },
  });
  screen.showConfirmation().cancel.onPress();
  assert.equal(screen.requests.length, 0);
  screen.showConfirmation().confirm.onPress();
  assert.deepEqual(await screen.notices(), [
    "This delivery is no longer available for replay. Review the refreshed history.",
  ]);
  assert.deepEqual(
    screen.requests.map(({ method }) => method),
    ["GET"],
  );
  screen.unmount();
});

test("replay distinguishes an explicit server refusal from a lost response", async () => {
  const cases = [
    [
      new ApiError({
        errorKey: "conflict",
        errorCode: 1004,
        statusCode: 409,
        message: "Changed",
      }),
      "This delivery is no longer available for replay. Review the refreshed history.",
    ],
    [
      new Error("Connection lost"),
      "Could not confirm the replay result. Check the history and the receiver before retrying.",
    ],
  ] as const;
  for (const [postError, message] of cases) {
    const screen = mountHistory({ postError });
    screen.showConfirmation().confirm.onPress();
    assert.deepEqual(await screen.notices(), [message]);
    assert.deepEqual(
      screen.requests.map(({ method }) => method),
      ["GET", "POST"],
    );
    const [, replay] = screen.requests;
    assert(replay);
    assert.equal(
      JSON.stringify(replay.body),
      JSON.stringify({
        event_id: "retained-event",
        expected_revision: 123,
        expected_attempts: 1,
      }),
    );
    screen.unmount();
  }
});
