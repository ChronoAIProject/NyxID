import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { BILLING_WALLET_KEY } from "./use-wallet-readiness";
import { useCreditNotice } from "./use-credit-notice";

afterEach(() => {
  vi.restoreAllMocks();
  useAuthStore.getState().setUser(null);
});

it("refreshes after settlement and wallet invalidation and drops stale results", async () => {
  const client = new QueryClient();
  useAuthStore.getState().setUser({ id: "owner" } as User);
  const low = { level: "low", available: "1", valid_for_ms: 60_000, own_key: false };
  const get = vi.spyOn(api, "get").mockResolvedValueOnce(low)
    .mockResolvedValueOnce({ ...low, level: "exhausted", available: null })
    .mockResolvedValueOnce({ ...low, level: "sufficient", available: null })
    .mockRejectedValueOnce(new Error("unavailable"));
  const { result, rerender } = renderHook(({ active, model }) => useCreditNotice("agent", "chat", model, active), {
    wrapper: ({ children }: PropsWithChildren) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
    initialProps: { active: false, model: "nyxagent/chat" },
  });
  await waitFor(() => expect(result.current.status?.level).toBe("low"));
  rerender({ active: true, model: "nyxagent/chat" });
  expect(result.current.status).toBeNull();
  rerender({ active: false, model: "nyxagent/chat" });
  await waitFor(() => expect(result.current.status?.level).toBe("exhausted"));
  await act(() => client.invalidateQueries({ queryKey: BILLING_WALLET_KEY }));
  await waitFor(() => expect(result.current.status?.level).toBe("sufficient"));
  await act(() => client.invalidateQueries({ queryKey: BILLING_WALLET_KEY }));
  await waitFor(() => expect(result.current.status).toBeNull());
  rerender({ active: false, model: "nyxid/own-test" });
  expect(result.current.status).toBeNull();
  expect(get).toHaveBeenCalledTimes(4);
});
