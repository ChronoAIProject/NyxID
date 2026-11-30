import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { useTransferReceipt } from "./use-billing-funding";

const { get } = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock("@/lib/api-client", () => ({ api: { get } }));

function setup() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: Infinity } },
  });
  const hook = renderHook(() => useTransferReceipt("receipt"), {
    wrapper: ({ children }: PropsWithChildren) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
  return { ...hook, client };
}

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it.each([400, 401, 402, 403, 404, 409, 422])(
  "stops receipt polling after a definite HTTP %s response",
  async (status) => {
    get.mockRejectedValue(
      new ApiError(status, {
        error: "refused",
        error_code: 1004,
        message: "Refused",
      }),
    );
    const { result, client } = setup();
    await act(async () => vi.advanceTimersByTimeAsync(50));
    expect(result.current.isError).toBe(true);
    expect(get).toHaveBeenCalledTimes(1);
    await act(async () => vi.advanceTimersByTimeAsync(6000));
    expect(get).toHaveBeenCalledTimes(1);
    client.clear();
  },
);

it.each([
  new Error("Network unavailable"),
  ...[408, 429, 503].map(
    (status) =>
      new ApiError(status, {
        error: "temporary",
        error_code: 1004,
        message: String(status),
      }),
  ),
])("continues receipt polling after a transient error: %s", async (error) => {
  get.mockRejectedValue(error);
  const { result, client } = setup();
  await act(async () => vi.advanceTimersByTimeAsync(50));
  expect(result.current.isError).toBe(true);
  await act(async () => vi.advanceTimersByTimeAsync(4000));
  expect(get.mock.calls.length).toBeGreaterThan(1);
  client.clear();
});

it("stops polling a previously pending receipt after access is refused", async () => {
  get
    .mockResolvedValueOnce({
      id: "receipt",
      source_owner_id: "donor",
      destination_owner_id: "org",
      source_kind: "wallet",
      amount: "1",
      status: "source_held",
      created_at: "2026-02-01T12:00:00Z",
      grant_expires_at: null,
      failure_code: null,
    })
    .mockRejectedValue(
      new ApiError(403, {
        error: "forbidden",
        error_code: 1003,
        message: "Refused",
      }),
    );
  const { result, client } = setup();
  await act(async () => vi.advanceTimersByTimeAsync(50));
  expect(result.current.data?.status).toBe("source_held");
  expect(result.current.isError).toBe(false);
  await act(async () => {
    await result.current.refetch();
  });
  await act(async () => vi.advanceTimersByTimeAsync(50));
  expect(result.current.isError).toBe(true);
  expect(get).toHaveBeenCalledTimes(2);
  await act(async () => vi.advanceTimersByTimeAsync(6000));
  expect(get).toHaveBeenCalledTimes(2);
  client.clear();
});
