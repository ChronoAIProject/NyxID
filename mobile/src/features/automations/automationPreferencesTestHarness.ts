import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { setImmediate } from "node:timers/promises";
import type { QueryClient } from "@tanstack/react-query";
import { hookHarness } from "../assistant/assistantHookTestHarness";

type Element = { type: any; props: Record<string, any> };
function elements(value: Element): Element[] {
  return value?.props
    ? [value, ...[value.props.children].flat(Infinity).flatMap(elements)]
    : [];
}
export const preferencesFixture = {
  timezone: "UTC",
  schedule_minimum_minutes: 5,
  trigger_runs_per_hour: 30,
  trigger_runs_per_day: 300,
};

export function setupAutomationPreferences(
  update: (patch: any) => Promise<unknown> = async (patch) => ({
    ...preferencesFixture,
    ...patch,
  }),
  client?: QueryClient,
) {
  let saved: any = preferencesFixture;
  let guard: any;
  let header: any;
  let mutationOptions: any;
  let back = 0;
  let epoch = 1;
  const invalidations: unknown[] = [];
  const cacheWrites: { key: unknown; value: unknown }[] = [];
  const patches: unknown[] = [];
  const mutation = {
    isPending: false,
    error: undefined as unknown,
    mutate(patch: unknown) {
      mutation.isPending = true;
      mutation.error = undefined;
      void Promise.resolve()
        .then(() => mutationOptions.mutationFn(patch))
        .then((value) => mutationOptions.onSuccess?.(value))
        .catch((error) => {
          mutation.error = error;
        })
        .finally(() => {
          mutation.isPending = false;
          mutationOptions.onSettled?.();
        });
    },
  };
  const harness = hookHarness<Element>({
    "react/jsx-runtime": {
      jsx: (type: any, props: any) => ({ type, props }),
      jsxs: (type: any, props: any) => ({ type, props }),
    },
    "react-native": { Linking: { openURL: async () => {} } },
    "@react-navigation/native": { useIsFocused: () => true },
    "../../app/WorkspaceHeader": {
      useWorkspaceBack: (options: unknown) => {
        guard = options;
      },
    },
    "@tanstack/react-query": {
      useQuery: () => ({ data: saved, isError: false }),
      useMutation: (options: unknown) => {
        mutationOptions = options;
        return mutation;
      },
      useQueryClient: () => ({
        cancelQueries: (...args: Parameters<QueryClient["cancelQueries"]>) =>
          client?.cancelQueries(...args),
        setQueryData: (key: unknown[], value: unknown) => {
          if (key[0] === "account") saved = value;
          cacheWrites.push({ key: Array.from(key), value });
          client?.setQueryData(key, value);
        },
        invalidateQueries: async ({ queryKey }: { queryKey: unknown[] }) => {
          invalidations.push(Array.from(queryKey));
        },
      }),
    },
    "../../components/settings/SettingsList": {
      ...Object.fromEntries(
        [
          "SettingsGroup",
          "SettingsPage",
          "SettingsRow",
          "SettingsTextField",
        ].map((name) => [name, name]),
      ),
      useSettingsHeaderAction: (_navigation: unknown, action: unknown) => {
        header = action;
      },
    },
    "../../components/Skeleton": { SkeletonRows: "SkeletonRows" },
    "../../components/workspace/WorkspaceUI": { Notice: "Notice" },
    "../../hooks/useNetworkStatus": {
      useNetworkStatus: () => ({ isConnected: true }),
    },
    "../../lib/api/http": {
      requestJson: async (_path: string, options: any) => {
        options.authorityGuard?.();
        patches.push(options.body);
        const result = await update(options.body);
        options.authorityGuard?.();
        return result;
      },
    },
    "../../lib/auth/authEpoch": { getAuthEpoch: () => epoch },
    "../../lib/env": { getFrontendUrl: () => "https://fixture.example" },
    "../../lib/api/errorMessages": {
      resolveErrorMessage: (error: Error) => error.message,
    },
    "./AutomationUI": {
      AUTOMATION_SETTINGS: ["workspace", "automations", "settings"],
    },
  });
  const module = harness.load(
    fileURLToPath(
      new URL("./AutomationPreferencesScreen.tsx", import.meta.url),
    ),
  ) as any;
  const navigation = {
    isFocused: () => true,
    goBack: () => {
      back++;
    },
  };
  const render = () => {
    const wrapper = module.AutomationPreferencesScreen({ navigation });
    return wrapper.type(wrapper.props);
  };
  harness.mount(render);
  const flush = () => {
    harness.mount(render);
    return elements(harness.flush());
  };
  return {
    harness,
    flush,
    invalidations,
    cacheWrites,
    patches,
    get guard() {
      flush();
      return guard;
    },
    get back() {
      return back;
    },
    get pending() {
      return mutation.isPending;
    },
    field(label: string, value: string) {
      const node = flush().find(
        (node) =>
          node.type === "SettingsTextField" &&
          node.props.accessibilityLabel === label,
      );
      assert.ok(node);
      node.props.onChangeText(value);
      flush();
    },
    save() {
      flush();
      header.onPress();
      flush();
    },
    async settle() {
      await setImmediate();
      flush();
    },
    switchAccount() {
      epoch++;
    },
  };
}
