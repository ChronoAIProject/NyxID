import {
  focusManager,
  QueryClient,
  QueryClientProvider,
} from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api, ApiError } from "@/lib/api-client";
import {
  ANALYTICS_BATCH_MAX_PANELS,
  analyticsPanelSpecKey,
  EMPTY_FILTERS,
  newPanel,
  newView,
  summaryPanelSpec,
} from "@/lib/usage-analytics";
import { sampleAnalytics } from "@/components/billing-analytics/sample-data";
import {
  useAnalyticsLabels,
  useAnalyticsOptions,
  useUsageAnalytics,
  useUsageAnalyticsBatch,
} from "./use-usage-analytics";

vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api-client")>()),
  api: { get: vi.fn() },
}));
function wrapper({ children }: PropsWithChildren) {
  return (
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      {children}
    </QueryClientProvider>
  );
}
beforeEach(() => vi.clearAllMocks());
afterEach(() => vi.useRealTimers());

it("searches identities through the usage-scoped lookup", async () => {
  const options = [
    { id: "org-id", label: "Engineering", detail: "Organization" },
    { id: "person-id", label: "Engineer", detail: "engineering@example.test" },
    { id: "sa-id", label: "Heca Engineering worker", detail: "Service account" },
  ];
  vi.mocked(api.get).mockResolvedValue({ options, total: 72 });
  const { result } = renderHook(
    () => useAnalyticsOptions("owners", "engineering", true),
    { wrapper },
  );
  await waitFor(() => expect(result.current.isSuccess).toBe(true));
  expect(api.get).toHaveBeenCalledTimes(1);
  expect(api.get).toHaveBeenCalledWith(
    "/admin/usage/identities?kind=owners&search=engineering",
  );
  expect(result.current.data).toEqual({ options, total: 72 });
});

it("resolves saved filter names after reload in one request", async () => {
  vi.mocked(api.get).mockImplementation(async (path) => {
    if (path === "/admin/usage/identities?ids=person-id%2Csa-id")
      return {
        options: [
          { id: "sa-id", label: "Heca production worker", detail: "Service account" },
          { id: "person-id", label: "Engineer", detail: "e@example.test" },
        ],
        total: 2,
      };
    throw new Error(`Unexpected request: ${path}`);
  });
  const { result } = renderHook(
    () =>
      useAnalyticsLabels({
        ...EMPTY_FILTERS,
        actors: ["sa-id"],
        owners: ["sa-id", "person-id"],
      }),
    { wrapper },
  );
  await waitFor(() =>
    expect(result.current.actors["sa-id"]).toBe("Heca production worker"),
  );
  expect(result.current.owners["sa-id"]).toBe("Heca production worker");
  expect(result.current.owners["person-id"]).toBe("Engineer");
  expect(api.get).toHaveBeenCalledTimes(1);
});

it("labels more than 100 saved identities in batches", async () => {
  const actors = Array.from({ length: 150 }, (_, i) => `id-${String(i).padStart(3, "0")}`);
  vi.mocked(api.get).mockImplementation(async (path) => {
    const ids = new URLSearchParams(path.split("?")[1]).get("ids")!.split(",");
    expect(ids.length).toBeLessThanOrEqual(100);
    return {
      options: ids.map((id) => ({ id, label: `Label ${id}` })),
      total: ids.length,
    };
  });
  const { result } = renderHook(
    () => useAnalyticsLabels({ ...EMPTY_FILTERS, actors }),
    { wrapper },
  );
  await waitFor(() =>
    expect(result.current.actors["id-149"]).toBe("Label id-149"),
  );
  expect(result.current.actors["id-000"]).toBe("Label id-000");
  expect(api.get).toHaveBeenCalledTimes(2);
});

it("keeps the UUID when an identity no longer exists", async () => {
  vi.mocked(api.get).mockResolvedValue({ options: [], total: 0 });
  const { result } = renderHook(
    () =>
      useAnalyticsLabels({
        ...EMPTY_FILTERS,
        actors: ["deleted-id"],
      }),
    { wrapper },
  );
  await waitFor(() =>
    expect(api.get).toHaveBeenCalledWith("/admin/usage/identities?ids=deleted-id"),
  );
  expect(result.current.actors["deleted-id"]).toBe("deleted-id");
});

it("keeps the UUID when the lookup is refused", async () => {
  vi.mocked(api.get).mockRejectedValue(
    new ApiError(403, {
      error: "forbidden",
      error_code: 1000,
      message: "Forbidden",
    }),
  );
  const { result } = renderHook(
    () =>
      useAnalyticsLabels({
        ...EMPTY_FILTERS,
        actors: ["person-id"],
      }),
    { wrapper },
  );
  await waitFor(() =>
    expect(api.get).toHaveBeenCalledWith("/admin/usage/identities?ids=person-id"),
  );
  expect(result.current.actors["person-id"]).toBe("person-id");
  expect(api.get).toHaveBeenCalledTimes(1);
});

it("does not fetch directory options until the filter is opened", () => {
  const { result } = renderHook(
    () => useAnalyticsOptions("actors", "", false),
    { wrapper },
  );
  expect(result.current.fetchStatus).toBe("idle");
  expect(api.get).not.toHaveBeenCalled();
});

