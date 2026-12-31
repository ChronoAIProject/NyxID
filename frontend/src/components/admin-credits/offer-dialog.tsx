import { useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { useSaveOffer } from "@/hooks/use-admin-credit-offers";
import { offerErrorReason } from "@/hooks/use-credit-offers";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import {
  decimalCredits,
  formatCreditAmount,
  parseCredits,
} from "@/lib/credits";
import { changedFields } from "@/lib/form-changes";
import { allocationAmountSchema } from "@/schemas/billing-credits";
import {
  offerFormSchema,
  type AdminOffer,
  type OfferForm,
  type OfferTerms,
} from "@/schemas/credit-offers";
import type { DownstreamService } from "@/types/api";
import { ServicePicker } from "./credit-pickers";
import { ServiceLimitsEditor } from "./service-limits-editor";

function localTime(timestamp: string) {
  const date = new Date(timestamp);
  return new Date(date.getTime() - date.getTimezoneOffset() * 60000)
    .toISOString()
    .slice(0, -1);
}

function initialValues(offer?: AdminOffer): OfferForm {
  const expiry = offer?.expiry;
  return {
    title: offer?.title ?? "",
    amount: offer?.amount ?? "",
    starts_at: offer ? localTime(offer.starts_at) : "",
    ends_at: offer ? localTime(offer.ends_at) : "",
    expiryKind: expiry && "at" in expiry ? "at" : "days",
    days: expiry && "days" in expiry ? String(expiry.days) : "1",
    at: expiry && "at" in expiry ? localTime(expiry.at) : "",
    audience: offer?.audience ?? "both",
    join_at: offer ? localTime(offer.join_at) : "",
    max_claims: String(offer?.max_claims ?? 1),
    all_services: offer?.all_services ?? true,
    service_refs: offer?.service_refs ?? [],
    service_limits: offer?.service_limits ?? [],
  };
}

function terms({ expiryKind, days, at, ...value }: OfferForm): OfferTerms {
  return {
    ...value,
    starts_at: new Date(value.starts_at).toISOString(),
    ends_at: new Date(value.ends_at).toISOString(),
    expiry:
      expiryKind === "days"
        ? { days: Number(days) }
        : { at: new Date(at).toISOString() },
    join_at: new Date(value.join_at || value.starts_at).toISOString(),
    max_claims: Number(value.max_claims),
    service_refs: value.all_services ? [] : value.service_refs,
  };
}

export type OfferServices = {
  services: readonly DownstreamService[];
  servicesUnavailable: boolean;
  retryServices?: () => void;
};

export function OfferDialog({
  offer,
  onClose,
  services,
  servicesUnavailable,
  retryServices,
}: OfferServices & {
  offer?: AdminOffer;
  onClose: (saved: boolean) => void;
}) {
  const { t } = useUiTranslation();
  const [requestId] = useState(() => crypto.randomUUID());
  const busy = useRef(false);
  const locked = Boolean(offer?.count);
  const form = useAppForm<OfferForm>({
    resolver: zodResolver(offerFormSchema(offer?.count ?? 0)),
    defaultValues: initialValues(offer),
    mode: "onChange",
  });
  const save = useSaveOffer();
  const value = form.watch();
  const { isDirty, isValid, isSubmitting } = form.formState;
  const blocked =
    servicesUnavailable &&
    (!value.all_services || value.service_limits.length > 0);
  const limit = Number(value.max_claims);
  const maximum =
    allocationAmountSchema.safeParse(value.amount).success &&
    Number.isSafeInteger(limit) &&
    limit > 0
      ? decimalCredits(parseCredits(value.amount) * BigInt(limit))
      : null;
  const reason = offerErrorReason(save.error);
  async function submit(values: OfferForm) {
    if (busy.current || blocked) return;
    busy.current = true;
    try {
      const next = terms(values);
      if (offer) {
        const changes = changedFields(terms(initialValues(offer)), next);
        if (!Object.keys(changes).length) return;
        await save.mutateAsync({
          id: offer.id,
          version: offer.version,
          changes,
        });
      } else await save.mutateAsync({ request_id: requestId, terms: next });
      onClose(true);
    } catch {
      return;
    } finally {
      busy.current = false;
    }
  }

  function field(
    name:
      | "title"
      | "amount"
      | "max_claims"
      | "starts_at"
      | "ends_at"
      | "join_at"
      | "days"
      | "at",
    label: string,
    type = "text",
  ) {
    return (
      <FormField
        control={form.control}
        name={name}
        render={({ field: input }) => (
          <FormItem className="min-w-0">
            <FormLabel>{label}</FormLabel>
            <FormControl>
              <Input
                {...input}
                type={type}
                step={type === "datetime-local" ? "0.001" : undefined}
                inputMode={
                  name === "amount"
                    ? "decimal"
                    : type === "number"
                      ? "numeric"
                      : undefined
                }
                disabled={
                  locked &&
                  (name === "amount" || name === "days" || name === "at")
                }
              />
            </FormControl>
            <FormMessage />
          </FormItem>
        )}
      />
    );
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy.current) onClose(false);
      }}
    >
      <DialogContent scrollMode="body" className="md:max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            {offer ? t("Edit offer") : t("Create offer")}
          </DialogTitle>
          <DialogDescription>
            {locked
              ? t("After the first claim, the amount and expiry stay fixed.")
              : t("Each account can claim once. Times are local.")}
          </DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form noValidate onSubmit={form.handleSubmit(submit)}>
            <DialogBody>
              <fieldset className="space-y-4" disabled={isSubmitting}>
                {field("title", t("Title"))}
                <div className="grid gap-4 sm:grid-cols-2">
                  {field("amount", t("Credits per claim"))}
                  {field("max_claims", t("Maximum claims"), "number")}
                  {field("starts_at", t("Starts"), "datetime-local")}
                  {field("ends_at", t("Ends"), "datetime-local")}
                  <FormField
                    control={form.control}
                    name="expiryKind"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>{t("Expiry")}</FormLabel>
                        <Select
                          disabled={locked}
                          value={field.value}
                          onValueChange={field.onChange}
                        >
                          <FormControl>
                            <SelectTrigger>
                              <SelectValue />
                            </SelectTrigger>
                          </FormControl>
                          <SelectContent>
                            <SelectItem value="days">
                              {t("After each claim")}
                            </SelectItem>
                            <SelectItem value="at">
                              {t("On a fixed date")}
                            </SelectItem>
                          </SelectContent>
                        </Select>
                      </FormItem>
                    )}
                  />
                  {value.expiryKind === "days"
                    ? field("days", t("Days after claim"), "number")
                    : field("at", t("Credits expire"), "datetime-local")}
                  <FormField
                    control={form.control}
                    name="audience"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>{t("Who can claim")}</FormLabel>
                        <Select
                          value={field.value}
                          onValueChange={field.onChange}
                        >
                          <FormControl>
                            <SelectTrigger>
                              <SelectValue />
                            </SelectTrigger>
                          </FormControl>
                          <SelectContent>
                            <SelectItem value="both">
                              {t("Everyone")}
                            </SelectItem>
                            <SelectItem value="after">
                              {t("Accounts created on or after")}
                            </SelectItem>
                            <SelectItem value="before">
                              {t("Accounts created before")}
                            </SelectItem>
                          </SelectContent>
                        </Select>
                      </FormItem>
                    )}
                  />
                  {value.audience !== "both" &&
                    field(
                      "join_at",
                      t("Account creation date (defaults to start)"),
                      "datetime-local",
                    )}
                </div>
                <FormField
                  control={form.control}
                  name="all_services"
                  render={({ field }) => (
                    <FormItem className="flex items-center justify-between">
                      <FormLabel>{t("All services eligible")}</FormLabel>
                      <FormControl>
                        <Switch
                          checked={field.value}
                          onCheckedChange={(checked) => {
                            field.onChange(checked);
                            if (checked) form.setValue("service_refs", []);
                          }}
                        />
                      </FormControl>
                    </FormItem>
                  )}
                />
                {servicesUnavailable && (
                  <ErrorBanner
                    message={t("Service limits need the service catalog.")}
                    onRetry={retryServices}
                  />
                )}
                {!value.all_services && (
                  <FormField
                    control={form.control}
                    name="service_refs"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>{t("Eligible services")}</FormLabel>
                        <ServicePicker
                          services={services}
                          selected={field.value}
                          onChange={field.onChange}
                          multiple
                        />
                        <FormMessage />
                      </FormItem>
                    )}
                  />
                )}
                <ServiceLimitsEditor
                  disabled={servicesUnavailable}
                  services={
                    value.all_services
                      ? services
                      : services.filter((s) =>
                          value.service_refs.includes(s.id),
                        )
                  }
                />
              </fieldset>
            </DialogBody>
            {save.isError && (
              <ErrorBanner
                message={
                  reason === "stale" || reason === "locked"
                    ? t(
                        "The offer changed. Reopen it to review the latest details.",
                      )
                    : reason === "key_reused"
                      ? t(
                          "This draft was already saved. Close the form and check the offers.",
                        )
                      : t(
                          "Could not save this offer. Check the details and try again.",
                        )
                }
              />
            )}
            <DialogFooter className="items-center">
              {maximum && (
                <p role="status" className="mr-auto type-body-strong">
                  {t("Maximum cost: {{amount}}", {
                    amount: formatCreditAmount(maximum, 12),
                  })}
                </p>
              )}
              <Button
                type="button"
                variant="outline"
                disabled={isSubmitting}
                onClick={() => onClose(false)}
              >
                {t("Cancel")}
              </Button>
              <Button
                type="submit"
                variant="primary"
                isLoading={isSubmitting}
                disabled={
                  isSubmitting ||
                  blocked ||
                  !isValid ||
                  (Boolean(offer) && !isDirty)
                }
              >
                {offer ? t("Save changes") : t("Save draft")}
              </Button>
            </DialogFooter>
          </form>
        </Form>
      </DialogContent>
    </Dialog>
  );
}
