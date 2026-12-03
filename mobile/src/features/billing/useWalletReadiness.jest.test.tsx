import { act, render } from "@testing-library/react-native";
import { Text } from "react-native";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { billingApi } from "../../lib/api/billingApi";
import { ApiError } from "../../lib/api/ApiError";
import { advanceAuthEpoch, getAuthEpoch } from "../../lib/auth/authEpoch";
import { setupRetryDelay, useWalletReadiness } from "./useWalletReadiness";
import { createBillingApi, type BillingRead } from "./billingTransport";
import type { WalletReadiness } from "./billingContracts";

jest.mock("../../lib/api/billingApi", () => ({ billingApi: { readiness: jest.fn() } }));
const read = jest.mocked(billingApi.readiness);
const pending: BillingRead<WalletReadiness> = { kind: "ready", data: { status: "provisioning", reason: "setup_pending", retryable: true, retryAfterSeconds: 5 } };
const ready: BillingRead<WalletReadiness> = { kind: "ready", data: { status: "ready", reason: null, retryable: false, retryAfterSeconds: null } };
let latest: ReturnType<typeof useWalletReadiness>;
let client: QueryClient;
function Probe({ active, epoch }: { active: boolean; epoch: number }) {
  latest = useWalletReadiness(active, epoch);
  return <Text>{latest.query.data?.kind}</Text>;
}
function tree(active = true, epoch = getAuthEpoch()) {
  return <QueryClientProvider client={client}><Probe active={active} epoch={epoch} /></QueryClientProvider>;
}
const tick = async (ms: number) => { await act(async () => { await jest.advanceTimersByTimeAsync(ms); }); };
beforeEach(() => {
  jest.useFakeTimers();
  read.mockReset().mockResolvedValue(pending);
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
});
afterEach(() => { client.clear(); jest.useRealTimers(); });

test("real Query observer follows pending to ready and stops without caching a web wallet", async () => {
  let observations = 0;
  const api = createBillingApi(async () => ++observations === 1
    ? { status: "provisioning", reason: "setup_pending", retryable: true, retry_after_seconds: 5, wallet: null }
    : { status: "ready", reason: null, retryable: false, retry_after_seconds: null, wallet: { lago_customer_id: "discard-me", stripe_offer: { id: "discard-me" } } });
  read.mockImplementation((signal) => api.readiness(signal));
  await render(tree());
  await tick(1);
  expect(read).toHaveBeenCalledTimes(1);
  await tick(5_001);
  expect(latest.query.data).toEqual(ready);
  expect(client.getQueryData(["workspace", "billing", getAuthEpoch(), "readiness"])).toEqual(ready);
  expect(JSON.stringify(client.getQueryCache().getAll().map((query) => query.state.data))).not.toContain("discard-me");
  expect(read).toHaveBeenCalledTimes(2);
  await tick(180_000);
  expect(read).toHaveBeenCalledTimes(2);
});

test("server advice and backoff are bounded, with manual recovery after the activation budget", async () => {
  read.mockResolvedValue({ ...pending, data: { ...pending.data, retryAfterSeconds: 20 } } as BillingRead<WalletReadiness>);
  await render(tree());
  await tick(1);
  await tick(19_000);
  expect(read).toHaveBeenCalledTimes(1);
  await tick(1_001);
  expect(read).toHaveBeenCalledTimes(2);
  for (let i = 0; i < 130; i++) await tick(1_000);
  expect(latest.exhausted).toBe(true);
  const count = read.mock.calls.length;
  await tick(120_000);
  expect(read).toHaveBeenCalledTimes(count);
  read.mockResolvedValue(ready);
  await act(async () => { latest.reset(); await latest.query.refetch(); });
  await tick(1);
  expect(latest.exhausted).toBe(false);
  expect(latest.query.data).toEqual(ready);
});

test("inactive screens pause checks and entry/reconnect refreshes even a fresh cached result", async () => {
  const screen = await render(tree());
  await tick(1);
  await screen.rerender(tree(false));
  await tick(60_000);
  expect(read).toHaveBeenCalledTimes(1);
  await screen.rerender(tree(true));
  await tick(1);
  expect(read).toHaveBeenCalledTimes(2);
  await tick(5_001);
  expect(read).toHaveBeenCalledTimes(3);
  await screen.unmount();
  const count = read.mock.calls.length;
  await tick(180_000);
  expect(read).toHaveBeenCalledTimes(count);
});

test("provider/HTTP failures recover through reads, while terminal outcomes stop checking", async () => {
  read.mockRejectedValueOnce(new ApiError({ statusCode: 503, errorKey: "database_error", errorCode: 1007, message: "Unavailable" })).mockResolvedValue(ready);
  await render(tree());
  await tick(1);
  expect(latest.query.isError).toBe(true);
  await tick(5_001);
  expect(latest.query.data).toEqual(ready);
  for (const data of [
    { kind: "unsupported" }, { kind: "disabled" },
    { kind: "ready", data: { status: "disabled", reason: "billing_disabled", retryable: false, retryAfterSeconds: null } },
    { kind: "ready", data: { status: "not_eligible", reason: "account_ineligible", retryable: false, retryAfterSeconds: null } },
    { kind: "ready", data: { status: "failed", reason: "setup_failed", retryable: false, retryAfterSeconds: null } },
  ] as BillingRead<WalletReadiness>[]) expect(setupRetryDelay(data, undefined, 0)).toBeUndefined();
  expect(setupRetryDelay(undefined, new ApiError({ statusCode: 403, errorKey: "forbidden", errorCode: 1003, message: "Denied" }), 0)).toBeUndefined();
  expect(setupRetryDelay(undefined, new Error("invalid schema"), 0)).toBeUndefined();
  expect(setupRetryDelay(pending, undefined, 100)).toBe(60_000);
});

test("a stalled HTTP observation aborts on deadline and surfaces a retryable error", async () => {
  let signal: AbortSignal | undefined;
  read.mockImplementation((value) => { signal = value; return new Promise(() => {}); });
  await render(tree());
  await tick(15_001);
  expect(signal?.aborted).toBe(true);
  expect(latest.query.isError).toBe(true);
  expect((latest.query.error as ApiError).statusCode).toBe(408);
  await tick(5_001);
  expect(read).toHaveBeenCalledTimes(2);
});

test("A to B to A session changes abort old reads and late first-A responses cannot replace the new query", async () => {
  let finish!: (value: BillingRead<WalletReadiness>) => void;
  let signal: AbortSignal | undefined;
  read.mockImplementationOnce((value) => { signal = value; return new Promise((resolve) => { finish = resolve; }); }).mockResolvedValue(ready);
  const previousEpoch = getAuthEpoch();
  const screen = await render(tree());
  await tick(1);
  advanceAuthEpoch();
  await screen.rerender(tree());
  await tick(1);
  expect(signal?.aborted).toBe(true);
  advanceAuthEpoch();
  await screen.rerender(tree());
  await tick(1);
  await act(async () => finish(pending));
  await tick(1);
  expect(latest.query.data).toEqual(ready);
  expect(client.getQueryData(["workspace", "billing", previousEpoch, "readiness"])).toBeUndefined();
  await tick(180_000);
  expect(read).toHaveBeenCalledTimes(3);
});
