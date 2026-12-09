import {
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react-native";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { AccessibilityInfo, AppState } from "react-native";
import type { WorkspaceScreenProps } from "../../app/navigationTypes";
import { requestJson } from "../../lib/api/http";
import { AutomationsScreen } from "./AutomationsScreen";

jest.mock("@react-navigation/native", () => ({ useIsFocused: () => true }));
jest.mock("../../app/WorkspaceHeader", () => ({
  useWorkspaceSheet: () => undefined,
}));
jest.mock("../../hooks/useNetworkStatus", () => ({
  useNetworkStatus: () => ({ isConnected: true }),
}));
jest.mock("../../lib/auth/authAccount", () => ({
  getAuthAccountId: () => "fixture-owner",
}));
jest.mock("../../lib/api/agentsApi", () => ({
  agentsApi: { list: async () => ({ agents: [] }) },
}));
jest.mock("../../lib/api/http", () => ({ requestJson: jest.fn() }));
jest.mock(
  "react-native-safe-area-context",
  () => jest.requireActual("react-native-safe-area-context/jest/mock").default,
);

const existing = {
  id: "61010000-0000-4000-8000-000000000001",
  user_id: "fixture-owner",
  label: "Existing reminder",
  source: "schedule",
  schedule: { kind: "cron", expression: "0 8 * * 1-5", timezone: "UTC" },
  overlap: "skip",
  status: "active",
  verification: { mode: "schedule" },
  delivery: { type: "notification" },
  user_service_id: null,
  inbound_url: null,
  created_at: "2026-12-09T00:00:00Z",
  updated_at: "2026-12-09T00:00:00Z",
};

test("an uncertain create stays blocked until the cached list refreshes successfully", async () => {
  const previousAppState = AppState.currentState;
  AppState.currentState = "active";
  const motion = jest
    .spyOn(AccessibilityInfo, "isReduceMotionEnabled")
    .mockResolvedValue(true);
  const client = new QueryClient();
  const push = jest.fn();
  const accepted: (typeof existing)[] = [];
  let reads = 0;
  const request = jest
    .mocked(requestJson<unknown>)
    .mockImplementation(async (path, options) => {
      if (path === "/assistant/nyxagent/settings") return { timezone: "UTC" };
      if (path === "/triggers/preview") return { next_runs: [] };
      if (path === "/triggers" && options?.method === "GET") {
        if (++reads === 2) throw new Error("Fixture list unavailable");
        return { triggers: [existing, ...accepted] };
      }
      if (path === "/triggers" && options?.method === "POST") {
        options.beforeSend?.();
        const body = options.body as { label: string };
        accepted.push({
          ...existing,
          id: "61010000-0000-4000-8000-000000000002",
          label: body.label,
        });
        throw new Error("Fixture create response lost");
      }
      throw new Error(`Unexpected fixture request ${path}`);
    });
  const createButton = (disabled: boolean) =>
    screen.getByRole("button", { name: "Create automation", disabled });
  let view: Awaited<ReturnType<typeof render>> | undefined;
  try {
    view = await render(
      <QueryClientProvider client={client}>
        <AutomationsScreen
          navigation={
            {
              push,
            } as unknown as WorkspaceScreenProps<"Automations">["navigation"]
          }
          route={{ key: "automations", name: "Automations", params: undefined }}
        />
      </QueryClientProvider>,
    );
    await screen.findByText("Existing reminder");
    await waitFor(() => expect(createButton(false)).toBeEnabled());
    await fireEvent.press(createButton(false));
    await fireEvent.changeText(
      await screen.findByLabelText("Name"),
      "Accepted reminder",
    );
    await fireEvent.press(
      screen.getByRole("button", { name: /^Delivery type:/ }),
    );
    await fireEvent.press(
      await screen.findByRole("radio", { name: "Notification reminder" }),
    );
    await fireEvent.press(screen.getByRole("button", { name: "Apply" }));
    expect(
      screen.getByRole("button", {
        name: "Delivery type: Notification reminder",
      }),
    ).toBeOnTheScreen();
    // The renderer keeps the list's button behind the editor modal.
    const [, submit] = screen.getAllByRole("button", {
      name: "Create automation",
    });
    expect(submit).toBeEnabled();
    await fireEvent.press(submit!);
    await fireEvent.press(
      await screen.findByRole("button", { name: "Review automations" }),
    );

    const retry = await screen.findByRole("button", {
      name: "Retry automations",
    });
    expect(screen.getByText("Fixture list unavailable")).toBeOnTheScreen();
    expect(screen.getByText("Existing reminder")).toBeOnTheScreen();
    expect(screen.queryByText("Accepted reminder")).toBeNull();
    expect(createButton(true)).toBeDisabled();
    await fireEvent.press(createButton(true));
    expect(screen.queryByLabelText("Name")).toBeNull();
    expect(accepted).toHaveLength(1);
    expect(reads).toBe(2);
    expect(push).not.toHaveBeenCalled();

    await fireEvent.press(retry);
    await screen.findByText("Accepted reminder");
    expect(reads).toBe(3);
    await fireEvent.press(createButton(false));
    expect(await screen.findByLabelText("Name")).toBeOnTheScreen();
    expect(accepted).toHaveLength(1);
  } finally {
    await view?.unmount();
    client.clear();
    request.mockReset();
    motion.mockRestore();
    AppState.currentState = previousAppState;
  }
});
