import { BILLING_FIELD_LABELS } from "@/lib/billing-sections";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState, type ReactNode } from "react";
import { ChevronDown, Search } from "lucide-react";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { AnalyticsSelect } from "@/components/billing-analytics/filter-picker";
import { type BillingCatalog } from "@/lib/billing-display";
import { dimensions, groupRows, type Dimension } from "@/lib/billing-usage";
import { billingUsageGroupSchema, type BillingUsageRow, type BillingUsageTotals } from "@/schemas/billing";
import {
  ExpandableUsage,
  ServiceUsage,
  UsageMetricsDisclosure,
} from "./billing-usage-details";
import { usageGroupCount } from "./usage-group-count";
import { BillingQuantityChart, type QuantityChartSelection } from "./billing-quantity-chart";
import { BillingFundingChart } from "./billing-funding-chart";

export function BillingUsageExplorer({
  catalog,
  rows,
  totals,
  dimension,
  onDimensionChange,
  view,
  fallback,
}: {
  catalog: BillingCatalog;
  rows: BillingUsageRow[];
  totals?: BillingUsageTotals;
  dimension: Dimension;
  onDimensionChange: (value: Dimension) => void;
  view: "charts" | "explorer";
  fallback?: ReactNode;
}) {
  useUiTranslation();
  const [groupSearch, setGroupSearch] = useState({ dimension, query: "" });
  const query = groupSearch.dimension === dimension ? groupSearch.query : "";
  if (groupSearch.dimension !== dimension) setGroupSearch({ dimension, query: "" });
  const [chartSelection, setChartSelection] = useState<QuantityChartSelection>({});
  if (fallback) return fallback;
  const groups = groupRows(catalog, rows, dimension);
  const needle = query.trim().toLowerCase();
  const detailRows = needle
    ? groups
        .filter((group) => group.name.toLowerCase().includes(needle))
        .flatMap((group) => group.rows)
    : rows;
  return (
    <Card className="usage-results usage-explorer">
      {view === "explorer" && <CardHeader className="usage-explorer-heading">
        <div>
          <CardTitle>{translateUi("Usage overview")}</CardTitle>
          <p className="text-14 text-muted-foreground">{translateUi("Compare metered quantities and see how your usage is funded.")}</p>
        </div>
        {rows.length > 0 && (
          <span className="usage-group-count">
            {usageGroupCount(dimension, groups.length)}
          </span>
        )}
      </CardHeader>}
      <CardContent>
        {rows.length === 0 && (
          <p className="empty-inline">{translateUi("No usage in this period.")}</p>
        )}
        {rows.length > 0 && view !== "explorer" && (
          <div className="usage-overview-visuals">
            <BillingQuantityChart selection={chartSelection} onSelectionChange={setChartSelection} rows={rows} catalog={catalog} overview />
            <BillingFundingChart rows={rows} />
          </div>
        )}
        {rows.length > 0 && view === "explorer" && (
          <UsageMetricsDisclosure rows={rows} totals={totals} />
        )}
        {rows.length > 0 && view === "explorer" && (
          <details open className="usage-group-disclosure">
            <summary>
              <ChevronDown
                size={14}
                className="disclosure-arrow"
                aria-hidden="true"
              />{translateUi("Explore by service, model or agent")}</summary>
            {rows.length > 0 && (
              <div className="usage-explorer-controls">
                <AnalyticsSelect
                  label={translateUi(BILLING_FIELD_LABELS.groupBy)}
                  inline
                  value={dimension}
                  onChange={(value) => {
                    const group = billingUsageGroupSchema.safeParse(value);
                    if (group.success) onDimensionChange(group.data);
                  }}
                  options={Object.entries(dimensions).map(([value, label]) => ({
                    value,
                    label,
                  }))}
                />
                <div className="usage-search">
                  <Search size={14} aria-hidden="true" />
                  <Input
                    aria-label={translateUi(BILLING_FIELD_LABELS.searchUsageGroups)}
                    placeholder={translateUi("Search {{value1}}s", { value1: dimensions[dimension].toLowerCase() })}
                    value={query}
                    onChange={(event) => setGroupSearch({ dimension, query: event.target.value })}
                  />
                </div>
              </div>
            )}
            {!rows.length || (dimension === "service" && !needle) ? (
              <ServiceUsage catalog={catalog} rows={rows} />
            ) : (
              <ExpandableUsage
                catalog={catalog}
                rows={detailRows}
                dimension={dimension}
              />
            )}
          </details>
        )}
      </CardContent>
    </Card>
  );
}
