import { act, fireEvent, render, screen } from "@testing-library/react-native";
import { AppState } from "react-native";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ApiError } from "../../lib/api/ApiError";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { setAuthAccountId } from "../../lib/auth/authAccount";
import { UsageCreditsScreen } from "./UsageCreditsScreen";
import { ORG_ADMIN, organizationsFixture, usageFixture, walletFixture } from "./billingFixtures";

let mockOnline = true;
const mockRequest = jest.fn();
jest.mock("../../lib/api/billingApi", () => ({
  billingApi: require("./billingTransport").createBillingApi((path: string, options: unknown) => mockRequest(path, options)),
}));
jest.mock("../../lib/api/http", () => ({ requestAuthenticatedBytes: jest.fn() }));
jest.mock("expo-file-system", () => ({ Directory: jest.fn(), File: jest.fn(), Paths: { cache: "file:///cache" } }));
jest.mock("expo-sharing", () => ({ shareAsync: jest.fn() }));
jest.mock("expo-web-browser", () => ({ openBrowserAsync: jest.fn() }));
jest.mock("@react-navigation/native", () => ({ useIsFocused: () => true }));
jest.mock("../auth/AuthSessionContext", () => ({ useAuthSession: () => ({ isAuthenticated: true }) }));
jest.mock("../../hooks/useNetworkStatus", () => ({ useNetworkStatus: () => {
  const [online, setOnline] = require("react").useState(mockOnline);
  return { isConnected: online, recheckConnection: async () => { setOnline(true); return true; } };
} }));
jest.mock("../../i18n/LanguageProvider", () => ({ useAppLanguage: () => ({ language: "en" }) }));
// Native layout leaves are replaced; the production screen, presentation,
// transport/schema, pull-refresh hook and real Query observers run together.
jest.mock("../../components/workspace/WorkspaceUI", () => {
  const { Text, View, Pressable } = require("react-native");
  return {
    Label: ({ children }: any) => <Text>{children}</Text>,
    Notice: ({ message }: any) => <Text>{message}</Text>,
    WorkspacePage: ({ children }: any) => <View>{children}</View>,
    ActionButton: ({ label, onPress, disabled }: any) => <Pressable disabled={disabled} onPress={onPress}><Text>{label}</Text></Pressable>,
  };
});
jest.mock("../../components/settings/SettingsList", () => {
  const { Text, View, Pressable } = require("react-native");
  return {
    SettingsPage: ({ children, onRefresh, refreshing }: any) => <View>
      <Pressable testID="pull-refresh" onPress={onRefresh}><Text>Pull</Text></Pressable>
      <Text testID="pull-state">{String(refreshing)}</Text>{children}
    </View>,
    SettingsGroup: ({ children, title }: any) => <View><Text>{title}</Text>{children}</View>,
    SettingsRow: ({ label, value, detail, onPress }: any) => <Pressable onPress={onPress}><Text>{label}</Text><Text>{value}</Text><Text>{detail}</Text></Pressable>,
    SettingsMenuRow: ({ options, onChange }: any) => <View>{options.map(({ value, label }: any) => <Pressable key={value} onPress={() => onChange(value)}><Text>{label}</Text></Pressable>)}</View>,
  };
});
jest.mock("../../components/Skeleton", () => ({ SkeletonRows: ({ accessibilityLabel }: any) => {
  const { Text } = require("react-native");
  return <Text accessibilityRole="progressbar">{accessibilityLabel}</Text>;
} }));
jest.mock("../../components/SegmentControl", () => ({ SegmentControl: () => null }));

