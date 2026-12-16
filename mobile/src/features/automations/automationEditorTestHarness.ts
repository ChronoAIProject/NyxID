import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { setImmediate } from "node:timers/promises";
import { hookHarness } from "../assistant/assistantHookTestHarness";
import { lightColors } from "../../theme/mobileTheme";
import type { Automation } from "./automationContracts";

export type Element = { type: any; props: Record<string, any> };
export function editorElements(root: Element): Element[] {
  if (!root?.props) return [];
  const rendered =
    typeof root.type === "function"
      ? editorElements(root.type(root.props))
      : [];
  return [
    root,
    ...rendered,
    ...[root.props.children].flat(Infinity).flatMap(editorElements),
  ];
}

export const editorRow: Automation = {
  id: "61010000-0000-4000-8000-000000000001",
  user_id: "owner",
  label: "Morning reminder",
  source: "schedule",
  schedule: { kind: "cron", expression: "0 8 * * 1-5", timezone: "UTC" },
  overlap: "skip",
  status: "active",
  verification: { mode: "schedule" },
  delivery: { type: "notification" },
  user_service_id: null,
  inbound_url: null,
  created_at: "2026-12-10T00:00:00Z",
  updated_at: "2026-12-10T00:00:00Z",
};

export function setupAutomationEditor(
  options: {
    row?: Automation;
    defaultTimezone?: string;
    api?: Record<string, (...args: any[]) => Promise<any>>;
  } = {},
) {
  const calls: { method: string; args: any[] }[] = [];
  const saved: Automation[] = [];
  const copied: string[] = [];
  const alerts: any[][] = [];
  let account = "owner";
  let epoch = 1;
  let dismissed = 0;
  let uncertain = 0;
  let stateListener = (_state: string) => {};
  const appState = {
    currentState: "active",
    addEventListener: (_name: string, listener: typeof stateListener) => {
      stateListener = listener;
      return { remove() {} };
    },
  };
  const api = Object.fromEntries(
    ["create", "detail", "update", "preview"].map((method) => [
      method,
      async (...args: any[]) => {
        calls.push({ method, args });
        if (options.api?.[method]) return options.api[method](...args);
        args.at(-1)?.beforeSend?.();
        return method === "detail"
          ? (options.row ?? editorRow)
          : { trigger: editorRow, secret: null, delivery_signing_secret: null };
      },
    ]),
  );
  const harness = hookHarness<Element>({
    "react/jsx-runtime": {
      jsx: (type: any, props: any) => ({ type, props }),
      jsxs: (type: any, props: any) => ({ type, props }),
      Fragment: "Fragment",
    },
    "react-native": {
      Alert: { alert: (...args: any[]) => alerts.push(args) },
      AppState: appState,
      Keyboard: { dismiss() {} },
      KeyboardAvoidingView: "KeyboardAvoidingView",
      Modal: "Modal",
      Platform: { OS: "ios" },
      ScrollView: "ScrollView",
      View: "View",
      StyleSheet: { create: (value: unknown) => value, hairlineWidth: 1 },
    },
    "expo-clipboard": {
      setStringAsync: async (value: string) => {
        copied.push(value);
        return true;
      },
    },
    "@tanstack/react-query": {
      useQuery: ({ queryKey }: { queryKey: string[] }) => ({
        isSuccess: false,
        isFetching: false,
        data: queryKey.includes("automation-channel-destinations")
          ? []
          : undefined,
      }),
    },
    "react-native-safe-area-context": {
      SafeAreaProvider: "SafeAreaProvider",
      SafeAreaView: "SafeAreaView",
    },
    "../../components/workspace/WorkspaceUI": Object.fromEntries(
      ["ActionButton", "Field", "Label", "Notice", "Section"].map((name) => [
        name,
        name,
      ]),
    ),
    "../../components/workspace/WorkspaceSelectionField": {
      WorkspaceSelectionField: "Select",
    },
    "../../components/workspace/useNativeSheetDismiss": {
      useNativeSheetDismiss: (onDismiss: () => void) => ({
        modalProps: {},
        close: (after?: () => void) => {
          after?.();
          onDismiss();
        },
      }),
    },
    "../../lib/api/automationsApi": { automationsApi: api },
    "../../lib/auth/authAccount": { getAuthAccountId: () => account },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
    "../../theme/ThemeContext": { useTheme: () => ({ colors: lightColors }) },
  });
  for (const file of [
    "AutomationEditorFields.tsx",
    "AutomationEditorCredentials.tsx",
    "useAutomationSchedulePreview.ts",
  ]) {
    harness.mock(
      `./${file.replace(/\.tsx?$/, "")}`,
      harness.load(fileURLToPath(new URL(`./${file}`, import.meta.url))),
    );
  }
  const module = harness.load(
    fileURLToPath(new URL("./AutomationEditor.tsx", import.meta.url)),
  );
  let props = {
    row: options.row,
    agents: [{ id: "agent", name: "Agent" }],
    defaultTimezone: options.defaultTimezone ?? "UTC",
    onDismiss: () => dismissed++,
    onSaved: (row: Automation) => saved.push(row),
    onCreateUncertain: () => uncertain++,
  };
  harness.mount(() => (module.AutomationEditor as any)(props));
  const nodes = () => editorElements(harness.flush());
  const control = (label: string, type?: string) => {
    const result = nodes().find(
      (node) => (!type || node.type === type) && node.props.label === label,
    );
    assert.ok(result, `Missing control: ${label}`);
    return result;
  };
  return {
    harness,
    nodes,
    control,
    calls,
    saved,
    copied,
    alerts,
    get dismissed() {
      return dismissed;
    },
    get uncertain() {
      return uncertain;
    },
    setAccount: () => {
      account = "replacement";
      epoch++;
    },
    moveTo: (state: string) => {
      appState.currentState = state;
      stateListener(state);
    },
    field: (label: string, value: string) =>
      control(label, "Field").props.onChangeText(value),
    select: (label: string, value: string) =>
      control(label, "Select").props.onChange([value]),
    press: (label: string) => control(label, "ActionButton").props.onPress(),
    async settle() {
      await setImmediate();
      harness.flush();
    },
    updateProps: (next: Partial<typeof props>) => {
      props = { ...props, ...next };
      harness.mount(() => (module.AutomationEditor as any)(props));
    },
  };
}
