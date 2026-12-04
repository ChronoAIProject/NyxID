import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { paidServiceBilling } from "@/test/pricing-alignment-fixture";
import { ServicePricing } from "./service-pricing";

describe("published service prices", () => {
  it("shows exact primary, component and declared operation prices without private fields", () => {
    const billing = {
      ...paidServiceBilling,
      platform_pricing_cleanup_metric_code: "private-lago-code",
      platform_pricing: {
        credits_per_unit: "9",
        sync_error: "secret-provider-error",
        sync_status: "failed" as const,
      },
    };
    render(
      <ServicePricing
        service={{
          billing,
          declared_operations: [
            { operation: "send_dm", label: "Send a direct message" },
          ],
          x_channel_billing: { lane: "Your own key (BYOK)" },
        }}
      />,
    );
    expect(
      screen.getByText("0.015 credits / Send a direct message · request"),
    ).toBeInTheDocument();
    expect(
      screen.getByText("0.000000000001 credits / voice second"),
    ).toBeInTheDocument();
    expect(screen.getByText("0 credits / request")).toBeInTheDocument();
    expect(screen.getByText("Failed")).toBeInTheDocument();
    expect(screen.getByText(/No Credential:/)).toBeInTheDocument();
    expect(screen.getByText(/Channel lane: Your Own Key/)).toBeInTheDocument();
    expect(document.body.textContent).not.toMatch(
      /private-lago-code|secret-provider-error/,
    );
  });
  it.each(["pending", "failed"] as const)(
    "uses legacy disclosure for a %s primary, even when extras synced",
    (status) => {
      render(
        <ServicePricing
          service={{
            billing: {
              ...paidServiceBilling,
              platform_key_pricing: {
                ...paidServiceBilling.platform_key_pricing,
                sync_status: status,
              },
              byok_pricing: null,
            },
          }}
        />,
      );
      expect(
        screen.getByText(/Legacy platform billing applies/),
      ).toBeInTheDocument();
      expect(screen.getByText(/Current rate unavailable/)).toBeInTheDocument();
      expect(
        screen.getAllByText("Configured, not charged").length,
      ).toBeGreaterThan(0);
    },
  );
  it("does not call an unpriced legacy plan free", () => {
    render(
      <ServicePricing service={{ billing: { platform_billable: true } }} />,
    );
    expect(screen.getByText(/Current rate unavailable/)).toBeInTheDocument();
    expect(document.body.textContent).not.toMatch(/free/i);
  });
  it("shows the synchronized legacy price in its backend unit", () => {
    render(
      <ServicePricing
        service={{
          effective_platform_metric: "input_tokens",
          billing: {
            platform_billable: true,
            platform_pricing: {
              credits_per_unit: "0.000000000001",
              sync_status: "synced",
            },
          },
        }}
      />,
    );
    expect(
      screen.getByText("0.000000000001 credits / input token"),
    ).toBeInTheDocument();
  });
  it("keeps absent lanes, no-auth, credential exemptions and resale distinct", () => {
    render(
      <ServicePricing
        service={{
          billing: {
            byok_pricing: paidServiceBilling.byok_pricing,
            platform_charge_nyxid_credentials_only: true,
            resale_billable: true,
          },
        }}
      />,
    );
    expect(
      screen.getByText(/no price is configured for this lane/),
    ).toBeInTheDocument();
    expect(
      screen.getByText(/Your own key and node credentials are exempt/),
    ).toBeInTheDocument();
    expect(
      screen.getByText(/Additional platform-key resale/),
    ).toBeInTheDocument();
  });
  it("does not activate operation prices on a non-request primary", () => {
    render(
      <ServicePricing
        service={{
          billing: {
            platform_key_pricing: {
              metric: "tokens",
              credits_per_unit: "1",
              sync_status: "synced",
              operations: [
                {
                  operation: "read",
                  credits_per_unit: "2",
                  sync_status: "synced",
                },
              ],
            },
          },
        }}
      />,
    );
    expect(
      screen.getAllByText("Configured, not charged").length,
    ).toBeGreaterThan(0);
  });
});
