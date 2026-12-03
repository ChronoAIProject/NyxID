import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { runtimeBilling, runtimeRate } from "@/test/pricing-alignment-fixture";
import { stageMachineRuntimeRateSchema } from "@/schemas/machine-runtime-rates";
import { MachineRuntimeRates } from "./machine-runtime-rates";

const mock = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", async (original) => ({
  ...(await original<typeof import("@/lib/api-client")>()),
  api: mock,
}));
function mount(canWrite = true) {
  render(
    <QueryClientProvider
      client={
        new QueryClient({
          defaultOptions: {
            queries: { retry: false },
            mutations: { retry: false },
          },
        })
      }
    >
      <MachineRuntimeRates canWrite={canWrite} />
    </QueryClientProvider>,
  );
}
describe("runtime rate management", () => {
  beforeEach(() => {
    mock.get.mockReset().mockResolvedValue(runtimeBilling);
    mock.post
      .mockReset()
      .mockImplementation(async (path: string) =>
        path.endsWith("resync")
          ? { rate_version: runtimeRate.rate_version, synced: false }
          : path.endsWith("retire")
            ? {
                rate_version: runtimeRate.rate_version,
                retired: true,
                historical_contracts_retained: true,
              }
            : runtimeRate,
      );
  });
  it("shows operator history without mutation controls", async () => {
    mount(false);
    expect(
      await screen.findByText("0.000040 credits / machine running second"),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /Stage|Resync|Retire/ }),
    ).not.toBeInTheDocument();
    expect(mock.get).toHaveBeenCalledWith("/admin/billing/runtime");
  });
  it("stages only the approved exact body and reports incomplete resync honestly", async () => {
    mount();
    await userEvent.click(
      await screen.findByRole("button", {
        name: "Stage approved runtime rate",
      }),
    );
    await waitFor(() =>
      expect(mock.post).toHaveBeenCalledWith("/admin/billing/runtime/rates", {
        profile_version: "remote-machine",
        credits_per_second: "0.000040",
      }),
    );
    expect(
      screen.getByLabelText("Approved credits per running second"),
    ).toHaveAttribute("readonly");
    await userEvent.click(screen.getByRole("button", { name: "Resync" }));
    expect(
      await screen.findByText(/Runtime rate is not synchronized/),
    ).toBeInTheDocument();
  });
  it("requires review before retirement and retains historical contracts", async () => {
    mount();
    await userEvent.click(
      await screen.findByRole("button", { name: "Retire runtime rate" }),
    );
    expect(mock.post).not.toHaveBeenCalled();
    expect(
      screen.getByText("Historical contracts retained"),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Confirm changes" }),
    );
    await waitFor(() =>
      expect(mock.post).toHaveBeenCalledWith(
        "/admin/billing/runtime/rates/runtime-rate-1/retire",
        {},
      ),
    );
  });
  it("shows API errors without reporting a successful change", async () => {
    mock.post.mockRejectedValue(new Error("Runtime rate staging unavailable"));
    mount();
    await userEvent.click(
      await screen.findByRole("button", {
        name: "Stage approved runtime rate",
      }),
    );
    expect(
      await screen.findByText("Runtime rate staging unavailable"),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Runtime rate staged\./)).not.toBeInTheDocument();
  });
  it.each(["0", "0.000041", "1e-5"])("rejects unapproved price %s", (price) => {
    expect(
      stageMachineRuntimeRateSchema.safeParse({
        profile_version: "remote-machine",
        credits_per_second: price,
      }).success,
    ).toBe(false);
  });
});
