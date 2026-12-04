import { render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { useAuthStore } from "@/stores/auth-store";
import { pricingModel } from "@/test/pricing-alignment-fixture";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { NyxBotPricing } from "./nyxbot-pricing";

const mock = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock("@/lib/api-client", async (original) => ({
  ...(await original<typeof import("@/lib/api-client")>()),
  api: mock,
}));
vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children: ReactNode; to: string }) => (
    <a href={to}>{children}</a>
  ),
}));
function mount() {
  render(
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      <NyxBotPricing modelId={pricingModel.id} />
    </QueryClientProvider>,
  );
}
beforeEach(() => {
  mock.get
    .mockReset()
    .mockResolvedValue({ models: [pricingModel], next_after: null });
  useAuthStore.setState({
    user: {
      id: "owner",
      capabilities: {
        enabled_features: [FEATURE_FLAG.INFERENCE_PLATFORM_MODELS],
      },
    } as never,
  });
});
it("shows public variant component prices next to the chosen model", async () => {
  mount();
  expect(
    await screen.findByText("0.000000000001 credits / input token"),
  ).toBeInTheDocument();
  expect(screen.getByText("quality: standard")).toBeInTheDocument();
  expect(
    screen.getByText(/does not add a second model tariff/),
  ).toBeInTheDocument();
  expect(
    screen.getByRole("link", { name: "View model prices", hidden: true }),
  ).toHaveAttribute("href", "/models");
});
it("makes no public model request when price discovery is disabled", () => {
  useAuthStore.setState({
    user: { id: "owner", capabilities: { enabled_features: [] } } as never,
  });
  mount();
  expect(mock.get).not.toHaveBeenCalled();
  expect(screen.getByText(/not enabled for this account/)).toBeInTheDocument();
});
it("keeps unavailable prices distinct from zero", async () => {
  mock.get.mockResolvedValue({
    models: [
      {
        ...pricingModel,
        retail_prices: [{ available: false, variant: {}, components: [] }],
      },
    ],
    next_after: null,
  });
  mount();
  expect(
    await screen.findByText("Retail prices unavailable"),
  ).toBeInTheDocument();
  expect(screen.queryByText("Free")).not.toBeInTheDocument();
});

it("does not claim a missing selection when explaining pricing without a chosen model", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
  client.setQueryData(["platform-models", "public", "owner"], {
    pages: [{ models: [{ id: pricingModel.id, display_name: pricingModel.display_name }], next_after: null }],
    pageParams: [""],
  });
  render(<QueryClientProvider client={client}><NyxBotPricing expanded /></QueryClientProvider>);
  expect(await screen.findByRole("link", { name: "View model prices" })).toBeInTheDocument();
  expect(screen.queryByText(/Selected model prices are unavailable/)).not.toBeInTheDocument();
  expect(screen.getByText(/Separately configured request or other orchestration fees/)).toBeInTheDocument();
  expect(mock.get).not.toHaveBeenCalled();
});

it("validates only the selected model when other inventory rows are minimal", () => {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
  client.setQueryData(["platform-models", "public", "owner"], {
    pages: [{ models: [{ id: "nyxid/other", display_name: "Other model" }, pricingModel], next_after: null }],
    pageParams: [""],
  });
  render(<QueryClientProvider client={client}><NyxBotPricing modelId={pricingModel.id} expanded /></QueryClientProvider>);
  expect(screen.getByText("0.000000000001 credits / input token")).toBeInTheDocument();
  expect(screen.getByText("quality: standard")).toBeInTheDocument();
  expect(mock.get).not.toHaveBeenCalled();
});
