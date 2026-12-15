import { translateUi } from "@/i18n/use-ui-translation";
import { BILLING_UNITS, metricLabel } from "@/schemas/billing-metrics";
import { perMillionTokens } from "../../../shared/tokenPrice";
import { getFormattingLocale } from "./formatting-locale";

export function isTokenMetric(metric: string): boolean {
  return BILLING_UNITS[metric as keyof typeof BILLING_UNITS]?.tokenFamily === true;
}

export function priceLabel(metric: string): string {
  switch (metric) {
    case "input_tokens": return translateUi("Input");
    case "output_tokens": return translateUi("Output");
    case "cache_read_tokens": return translateUi("Cache read");
    case "cache_write_tokens": return translateUi("Cache write");
    case "reasoning_tokens": return translateUi("Reasoning");
    case "image_input_tokens": return translateUi("Image input");
    case "image_output_tokens": return translateUi("Image output");
    case "audio_input_tokens": return translateUi("Audio input");
    case "audio_output_tokens": return translateUi("Audio output");
    default: return metricLabel(metric);
  }
}

/** Use 'row' when a separate label already identifies the token class. */
export function formatBillingPrice(
  metric: string,
  raw: string,
  mode: "inline" | "row" | "admin" | "reported" = "inline",
): string {
  const base = () => translateUi("{{amount}} credits / {{unit}}", {
    amount: raw,
    unit: metricLabel(metric, 1),
  });
  const amount = isTokenMetric(metric) ? perMillionTokens(raw, getFormattingLocale()) : null;
  if (amount === null) return base();
  const price = tokenPrice(amount, mode === "reported");
  if (mode === "admin") return `${base()} (${price})`;
  if (mode === "row" || metric === "tokens") return price;
  return translateUi("{{metric}}: {{price}}", { metric: priceLabel(metric), price });
}

function tokenPrice(amount: string, reported: boolean): string {
  if (amount === "0") return translateUi("Free");
  if (reported) return translateUi("{{amount}} credits / 1M reported tokens", { amount });
  if (amount === "1") return translateUi("1 credit / 1M tokens");
  return translateUi("{{amount}} credits / 1M tokens", { amount });
}
