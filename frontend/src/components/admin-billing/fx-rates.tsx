import { z } from "zod";
import { zodResolver } from "@hookform/resolvers/zod";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import {
  useBillingFxRates,
  useChangeBillingFxRate,
} from "@/hooks/use-billing-fx-rates";
import {
  createFxRateSchema,
  correctFxRateSchema,
  rederiveFxSchema,
} from "@/schemas/billing-fx-rates";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useChangeReview } from "@/components/shared/change-review-dialog";

export function BillingFxRates() {
  useUiTranslation();
  const rates = useBillingFxRates();
  return (
    <Card>
      <CardHeader>
        <CardTitle>{translateUi("USD / SGD invoice exchange rates")}</CardTitle>
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "Exchange rates provide SGD equivalents for eligible USD tax invoices. They do not change credit prices. Corrections preserve history and require an explicit reason; invoice corrections must name each invoice.",
          )}
        </p>
      </CardHeader>
      <CardContent className="space-y-4">
        {rates.isLoading && <p>{translateUi("Loading exchange rates…")}</p>}
        {rates.error && (
          <ErrorBanner
            message={rates.error.message}
            onRetry={() => void rates.refetch()}
          />
        )}
        {rates.data && (
          <>
            <FxForm action="create" />
            {rates.data.length === 0 && (
              <p>{translateUi("No invoice exchange rates are configured.")}</p>
            )}
            {rates.data.map((rate) => (
              <section
                key={rate.id}
                className="space-y-2 rounded-lg border border-border/50 p-4"
              >
                <p className="type-body">
                  {translateUi("1 USD = {{rate}} SGD", {
                    rate: rate.rate_decimal,
                  })}{" "}
                  · {rate.effective_date} · {rate.source}
                </p>
                <p className="type-code break-all">{rate.id}</p>
                <p className="type-secondary">
                  {translateUi("Created")} {rate.created_at} · {rate.status}
                </p>
                {rate.superseded_by_id && (
                  <p className="type-secondary break-all">
                    {translateUi("Replacement rate ID")}:{" "}
                    {rate.superseded_by_id}
                  </p>
                )}
                <details>
                  <summary className="cursor-pointer type-action-link">
                    {translateUi("Correct exchange rate")}
                  </summary>
                  <FxForm action="supersede" rateId={rate.id} />
                </details>
                <details>
                  <summary className="cursor-pointer type-action-link">
                    {translateUi("Correct named invoice summaries")}
                  </summary>
                  <FxForm action="rederive" rateId={rate.id} />
                </details>
              </section>
            ))}
          </>
        )}
      </CardContent>
    </Card>
  );
}

const inputSchema = z.object({
  rate_decimal: z.string(),
  effective_date: z.string(),
  source: z.string(),
  reason: z.string(),
  invoices: z.string(),
});
type Input = z.infer<typeof inputSchema>;
function FxForm({
  action,
  rateId = "",
}: {
  readonly action: "create" | "supersede" | "rederive";
  readonly rateId?: string;
}) {
  const change = useChangeBillingFxRate();
  const form = useAppForm<Input>({
    resolver: zodResolver(inputSchema),
    defaultValues: {
      rate_decimal: "",
      effective_date: "",
      source: "",
      reason: "",
      invoices: "",
    },
  });
  const review = useChangeReview<Parameters<typeof change.mutateAsync>[0]>(
    async (body) => {
      await change.mutateAsync(body);
    },
    false,
    `${action}:${rateId}`,
  );
  const submit = (input: Input) => {
    const parsed =
      action === "create"
        ? createFxRateSchema.safeParse({
            base_currency: "USD",
            quote_currency: "SGD",
            ...input,
          })
        : action === "supersede"
          ? correctFxRateSchema.safeParse(input)
          : rederiveFxSchema.safeParse({
              fx_rate_id: rateId,
              reason: input.reason,
              lago_invoice_ids: input.invoices.split(/\s*,\s*/).filter(Boolean),
            });
    if (!parsed.success) {
      const issue = parsed.error.issues[0]!;
      form.setError(
        (issue.path[0] === "lago_invoice_ids"
          ? "invoices"
          : issue.path[0]) as keyof Input,
        { message: issue.message },
      );
      return;
    }
    const body =
      action === "create"
        ? { action, body: createFxRateSchema.parse(parsed.data) }
        : action === "supersede"
          ? { action, id: rateId, body: correctFxRateSchema.parse(parsed.data) }
          : { action, body: rederiveFxSchema.parse(parsed.data) };
    review.review(body, [
      {
        field: translateUi("Invoice exchange-rate change"),
        before: rateId || "—",
        after:
          action === "rederive"
            ? `${input.invoices}: ${input.reason}`
            : `${input.rate_decimal}: ${input.source || input.reason}`,
      },
    ]);
  };
  const fields =
    action === "create"
      ? (["rate_decimal", "effective_date", "source"] as const)
      : action === "supersede"
        ? (["rate_decimal", "reason"] as const)
        : (["invoices", "reason"] as const);
  const labels = {
    rate_decimal: translateUi("SGD per USD"),
    effective_date: translateUi("Effective date"),
    source: translateUi("Source"),
    reason: translateUi("Correction reason"),
    invoices: translateUi("Invoice IDs (comma-separated, up to 20)"),
  };
  return (
    <Form {...form}>
      <form
        className="space-y-3 py-3"
        onSubmit={(event) => void form.handleSubmit(submit)(event)}
      >
        {review.dialog}
        {fields.map((name) => (
          <FormField
            key={name}
            control={form.control}
            name={name}
            render={({ field }) => (
              <FormItem>
                <FormLabel>{labels[name]}</FormLabel>
                <FormControl>
                  <Input
                    {...field}
                    type={name === "effective_date" ? "date" : "text"}
                  />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
        ))}
        {change.error && <ErrorBanner message={change.error.message} />}
        {change.data && (
          <p role="status" className="type-secondary">
            {translateUi("Exchange-rate change saved.")}
          </p>
        )}
        {change.data && "affected_snapshot_invoice_ids" in change.data && (
          <div className="space-y-2 type-secondary break-all">
            <p>
              {translateUi("Replacement rate ID")}:{" "}
              {change.data.replacement_rate.id}
            </p>
            <p>
              {translateUi("Affected existing invoice snapshots")}:{" "}
              {change.data.affected_snapshot_invoice_ids.join(", ") || "—"}
            </p>
            <p>
              {translateUi(
                "Affected IDs list existing snapshots only. Invoices without a snapshot are not included. Use the replacement rate ID and name every invoice that needs correction.",
              )}
            </p>
          </div>
        )}
        {change.data && "completed_invoice_ids" in change.data && (
          <p className="type-secondary break-all">
            {translateUi("Corrected invoice summaries")}:{" "}
            {change.data.completed_invoice_ids?.join(", ")}
          </p>
        )}
        <Button type="submit" disabled={change.isPending}>
          {action === "create"
            ? translateUi("Create exchange rate")
            : translateUi("Review correction")}
        </Button>
      </form>
    </Form>
  );
}