function batchResponseFor(path: string) {
  const specs = new URLSearchParams(path.split("?")[1] ?? "")
    .get("panels")!
    .split(",");
  const results = specs.map((spec) => {
    const [measure, metric, breakdown, top, interval] = spec.split(":");
    return sampleAnalytics(
      EMPTY_FILTERS,
      newPanel({
        measure: measure as ReturnType<typeof newPanel>["measure"],
        metric: metric as ReturnType<typeof newPanel>["metric"],
        breakdown: breakdown as ReturnType<typeof newPanel>["breakdown"],
        top: Number(top) as ReturnType<typeof newPanel>["top"],
        interval: (interval ?? "auto") as ReturnType<typeof newPanel>["interval"],
      }),
    );
  });
  return {
    window: results[0]!.window,
    freshness: results[0]!.freshness,
    results,
  };
}

it("loads a view of panels plus summary in one batch request and shares identical entries", async () => {
  const view = newView("operations");
  const panels = [summaryPanelSpec(view), ...view.panels];
  vi.mocked(api.get).mockImplementation(async (path) => batchResponseFor(path));

  const { result } = renderHook(
    () => useUsageAnalyticsBatch(EMPTY_FILTERS, panels),
    { wrapper },
  );
  await waitFor(() =>
    expect(
      [...result.current.values()].every((entry) => Boolean(entry.data)),
    ).toBe(true),
  );
  expect(api.get).toHaveBeenCalledTimes(1);
  const calledPath = vi.mocked(api.get).mock.calls[0]![0];
  expect(calledPath).toContain("/admin/usage/analytics/batch?period=7d&panels=");
  expect(
    result.current.get(analyticsPanelSpecKey(summaryPanelSpec(view)))?.data,
  ).toBe(result.current.get(analyticsPanelSpecKey(view.panels[1]!))?.data);
});

it("splits views over the panel cap into multiple batch requests", async () => {
  const panels = Array.from(
    { length: ANALYTICS_BATCH_MAX_PANELS + 3 },
    (_, i) =>
      newPanel({
        measure: (
          [
            "cost",
            "requests",
            "events",
            "total_tokens",
            "prompt_tokens",
            "completion_tokens",
            "cached_tokens",
            "cache_creation_tokens",
            "audio_input_tokens",
            "audio_output_tokens",
            "wallet_cost",
            "grant_cost",
            "allowance_cost",
            "exact_cost_events",
            "legacy_cost_events",
          ] as const
        )[i]!,
      }),
  );
  vi.mocked(api.get).mockImplementation(async (path) => batchResponseFor(path));

  const { result } = renderHook(
    () => useUsageAnalyticsBatch(EMPTY_FILTERS, panels),
    { wrapper },
  );
  await waitFor(() =>
    expect(
      panels.every((panel) =>
        Boolean(result.current.get(analyticsPanelSpecKey(panel))?.data),
      ),
    ).toBe(true),
  );
  expect(api.get).toHaveBeenCalledTimes(2);
  const counts = vi.mocked(api.get).mock.calls.map(([path]) =>
    new URLSearchParams(path.split("?")[1] ?? "").get("panels")!.split(",").length,
  );
  expect(counts).toEqual([ANALYTICS_BATCH_MAX_PANELS, 3]);
});

it("does not refetch analytics batch or single queries on window focus", async () => {
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false, staleTime: 0 },
    },
  });
  const customWrapper = ({ children }: PropsWithChildren) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  const panel = newPanel();
  vi.mocked(api.get).mockImplementation(async (path) =>
    path.includes("/analytics/batch")
      ? batchResponseFor(path)
      : sampleAnalytics(EMPTY_FILTERS, panel),
  );

  const batch = renderHook(
    () => useUsageAnalyticsBatch(EMPTY_FILTERS, [panel]),
    { wrapper: customWrapper },
  );
  const single = renderHook(() => useUsageAnalytics(EMPTY_FILTERS, panel), {
    wrapper: customWrapper,
  });
  await waitFor(() => {
    expect(batch.result.current.get(analyticsPanelSpecKey(panel))?.data).toBeTruthy();
    expect(single.result.current.data).toBeTruthy();
  });
  expect(api.get).toHaveBeenCalledTimes(2);

  // Mark every analytics query stale without refetching, then simulate window focus.
  await act(async () => {
    await client.invalidateQueries({
      queryKey: ["usage-analytics"],
      refetchType: "none",
    });
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    window.dispatchEvent(new Event("focus"));
    await Promise.resolve();
  });
  expect(api.get).toHaveBeenCalledTimes(2);
});

it("never calls the API in sample mode", async () => {
  const view = newView("operations");
  const { result } = renderHook(
    () =>
      useUsageAnalyticsBatch(
        EMPTY_FILTERS,
        [summaryPanelSpec(view), ...view.panels],
        sampleAnalytics,
      ),
    { wrapper },
  );
  await waitFor(() =>
    expect(
      [...result.current.values()].every((entry) => Boolean(entry.data)),
    ).toBe(true),
  );
  expect(api.get).not.toHaveBeenCalled();
});