const readinessPath = "/billing/wallet/readiness";
const walletPath = "/billing/wallet/view";
const pending = { status: "provisioning", reason: "setup_pending", retryable: true, retry_after_seconds: 5, wallet: null };
const ready = { status: "ready", reason: null, retryable: false, retry_after_seconds: null, wallet: { lago_customer_id: "do-not-cache", stripe_offer: { id: "do-not-cache" } } };
const zeroWallet = { ...walletFixture, available: "0", balance: "0" };
const failure = (statusCode: number) => new ApiError({ statusCode, errorKey: "provider_unavailable", errorCode: 11302, message: "Unavailable" });
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((yes) => { resolve = yes; });
  return { promise, resolve };
}
let client: QueryClient;
let readinessRead: () => Promise<unknown>;
let walletRead: () => Promise<unknown>;
const tick = async (ms: number) => { await act(async () => { await jest.advanceTimersByTimeAsync(ms); }); };
async function mount() {
  const rendered = await render(<QueryClientProvider client={client}><UsageCreditsScreen /></QueryClientProvider>);
  await tick(1);
  return rendered;
}
beforeEach(() => {
  jest.useFakeTimers();
  setAuthAccountId("person");
  mockOnline = true;
  readinessRead = async () => ready;
  walletRead = async () => zeroWallet;
  mockRequest.mockReset().mockImplementation(async (path: string) => {
    if (path === readinessPath) return readinessRead();
    if (path === walletPath) return walletRead();
    if (path === "/billing/grants") return { grants: [] };
    if (path === "/billing/allowances") return { allowances: [] };
    if (path === "/orgs") return { orgs: [] };
    throw new Error(`Unexpected read: ${path}`);
  });
  Object.defineProperty(AppState, "currentState", { configurable: true, value: "active" });
  jest.spyOn(AppState, "addEventListener").mockReturnValue({ remove() {} });
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
});
afterEach(() => { client.clear(); setAuthAccountId(null); jest.restoreAllMocks(); jest.useRealTimers(); });

const walletCalls = () => mockRequest.mock.calls.filter(([path]) => path === walletPath).length;
const noFalseAbsence = () => expect(screen.queryByText("No billing account yet.")).toBeNull();

test("organization refresh follows current membership before reading any protected billing records", async () => {
  let orgRole = "admin";
  let topupStatus = "pending";
  const baseRequest = mockRequest.getMockImplementation()!;
  mockRequest.mockImplementation(async (path: string, options: unknown) => {
    if (path === "/orgs") return { orgs: [{ ...organizationsFixture.orgs[0], your_role: orgRole }] };
    if (path === `/billing/bill?owner_id=${ORG_ADMIN}`) {
      return { owner_id: ORG_ADMIN, currency: "USD", from: "2026-12-01", to: "2026-12-31", charges: [], subtotal: "2", taxes: [], tax_total: "0", rounding: "0", total: "2" };
    }
    if (path.startsWith("/billing/invoices?")) return { owner_id: ORG_ADMIN, page: 1, per_page: 10, total: 0, invoices: [] };
    if (path.startsWith("/billing/topups?")) return {
      owner_id: ORG_ADMIN, page: 1, per_page: 10, total: 1,
      topups: [{ id: "synthetic-topup", amount_credits: 10, status: topupStatus, created_at: "2026-12-01T00:00:00Z" }],
    };
    if (path.startsWith("/billing/usage?")) return { ...usageFixture, owner_id: ORG_ADMIN };
    if (path === `/billing/grants?owner_id=${ORG_ADMIN}`) return { grants: [] };
    if (path === `/billing/allowances?owner_id=${ORG_ADMIN}`) return { allowances: [] };
    return baseRequest(path, options);
  });
  await mount();
  await fireEvent.press(screen.getByText("Admin organization"));
  await tick(1);
  expect(screen.queryByText("Available credits")).toBeNull();
  await fireEvent.press(screen.getByText("Billing records"));
  await fireEvent.press(screen.getByText("Usage history"));
  await tick(1);
  expect(screen.getByText("Current bill")).toBeTruthy();
  expect(screen.getByText("Pending")).toBeTruthy();
  await fireEvent.press(screen.getByText("example"));
  expect(screen.getByText("input tokens")).toBeTruthy();

  topupStatus = "paid";
  await fireEvent.press(screen.getByTestId("pull-refresh"));
  await tick(5);
  expect(screen.getByText("Paid")).toBeTruthy();

  for (const [status, label] of [
    ["paid_credits_pending", "Paid, credits pending"],
    ["credits_available", "Credits available"],
    ["reversal_review", "Payment under review"],
    ["payment_reversed", "Payment reversed"],
    ["future_status", "Status unavailable"],
  ]) {
    topupStatus = status!;
    await fireEvent.press(screen.getByTestId("pull-refresh"));
    await tick(5);
    expect(screen.getByText(label!)).toBeTruthy();
  }

  orgRole = "member";
  mockRequest.mockClear();
  await fireEvent.press(screen.getByTestId("pull-refresh"));
  await tick(5);
  expect(screen.queryByText("Billing records")).toBeNull();
  expect(screen.queryByText("Paid")).toBeNull();
  expect(screen.queryByText("Usage history")).toBeNull();
  expect(screen.getByText("Organization admins can view bills, recharges, receipts, and usage.")).toBeTruthy();
  expect(mockRequest.mock.calls.map(([path]) => path).sort()).toEqual([
    `/billing/allowances?owner_id=${ORG_ADMIN}`, `/billing/grants?owner_id=${ORG_ADMIN}`, "/orgs",
  ]);
  expect(mockRequest.mock.calls.every(([, options]) => options.method === "GET")).toBe(true);
});

