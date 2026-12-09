import {
  focusManager,
  QueryClient,
  QueryClientProvider,
} from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { api } from "@/lib/api-client";
import {
  ANALYTICS_BATCH_MAX_PANELS,
  EMPTY_FILTERS,
  newPanel,
  newView,
} from "@/lib/usage-analytics";
import { sampleAnalytics } from "./sample-data";
import { AnalyticsCanvas } from "./analytics-canvas";
import type { AnalyticsPanel, AnalyticsView } from "@/schemas/usage-analytics";

vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api-client")>()),
  api: { get: vi.fn() },
}));

function buildBatchResponse(path: string) {
  const specs = new URLSearchParams(path.split("?")[1] ?? "")
    .get("panels")!
    .split(",");
  const results = specs.map((spec) => {
    const [measure, metric, breakdown, top, interval] = spec.split(":");
    return sampleAnalytics(
      EMPTY_FILTERS,
      newPanel({
        measure: measure as AnalyticsPanel["measure"],
        metric: metric as AnalyticsPanel["metric"],
        breakdown: breakdown as AnalyticsPanel["breakdown"],
        top: Number(top) as AnalyticsPanel["top"],
        interval: (interval ?? "auto") as AnalyticsPanel["interval"],
      }),
    );
  });
  return {
    window: results[0]!.window,
    freshness: results[0]!.freshness,
    results,
  };
}

function renderCanvas(
  view: AnalyticsView,
  options: {
    client?: QueryClient;
    sample?: typeof sampleAnalytics;
  } = {},
) {
  const client =
    options.client ??
    new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return {
    client,
    ...render(
      <QueryClientProvider client={client}>
        <TooltipProvider>
          <AnalyticsCanvas
            view={view}
            onChange={() => {}}
            sample={options.sample}
          />
        </TooltipProvider>
      </QueryClientProvider>,
    ),
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      readonly callback: IntersectionObserverCallback;
      constructor(callback: IntersectionObserverCallback) {
        this.callback = callback;
      }
      observe(target: Element) {
        this.callback(
          [{ target, isIntersecting: true } as IntersectionObserverEntry],
          this as unknown as IntersectionObserver,
        );
      }
      unobserve() {}
      disconnect() {}
    },
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

it("loads the Operations dashboard and summary with one batch request", async () => {
  vi.mocked(api.get).mockImplementation(async (path) =>
    buildBatchResponse(path),
  );
  const view = newView("operations");
  renderCanvas(view);

  await waitFor(() =>
    expect(screen.getByText("Active users")).toBeInTheDocument(),
  );
  expect(api.get).toHaveBeenCalledTimes(1);
  expect(vi.mocked(api.get).mock.calls[0]![0]).toMatch(
    /^\/admin\/usage\/analytics\/batch\?period=7d&panels=/,
  );
  expect(screen.getAllByRole("article")).toHaveLength(view.panels.length);
});

it("splits a view over the panel cap into multiple batch requests", async () => {
  vi.mocked(api.get).mockImplementation(async (path) =>
    buildBatchResponse(path),
  );
  const measures = [
    "cost",
    "requests",
    "events",
    "exact_cost_events",
    "legacy_cost_events",
    "unknown_cost_events",
    "total_tokens",
    "prompt_tokens",
    "completion_tokens",
    "cached_tokens",
    "cache_creation_tokens",
    "audio_input_tokens",
    "audio_output_tokens",
    "wallet_cost",
  ] as const;
  const view: AnalyticsView = {
    ...newView("operations"),
    panels: measures.map((measure, i) =>
      newPanel({ title: `Panel ${i + 1}`, measure, chart: "bar" }),
    ),
  };
  renderCanvas(view);

  await waitFor(() =>
    expect(screen.getByText("Active users")).toBeInTheDocument(),
  );
  expect(api.get).toHaveBeenCalledTimes(2);
  const chunkSizes = vi.mocked(api.get).mock.calls.map(([path]) =>
    new URLSearchParams(path.split("?")[1] ?? "")
      .get("panels")!
      .split(",").length,
  );
  expect(chunkSizes).toEqual([ANALYTICS_BATCH_MAX_PANELS, 2]);
});

it("shows per-panel errors when a batch fails and retries successfully", async () => {
  let fail = true;
  vi.mocked(api.get).mockImplementation(async (path) => {
    if (fail) throw new Error("Analytics batch timed out");
    return buildBatchResponse(path);
  });
  const view: AnalyticsView = {
    ...newView("operations"),
    panels: [
      newPanel({ title: "Spend", measure: "cost", chart: "bar" }),
      newPanel({ title: "Traffic", measure: "requests", chart: "bar" }),
    ],
  };
  renderCanvas(view);

  await waitFor(() =>
    expect(screen.getAllByText("Analytics batch timed out")).toHaveLength(2),
  );
  expect(api.get).toHaveBeenCalledTimes(1);

  fail = false;
  await userEvent.click(screen.getAllByRole("button", { name: "Retry" })[0]!);

  await waitFor(() =>
    expect(screen.queryByText("Analytics batch timed out")).not.toBeInTheDocument(),
  );
  expect(screen.getByText("Active users")).toBeInTheDocument();
  expect(api.get).toHaveBeenCalledTimes(2);
});

it("does not refetch analytics batches when the browser window regains focus", async () => {
  vi.mocked(api.get).mockImplementation(async (path) =>
    buildBatchResponse(path),
  );
  const view: AnalyticsView = {
    ...newView("operations"),
    panels: [newPanel({ title: "Spend", measure: "cost", chart: "bar" })],
  };
  const { client } = renderCanvas(view);

  await waitFor(() =>
    expect(screen.getByText("Active users")).toBeInTheDocument(),
  );
  expect(api.get).toHaveBeenCalledTimes(1);

  await act(async () => {
    // Even when marked stale, window focus must not trigger a refetch.
    await client.invalidateQueries({
      queryKey: ["usage-analytics"],
      refetchType: "none",
    });
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    window.dispatchEvent(new Event("focus"));
    await Promise.resolve();
  });
  expect(api.get).toHaveBeenCalledTimes(1);
});

it("never calls the API in sample mode", async () => {
  renderCanvas(newView("operations"), { sample: sampleAnalytics });
  await waitFor(() =>
    expect(screen.getByText("Active users")).toBeInTheDocument(),
  );
  expect(api.get).not.toHaveBeenCalled();
});
