import { Link } from "@tanstack/react-router";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useFeature } from "@/hooks/use-feature-flag";
import { usePlatformModels } from "@/hooks/use-platform-models";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { publicModelSchema } from "@/schemas/platform-models";
import { PriceRows } from "@/components/platform-models/shared";

export function NyxBotPricing({
  modelId,
  expanded = false,
}: {
  readonly modelId?: string;
  readonly expanded?: boolean;
}) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.INFERENCE_PLATFORM_MODELS);
  const models = usePlatformModels();
  const selectedModel = modelId
    ? models.data?.pages
        .map((page) => page.models.find((row) => row.id === modelId))
        .find((row) => row !== undefined)
    : undefined;
  const model = selectedModel ? publicModelSchema.parse(selectedModel) : undefined;
  const content = (
    <div className="space-y-3 py-3 type-secondary text-muted-foreground">
      <p>
        {translateUi(
          "When NyxBot uses a Platform Model, its orchestration does not add a second model tariff. Connected paid tools and CMA sandboxes are billed separately at their published rates.",
        )}
      </p>
      <p>
        {translateUi(
          "Separately configured request or other orchestration fees can still apply. Legacy model connections use their service prices.",
        )}
      </p>
      {enabled ? (
        <>
          {models.isLoading && <p>{translateUi("Loading models…")}</p>}
          {(models.error ||
            (modelId && (!model || model.retail_prices.length === 0))) && (
            <p>
              {translateUi(
                "Selected model prices are unavailable here. Open Platform Models to review available models and price variants. Missing prices do not mean free usage.",
              )}
            </p>
          )}
          {model?.retail_prices.map((price, index) => (
            <section key={index} className="rounded-lg border border-border/50">
              <p className="px-4 pt-3 type-field-label">
                {Object.entries(price.variant)
                  .map(([key, value]) => `${key}: ${value}`)
                  .join(" · ") || translateUi("Retail prices")}
              </p>
              {price.available ? (
                <PriceRows components={price.components} />
              ) : (
                <p className="p-4">
                  {translateUi("Retail prices unavailable")}
                </p>
              )}
            </section>
          ))}
          <Link to="/models" className="type-action-link text-primary-text">
            {translateUi("View model prices")}
          </Link>
        </>
      ) : (
        <p>
          {translateUi(
            "Review the selected model connection's service prices. Platform Model price discovery is not enabled for this account.",
          )}
        </p>
      )}
      {!enabled && (
        <Link to="/keys" className="type-action-link text-primary-text">
          {translateUi("AI Services")}
        </Link>
      )}
    </div>
  );
  return expanded ? (
    content
  ) : (
    <details className="max-w-lg type-secondary text-muted-foreground">
      <summary className="cursor-pointer type-action-link">
        {translateUi("NyxBot pricing")}
      </summary>
      {content}
    </details>
  );
}
