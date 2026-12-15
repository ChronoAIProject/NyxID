import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { DetailSection } from "@/components/shared/detail-section";
import { Badge } from "@/components/ui/badge";
import { metricLabel } from "@/schemas/billing-metrics";
import { formatBillingPrice, priceLabel } from "@/lib/billing-price";
import type { LanePricingView } from "@/schemas/platform-keys";
import type { DownstreamService, ServiceBilling } from "@/types/api";

type PricingService = {
  readonly billing?: ServiceBilling | null;
  readonly effective_platform_metric?: string;
  readonly declared_operations?: DownstreamService["declared_operations"];
  readonly x_channel_billing?: DownstreamService["x_channel_billing"];
};

function Rate({
  rate,
  metric,
  label,
  active,
}: {
  readonly rate: { credits_per_unit: string; sync_status?: string };
  readonly metric: string;
  readonly label?: string;
  readonly active: boolean;
}) {
  return (
    <div className="flex flex-wrap justify-between gap-2 type-body">
      <span>{label ?? priceLabel(metric)}</span>
      <span className="flex flex-wrap items-center gap-2 tabular-nums">
        <span>{formatBillingPrice(label ?? metric, rate.credits_per_unit, "row")}</span>
        <Badge variant={active ? "success" : "warning"}>
          {active
            ? translateUi("Synced")
            : rate.sync_status === "failed"
              ? translateUi("Failed")
              : rate.sync_status === "synced"
                ? translateUi("Configured, not charged")
                : translateUi("Pending")}
        </Badge>
      </span>
    </div>
  );
}

function LegacyPrice({ service }: { readonly service: PricingService }) {
  const price = service.billing?.platform_pricing;
  const metric =
    service.effective_platform_metric ?? service.billing?.platform_metric;
  return (
    <div className="space-y-2">
      <p className="type-secondary text-muted-foreground">
        {translateUi(
          "Legacy platform billing applies. The current plan rate may apply until a configured price is synchronized.",
        )}
      </p>
      {price?.sync_status === "synced" ? (
        <Rate
          rate={price}
          active
          metric={metric ?? translateUi("unit")}
        />
      ) : (
        <p className="type-secondary">
          {translateUi(
            "Current rate unavailable. Review Billing & Usage or contact an administrator before use.",
          )}
        </p>
      )}
    </div>
  );
}

function Lane({
  title,
  lane,
  service,
}: {
  readonly title: string;
  readonly lane?: LanePricingView | null;
  readonly service: PricingService;
}) {
  const synced = lane?.sync_status === "synced";
  return (
    <section className="space-y-3 rounded-lg border border-border/50 p-4">
      <h3 className="type-card-title">{title}</h3>
      {lane ? (
        <>
          {!synced &&
            (service.billing?.platform_billable ? (
              <LegacyPrice service={service} />
            ) : (
              <p className="type-secondary text-muted-foreground">
                {translateUi(
                  "The primary price is not synchronized. No NyxID platform charge applies until it is synchronized.",
                )}
              </p>
            ))}
          <Rate
            rate={lane}
            metric={lane.metric}
            active={synced}
          />
          {lane.components?.map((rate) => (
            <Rate
              key={rate.metric}
              rate={rate}
              metric={rate.metric}
              active={synced && rate.sync_status === "synced"}
            />
          ))}
          {!!lane.operations?.length && (
            <div className="space-y-2">
              <p className="type-field-label">
                {translateUi("Per-operation prices")}
              </p>
              <p className="type-secondary text-muted-foreground">
                {translateUi(
                  "A synchronized operation price replaces the primary request price. Other operations use the primary price. Pending components and operations do not add charges.",
                )}
              </p>
              {lane.operations.map((rate) => (
                <Rate
                  key={rate.operation}
                  rate={rate}
                  metric="requests"
                  label={`${service.declared_operations?.find((op) => op.operation === rate.operation)?.label ?? rate.label ?? rate.operation} · ${metricLabel("requests", 1)}`}
                  active={
                    synced &&
                    lane.metric === "requests" &&
                    rate.sync_status === "synced"
                  }
                />
              ))}
            </div>
          )}
        </>
      ) : (
        <p className="type-body">
          {translateUi(
            "Free of NyxID platform charges: no price is configured for this lane.",
          )}
        </p>
      )}
    </section>
  );
}

export function ServicePricing({
  service,
}: {
  readonly service: PricingService;
}) {
  useUiTranslation();
  const billing = service.billing;
  const lanes = Boolean(billing?.byok_pricing || billing?.platform_key_pricing);
  return (
    <DetailSection title={translateUi("Service Pricing")}>
      <div className="space-y-4 p-4">
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "Published service prices in credits. Billing availability, your credential and funding determine the charge. Your provider may charge separately for your own key.",
          )}
        </p>
        {lanes ? (
          <>
            <div className="grid gap-4 md:grid-cols-2">
              <Lane
                title={translateUi("NyxID Platform Key")}
                lane={billing?.platform_key_pricing}
                service={service}
              />
              <Lane
                title={translateUi("Your Own Key (BYOK) / shared OAuth app")}
                lane={billing?.byok_pricing}
                service={service}
              />
            </div>
            <p className="type-secondary">
              {translateUi(
                "No Credential: free of NyxID platform charges once credential lanes are configured.",
              )}
            </p>
          </>
        ) : billing?.platform_billable ? (
          <LegacyPrice service={service} />
        ) : (
          <p className="type-body">
            {translateUi("No NyxID platform usage price is configured.")}
          </p>
        )}
        {billing?.platform_charge_nyxid_credentials_only && (
          <p className="type-secondary text-muted-foreground">
            {translateUi(
              "Platform charges apply only to NyxID credentials and the shared OAuth app. Your own key and node credentials are exempt.",
            )}
          </p>
        )}
        {billing?.resale_billable && (
          <p className="type-secondary text-muted-foreground">
            {translateUi(
              "Additional platform-key resale charges may apply. Their current rate is unavailable here.",
            )}
          </p>
        )}
        {billing?.managed_execution && (
          <p className="type-secondary text-muted-foreground">
            {translateUi(
              "Managed execution uses a bounded server request with its configured model. Final charges follow metered usage and the published rates.",
            )}
          </p>
        )}
        {service.x_channel_billing && (
          <p className="type-secondary text-muted-foreground">
            {translateUi(
              "X channel activity is billed per adapter operation using the configured credential lane. Receiving and sending events can create separate charges.",
            )}{" "}
            {service.x_channel_billing.lane === "Your own key (BYOK)"
              ? translateUi("Channel lane: Your Own Key (BYOK).")
              : service.x_channel_billing.lane === "NyxID platform key"
                ? translateUi("Channel lane: NyxID Platform Key.")
                : translateUi("Channel lane is determined by the server.")}
          </p>
        )}
      </div>
    </DetailSection>
  );
}

export function ServicePricingIndicator({
  billing,
}: {
  readonly billing?: ServiceBilling | null;
}) {
  useUiTranslation();
  return (
    <Badge variant="secondary">
      {billing?.byok_pricing ||
      billing?.platform_key_pricing ||
      billing?.platform_billable ||
      billing?.resale_billable
        ? translateUi("Usage pricing · view service")
        : translateUi("No platform usage price")}
    </Badge>
  );
}
