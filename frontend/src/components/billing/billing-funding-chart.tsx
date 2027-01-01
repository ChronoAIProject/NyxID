import { BILLING_FIELD_LABELS } from "@/lib/billing-sections";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { creditsLabel, knownTotal } from "@/lib/billing-display";
import type { BillingUsageRow } from "@/schemas/billing";

const lanes = [
  {
    key: "grant_credits_micros",
    get label() {
      return translateUi("Credit grants");
    },
    color: "var(--color-success)",
  },
  {
    key: "allowance_credits_micros",
    get label() {
      return translateUi("Allowances");
    },
    color: "var(--color-warning)",
  },
  {
    key: "wallet_credits_micros",
    get label() {
      return translateUi("Wallet");
    },
    color: "var(--color-info)",
  },
] as const;

function percentage(value: bigint, total: bigint) {
  if (total <= 0n || value <= 0n) return 0;
  // Keep the bar visual-only. Exact values remain the source of truth in the
  // legend and the details disclosure; two decimal places are enough here.
  return Math.min(100, Number((value * 10_000n) / total) / 100);
}

export function BillingFundingChart({ rows }: { rows: BillingUsageRow[] }) {
  const { t } = useUiTranslation();
  if (rows.some((row) => row.funding_pending)) {
    return (
      <section className="funding-visual" aria-label={t("Funding composition")}>
        <h4>{t("Funding composition")}</h4>
        <p className="fine-print" role="status">{t("Pending")}</p>
      </section>
    );
  }
  const estimated = creditsLabel(rows, "estimated_credits_micros");
  const values = lanes.map((lane) => ({
    ...lane,
    display: creditsLabel(rows, lane.key),
    known: knownTotal(rows, lane.key),
  }));
  const totalKnown = values.reduce((sum, lane) => sum + lane.known.sum, 0n);
  const incomplete = Math.max(
    estimated.unknown,
    ...values.map((lane) => lane.display.unknown),
  );
  const hasFundingShares =
    totalKnown > 0n &&
    values.every((lane) => lane.known.sum >= 0n && !lane.known.unpricedReturn);
  const describedLanes = values.filter((lane) =>
    hasFundingShares
      ? lane.known.sum > 0n
      : !lane.known.unpricedReturn && lane.known.unknown < rows.length,
  );
  const barLabel = describedLanes.length > 0
    ? describedLanes
        .map((lane) =>
          hasFundingShares
            ? t("{{label}}: {{amount}} credits ({{percent}}%)", {
                label: lane.label,
                amount: lane.display.text,
                percent: percentage(lane.known.sum, totalKnown),
              })
            : t("{{label}}: {{value}} {{unit}}", {
                label: lane.label,
                value: lane.display.text,
                unit: t("credits"),
              }),
        )
        .join(", ")
    : t("No known funding values for this period");

  return (
    <section className="funding-visual" aria-label={t("Funding composition")}>
      <header>
        <div>
          <h4>{t("Funding composition")}</h4>
          <p className="fine-print">{t("How the estimated period cost is covered")}</p>
        </div>
        <strong className="funding-visual-total">
          {estimated.text} <small>{t("credits")}</small>
        </strong>
      </header>
      <div
        className={`funding-track${hasFundingShares ? "" : " funding-track-empty"}`}
        role="img"
        aria-label={t("{{value}}: {{barLabel}}", { value: incomplete > 0 ? t("Known funding") : t(BILLING_FIELD_LABELS.funding), barLabel: barLabel })}
      >
        {hasFundingShares && values.map((lane) => (
          <span
            aria-hidden="true"
            className="funding-segment"
            key={lane.key}
            style={{
              backgroundColor: lane.color,
              width: `${percentage(lane.known.sum, totalKnown)}%`,
            }}
          />
        ))}
      </div>
      <div className="funding-visual-legend">
        {values.map((lane) => (
          <div className="funding-legend-item" key={lane.key}>
            <span
              aria-hidden="true"
              className="funding-legend-swatch"
              style={{ backgroundColor: lane.color }}
            />
            <span>
              <span className="funding-legend-label">{lane.label}</span>
              <strong>
                {lane.display.unknown > 0 && !lane.display.partial
                  ? t("Unavailable")
                  : `${lane.display.text}${t(" credits")}`}
              </strong>
            </span>
          </div>
        ))}
      </div>
      {incomplete > 0 && (
        <p className="fine-print funding-visual-note">{t("Some funding values are unavailable. The bar shows only known funding and the displayed estimated cost remains a lower bound where marked ≥.")}</p>
      )}
    </section>
  );
}
