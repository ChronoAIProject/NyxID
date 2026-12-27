import React, { type ReactNode } from "react";
import { Alert, Text, View } from "react-native";
import { act, fireEvent, render, screen } from "@testing-library/react-native";
import {
  NavigationContainer,
  StackRouter,
  createNavigationContainerRef,
  createNavigatorFactory,
  useNavigationBuilder,
  useNavigation,
  useRoute,
  type NavigationProp,
  type ParamListBase,
  type RouteProp,
} from "@react-navigation/native";
import { WorkspaceSheetContext } from "./WorkspaceHeader";
import type { ContentScreenProps, SheetScreenProps } from "./navigationTypes";
import { NyxbotLimitsScreen } from "../features/account/NyxbotLimitsScreen";
import { AgentProfileEditScreen } from "../features/agents/AgentProfileEditScreen";

jest.mock("../theme/ThemeContext", () => ({
  useTheme: () => ({ colors: {} }),
}));
jest.mock("../i18n/LanguageProvider", () => ({
  useAppLanguage: () => ({
    t: (text: string, values?: Record<string, string | number>) =>
      text.replace(/\{\{(\w+)\}\}/g, (_, key) => String(values?.[key] ?? key)),
  }),
}));
jest.mock("../i18n/appTranslation", () => ({
  translateApp: (text: string) => text,
}));
jest.mock("../lib/accessibility/workspaceFocus", () => ({
  workspaceFocus: { register: jest.fn(), release: jest.fn() },
}));
jest.mock("../lib/accessibility/WorkspaceInteractionSurface", () => ({
  WorkspaceInteractionSurface: "View",
}));
jest.mock("../hooks/useNetworkStatus", () => ({
  useNetworkStatus: () => ({ isConnected: true }),
}));
jest.mock("../lib/api/agentsApi", () => ({ agentsApi: {} }));
jest.mock("../lib/api/http", () => ({ requestJson: jest.fn() }));
jest.mock("../lib/auth/authEpoch", () => ({ getAuthEpoch: () => 1 }));
jest.mock("../features/account/useAccountSecurityRefresh", () => ({
  useAccountSecurityRefresh: () => () => true,
}));
jest.mock("../components/settings/SettingsHeaderButton", () => ({
  SettingsHeaderButton: () => null,
}));
jest.mock("../components/Skeleton", () => ({ SkeletonRows: () => null }));
jest.mock("../components/settings/SettingsList", () => {
  const { Text, TextInput, View } = jest.requireActual("react-native");
  return {
    SettingsPage: View,
    SettingsGroup: View,
    SettingsTextField: TextInput,
    SettingsRow: ({ label, disabled }: { label: string; disabled: boolean }) => (
      <Text accessibilityRole="button" accessibilityState={{ disabled }}>
        {label}
      </Text>
    ),
  };
});
jest.mock("../components/workspace/WorkspaceUI", () => {
  const { Text, TextInput } = jest.requireActual("react-native");
  return {
    Field: ({ label, ...props }: { label: string }) => (
      <TextInput accessibilityLabel={label} {...props} />
    ),
    Notice: ({ message }: { message: string }) => <Text>{message}</Text>,
  };
});
const mockLimits = {
  max_auto_continuations: 3,
  max_auto_continuations_limit: 32,
  max_live_subagents: 4,
  max_live_subagents_limit: 16,
  max_concurrent_subagent_turns: 1,
  max_concurrent_subagent_turns_limit: 8,
  max_group_handoffs: 3,
  max_group_handoffs_limit: 16,
  max_group_handoffs_per_hour: 10,
  max_group_handoffs_per_hour_limit: 60,
};
const mockAgentDetail = {
  agent: {
    id: "test-agent",
    kind: "specialist",
    name: "researcher",
    display_name: "Researcher",
    description: "Research",
    can_maintain: true,
    status: "active",
  },
};
const mockQueryClient = { invalidateQueries: jest.fn() };
jest.mock("@tanstack/react-query", () => ({
  useQueryClient: () => mockQueryClient,
  useQuery: ({ queryKey }: { queryKey: string[] }) => ({
    data: queryKey[1] === "nyxbot-limits" ? mockLimits : mockAgentDetail,
    isPending: false,
    isError: false,
  }),
}));

