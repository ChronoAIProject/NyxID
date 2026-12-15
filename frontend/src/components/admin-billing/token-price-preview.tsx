import { formatBillingPrice, isTokenMetric } from "@/lib/billing-price";
import { validUnitPrice } from "@/schemas/billing-metrics";

export function TokenPricePreview({
  metric,
  value,
}: {
  readonly metric?: string | null;
  readonly value?: string;
}) {
  if (!metric || !isTokenMetric(metric) || !value || !validUnitPrice(value.trim())) return null;
  return (
    <span className="type-secondary tabular-nums text-muted-foreground">
      {formatBillingPrice(metric, value.trim(), "row")}
    </span>
  );
}
