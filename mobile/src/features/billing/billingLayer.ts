import { translateApp } from "../../i18n/appTranslation";

export function billingLayerName(layer: string): string {
  switch (layer) {
    case "platform":
      return translateApp("Platform");
    case "resale":
      return translateApp("Resale");
    default:
      return translateApp("Other billing layer");
  }
}