// Keep the real router, removal events and usePreventRemove; substitute only
// the native stack view, so a new goBack really re-enters the current guard.
function TestStack({ children }: { children: ReactNode }) {
  const { state, descriptors, NavigationContent } = useNavigationBuilder(
    StackRouter,
    { children },
  );
  return (
    <NavigationContent>
      {state.routes.map((route, index) => {
        const descriptor = descriptors[route.key]!;
        return (
          <View
            key={route.key}
            style={{ display: index === state.index ? "flex" : "none" }}
          >
            {index === state.index && index > 0 && (
              <Text
                accessibilityRole="button"
                onPress={descriptor.navigation.goBack}
              >
                Native Back
              </Text>
            )}
            {descriptor.render()}
          </View>
        );
      })}
    </NavigationContent>
  );
}
const Stack = createNavigatorFactory(TestStack)();
function LimitsEditor() {
  const navigation =
    useNavigation<SheetScreenProps<"NyxbotLimits">["navigation"]>();
  const route = useRoute<SheetScreenProps<"NyxbotLimits">["route"]>();
  return <NyxbotLimitsScreen navigation={navigation} route={route} />;
}
function ProfileEditor() {
  const navigation =
    useNavigation<ContentScreenProps<"AgentProfileEdit">["navigation"]>();
  const route = useRoute<ContentScreenProps<"AgentProfileEdit">["route"]>();
  return <AgentProfileEditScreen navigation={navigation} route={route} />;
}

afterEach(() => jest.restoreAllMocks());

describe.each([
  {
    name: "NyxBot limits",
    Editor: LimitsEditor,
    fieldLabel: "Automatic continuations (0–32)",
    changedValue: "5",
    alertTitle: "Discard unsaved changes?",
  },
  {
    name: "Agent profile",
    Editor: ProfileEditor,
    fieldLabel: "Display name",
    changedValue: "Changed name",
    alertTitle: "Discard changes?",
  },
])("$name", ({ name, Editor, fieldLabel, changedValue, alertTitle }) => {
  function Previous() {
    return <Text>Previous page</Text>;
  }
  function InnerStack() {
    return (
      <Stack.Navigator>
        <Stack.Screen name="Previous" component={Previous} />
        <Stack.Screen name="Editor" component={Editor} />
      </Stack.Navigator>
    );
  }
  function Sheet({
    navigation,
    route,
  }: {
    navigation: NavigationProp<ParamListBase>;
    route: RouteProp<ParamListBase>;
  }) {
    return (
      <WorkspaceSheetContext.Provider
        value={{
          rootKey: navigation.getState().key,
          sheetKey: route.key,
          onClose: jest.fn(),
          onOpenChat: jest.fn(),
          onOpenGroup: jest.fn(),
          onOpenTarget: jest.fn(),
          registerDismissGuard: () => () => {},
          dismissAuthorized: false,
        }}
      >
        <InnerStack />
      </WorkspaceSheetContext.Provider>
    );
  }
  async function mountEditor(inSheet: boolean) {
    const navigation = createNavigationContainerRef<{
      Host: undefined;
      Previous: undefined;
      Editor: { agentId: string; field: string };
    }>();
    await render(
      <NavigationContainer
        ref={navigation}
        initialState={{
          index: 0,
          routes: [
            {
              name: "Host",
              state: {
                index: 1,
                routes: [
                  { name: "Previous" },
                  {
                    name: "Editor",
                    params: { agentId: "test-agent", field: "display_name" },
                  },
                ],
              },
            },
          ],
        }}
      >
        <Stack.Navigator>
          <Stack.Screen name="Host" component={inSheet ? Sheet : InnerStack} />
        </Stack.Navigator>
      </NavigationContainer>,
    );
    return navigation;
  }

  for (const inSheet of [true, false]) {
    const presentation = inSheet ? "workspace sheet" : "content stack";
    it(`clean Back leaves the ${presentation} editor`, async () => {
      const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {});
      const navigation = await mountEditor(inSheet);
      expect(screen.getByLabelText(fieldLabel)).toBeTruthy();
      await fireEvent.press(screen.getByText("Native Back"));
      expect(alert).not.toHaveBeenCalled();
      expect(navigation.getCurrentRoute()?.name).toBe("Previous");
    });

    it(`dirty Back in ${presentation} confirms; Keep editing stays; Discard leaves`, async () => {
      const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {});
      const navigation = await mountEditor(inSheet);
      await fireEvent.changeText(screen.getByLabelText(fieldLabel), changedValue);
      expect(screen.getByLabelText(fieldLabel).props.value).toBe(changedValue);
      if (name === "NyxBot limits") {
        expect(
          screen.getByText("Save limits").props.accessibilityState.disabled,
        ).toBe(false);
      }
      await fireEvent.press(screen.getByText("Native Back"));
      expect(alert).toHaveBeenCalledTimes(1);
      expect(alert.mock.calls[0]?.[0]).toBe(alertTitle);
      expect(navigation.getCurrentRoute()?.name).toBe("Editor");
      const choose = async (text: string) => {
        const button = alert.mock.calls
          .at(-1)?.[2]
          ?.find((item) => item.text === text);
        expect(button).toBeDefined();
        await act(async () => button?.onPress?.());
      };
      await choose("Keep editing");
      expect(navigation.getCurrentRoute()?.name).toBe("Editor");
      expect(screen.getByLabelText(fieldLabel).props.value).toBe(changedValue);
      await fireEvent.press(screen.getByText("Native Back"));
      expect(alert).toHaveBeenCalledTimes(2);
      await choose("Discard");
      expect(navigation.getCurrentRoute()?.name).toBe("Previous");
    });
  }
});