test("a shared outage recovers automatically to ready and re-reads the failed minimal view", async () => {
  const recoveredView = deferred<unknown>();
  let observations = 0;
  let views = 0;
  readinessRead = async () => ++observations === 1 ? Promise.reject(failure(503)) : ready;
  walletRead = async () => ++views === 1 ? Promise.reject(failure(503)) : recoveredView.promise;
  await mount();
  expect(screen.getByText("Could not load billing details. Please try again.")).toBeTruthy();
  noFalseAbsence();
  await tick(5_001);
  expect(walletCalls()).toBe(2);
  expect(screen.getByText("Loading balance")).toBeTruthy();
  expect(screen.queryByText("Your balance is unavailable. Try refreshing.")).toBeNull();
  await act(async () => recoveredView.resolve(zeroWallet));
  await tick(1);
  expect(screen.getByText("Available credits")).toBeTruthy();
  expect(screen.getByText("0 credits")).toBeTruthy();
  expect(client.getQueryData(["workspace", "billing", getAuthEpoch(), "readiness"])).toEqual({
    kind: "ready", data: { status: "ready", reason: null, retryable: false, retryAfterSeconds: null },
  });
  expect(mockRequest.mock.calls.every(([path, options]) => path !== "/billing/wallet" && options.method === "GET")).toBe(true);
  await tick(120_000);
  expect(walletCalls()).toBe(2);
});

test("null balance waits for readiness and the post-ready recheck before reporting unavailable", async () => {
  const firstObservation = deferred<unknown>();
  const finalView = deferred<unknown>();
  readinessRead = () => firstObservation.promise;
  walletRead = async () => null;
  await mount();
  noFalseAbsence();
  expect(screen.getByText("Loading balance")).toBeTruthy();
  await act(async () => firstObservation.resolve(pending));
  await tick(1);
  expect(screen.getByText("Preparing your billing account.")).toBeTruthy();
  readinessRead = async () => ready;
  walletRead = () => finalView.promise;
  await tick(5_001);
  expect(walletCalls()).toBe(2);
  expect(screen.getByText("Loading balance")).toBeTruthy();
  noFalseAbsence();
  expect(screen.queryByText("Your balance is unavailable. Try refreshing.")).toBeNull();
  await act(async () => finalView.resolve(null));
  await tick(1);
  expect(screen.queryByText("Loading balance")).toBeNull();
  expect(screen.getByText("Your balance is unavailable. Try refreshing.")).toBeTruthy();
  expect(walletCalls()).toBe(2);
});

for (const outcome of ["503", "408", "schema", "disabled"] as const) {
  test(`null balance with ${outcome} readiness never claims account absence`, async () => {
    walletRead = async () => null;
    readinessRead = async () => {
      if (outcome === "schema") return { ...pending, status: "future_status" };
      if (outcome === "disabled") throw new ApiError({ statusCode: 402, errorKey: "billing_not_configured", errorCode: 11301, message: "Unconfigured" });
      throw failure(Number(outcome));
    };
    await mount();
    noFalseAbsence();
    expect(screen.queryByText("Your balance is unavailable. Try refreshing.")).toBeNull();
    expect(screen.getByText(outcome === "schema" ? "This server returned unsupported billing data. Please try again later."
      : outcome === "disabled" ? "Billing isn't enabled for this account." : "Could not load billing details. Please try again.")).toBeTruthy();
    expect(walletCalls()).toBe(1);
  });
}

