import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { expect, it, vi } from "vitest";
import { usePublicConfig } from "./use-public-config";

const calls = vi.hoisted(() => ({ ordinary: vi.fn(), analytics: vi.fn() }));
vi.mock("@/lib/api-client", () => ({ api: { get: calls.ordinary }, apiClient: calls.analytics }));

it("isolates an optional configuration failure from the ordinary public config request", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: PropsWithChildren) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  const config = { email_auth_enabled: true };
  calls.analytics.mockRejectedValueOnce(new Error("Analytics setup unavailable"));
  calls.ordinary.mockResolvedValueOnce(config);

  const optional = renderHook(() => usePublicConfig({ analyticsOnly: true }), { wrapper });
  const ordinary = renderHook(() => usePublicConfig(), { wrapper });
  await waitFor(() => expect(optional.result.current.isError).toBe(true));
  await waitFor(() => expect(ordinary.result.current.data).toEqual(config));
  expect(calls.analytics).toHaveBeenCalledExactlyOnceWith("/public/config", { analyticsOnly: true });
  expect(calls.ordinary).toHaveBeenCalledExactlyOnceWith("/public/config");
  optional.unmount();
  ordinary.unmount();
  client.clear();
});