test("a pending accounting gate rechecks a disabled minimal view once after ready", async () => {
  let observations = 0;
  let views = 0;
  readinessRead = async () => ++observations === 1 ? { ...pending, reason: "accounting_not_ready" } : ready;
  walletRead = async () => {
    if (++views === 1) throw new ApiError({ statusCode: 402, errorKey: "billing_not_configured", errorCode: 11301, message: "Not ready" });
    return zeroWallet;
  };
  await mount();
  expect(screen.getByText("Preparing your billing account.")).toBeTruthy();
  await tick(5_002);
  expect(walletCalls()).toBe(2);
  expect(screen.getByText("0 credits")).toBeTruthy();
  expect(screen.queryByText("Billing isn't enabled for this account.")).toBeNull();
});

test("manual offline recovery keeps its requests alive and the pull spinner until all reads settle", async () => {
  mockOnline = false;
  const replies = new Map<string, ReturnType<typeof deferred<unknown>>>();
  mockRequest.mockImplementation((path: string) => {
    const reply = deferred<unknown>();
    replies.set(path, reply);
    return reply.promise;
  });
  await mount();
  expect(mockRequest).not.toHaveBeenCalled();
  await fireEvent.press(screen.getByTestId("pull-refresh"));
  await tick(1);
  expect(mockRequest.mock.calls.map(([path]) => path).sort()).toEqual([
    "/billing/allowances", "/billing/grants", readinessPath, walletPath, "/orgs",
  ]);
  expect(mockRequest.mock.calls.every(([, options]) => !options.signal.aborted)).toBe(true);
  expect(screen.getByTestId("pull-state").props.children).toBe("true");
  await act(async () => {
    replies.get(readinessPath)!.resolve(ready);
    replies.get(walletPath)!.resolve(zeroWallet);
    replies.get("/billing/grants")!.resolve({ grants: [] });
    replies.get("/billing/allowances")!.resolve({ allowances: [] });
    replies.get("/orgs")!.resolve({ orgs: [] });
  });
  await tick(1);
  expect(screen.getByTestId("pull-state").props.children).toBe("false");
  expect(screen.getByText("0 credits")).toBeTruthy();
});

test("ready metadata never automatically retries a denied protected balance", async () => {
  walletRead = async () => { throw new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Denied" }); };
  await mount();
  expect(screen.getByText("You do not have access to these billing details.")).toBeTruthy();
  await tick(120_000);
  expect(walletCalls()).toBe(1);
  expect(screen.queryByText("Available credits")).toBeNull();
});

test("an observation error after genuine pending does not imply absence and later recovers", async () => {
  let observations = 0;
  readinessRead = async () => {
    observations++;
    if (observations === 1) return pending;
    if (observations === 2) throw failure(503);
    return ready;
  };
  walletRead = async () => null;
  await mount();
  expect(screen.getByText("Preparing your billing account.")).toBeTruthy();
  await tick(5_001);
  expect(screen.getByText("Could not load billing details. Please try again.")).toBeTruthy();
  noFalseAbsence();
  walletRead = async () => zeroWallet;
  await tick(10_002);
  expect(screen.getByText("0 credits")).toBeTruthy();
});

for (const reason of ["billing_disabled", "provider_not_configured"]) {
  test(`${reason} describes deployment availability without a false absent-wallet message`, async () => {
    readinessRead = async () => ({ status: "disabled", reason, retryable: false, retry_after_seconds: null, wallet: null });
    walletRead = async () => null;
    await mount();
    expect(screen.getByText("Billing isn't available on this server.")).toBeTruthy();
    noFalseAbsence();
    expect(screen.queryByText("Your balance is unavailable. Try refreshing.")).toBeNull();
  });
}
