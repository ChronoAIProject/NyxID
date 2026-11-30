import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useEffect, useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { toast } from "sonner";
import { useAllocateCredits } from "@/hooks/use-billing-credits";
import {
  allocationFormSchema,
  type AllocationForm,
} from "@/schemas/billing-credits";
import type { DownstreamService } from "@/types/api";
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
  FormSubmitErrors,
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
import { ErrorBanner } from "@/components/shared/error-banner";
import { ServicePicker } from "./credit-pickers";
import { RecipientTargetFields } from "./recipient-targets";
import { ServiceLimitsEditor } from "./service-limits-editor";
import { rolloutWarningMessage } from "./credit-grant-visibility";

const defaults: AllocationForm = {
  allow_org_transfer:false,
  amount: "",
  recurrence: "one_time",
  expiry: { kind: "end_of_period" },
  expires_at: "",
  target_kind: "selected_users",
  target_user_ids: [],
  target_org_ids: [],
  target_group_ids: [],
  all_services: true,
  service_refs: [],
  service_limits: [],
  reason: "",
};

export function AllocateDialog({
  open,
  onOpenChange,
  services,
  servicesError,
  servicesLoading,
  retryServices,
  canRecurring,
  recipientSchedules = false,
  initialRecurrence = "one_time",
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly services: readonly DownstreamService[];
  readonly servicesError: boolean;
  readonly servicesLoading: boolean;
  readonly retryServices: () => void;
  readonly canRecurring: boolean;
  readonly recipientSchedules?: boolean;
  readonly initialRecurrence?: AllocationForm["recurrence"];
}) {
  useUiTranslation();
  const [lookupBlocked, setLookupBlocked] = useState(false);
  const form = useAppForm<AllocationForm>({
    resolver: zodResolver(allocationFormSchema),
    defaultValues: defaults,
    mode: "onChange",
  });
  const mutation = useAllocateCredits();
  const wasOpen = useRef(false);
  useEffect(() => {
    if (open && !wasOpen.current)
      form.reset({
        ...defaults,
        recurrence: initialRecurrence,
        timing: recipientSchedules ? "recipient" : undefined,
      });
    wasOpen.current = open;
  }, [open, initialRecurrence, recipientSchedules, form]);
  const submission = useRef<{ payload: string; key: string } | null>(null);
  const inFlight = useRef(false);
  const value = form.watch();
  const needsServices = !value.all_services || value.service_limits.length > 0;
  const blocked =
    lookupBlocked ||
    (needsServices && (servicesError || servicesLoading)) ||
    (value.recurrence !== "one_time" &&
      value.timing === "recipient" &&
      !recipientSchedules);
  const close = (next: boolean) => {
    if (inFlight.current || mutation.isPending) return;
    if (!next) {
      form.reset(defaults);
      submission.current = null;
      mutation.reset();
    }
    onOpenChange(next);
  };
  async function submit(data: AllocationForm) {
    if (
      inFlight.current ||
      mutation.isPending ||
      blocked ||
      !form.formState.isDirty ||
      (data.recurrence !== "one_time" && !canRecurring)
    )
      return;
    const payload = JSON.stringify(data);
    if (submission.current?.payload !== payload)
      submission.current = { payload, key: crypto.randomUUID() };
    inFlight.current = true;
    try {
      const response = await mutation.mutateAsync({
        form: data,
        requestId: submission.current.key,
      });
      if (response.kind === "one_time") {
        toast.success(
          response.result.pending_activation_count
            ? translateUi(
                "Allocated credits to {{value1}} owners; {{value2}} pending activation",
                {
                  value1: response.result.created_count,
                  value2: response.result.pending_activation_count,
                },
              )
            : translateUi("Allocated credits to {{value1}} owners", {
                value1: response.result.created_count,
              }),
        );
        const warning = rolloutWarningMessage(response.result.recipients);
        if (warning) toast.warning(translateUi(warning));
      } else
        toast.success(
          translateUi(
            "Recurring allocation created. Credits are issued on the next billing update.",
          ),
        );
      form.reset(defaults);
      submission.current = null;
      onOpenChange(false);
    } catch (error) {
      toast.error(
        translateErrorMessage(
          error instanceof Error
            ? error.message
            : "Failed to allocate credits. Retry with the same settings to safely resume.",
        ),
      );
    } finally {
      inFlight.current = false;
    }
  }
  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogContent scrollMode="body" className="md:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{translateUi("Allocate credits")}</DialogTitle>
          <DialogDescription>
            {translateUi(
              "Allocate one shared credit total per recipient. Issued credits are used before purchased credits.",
            )}
          </DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form onSubmit={form.handleSubmit(submit)}>
            <DialogBody className="space-y-5">
              <fieldset disabled={mutation.isPending} className="space-y-5">
                <FormField
                  control={form.control}
                  name="amount"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>
                        {translateUi("Credits per recipient")}
                      </FormLabel>
                      <FormControl>
                        <Input inputMode="decimal" {...field} />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                <FormField
                  control={form.control}
                  name="recurrence"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{translateUi("Repeat allocation")}</FormLabel>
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
                          <SelectItem value="one_time">
                            {translateUi("One time")}
                          </SelectItem>
                          {canRecurring ? (
                            <>
                              <SelectItem value="daily">
                                {translateUi("Daily")}
                              </SelectItem>
                              <SelectItem value="weekly">
                                {translateUi("Weekly")}
                              </SelectItem>
                              <SelectItem value="monthly">
                                {translateUi("Monthly")}
                              </SelectItem>
                            </>
                          ) : null}
                        </SelectContent>
                      </Select>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                {value.recurrence !== "one_time" &&
                (recipientSchedules || value.timing === "recipient") ? (
                  <FormField
                    control={form.control}
                    name="timing"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>{translateUi("Renewal cycle")}</FormLabel>
                        <Select
                          value={field.value ?? "calendar"}
                          onValueChange={field.onChange}
                        >
                          <FormControl>
                            <SelectTrigger>
                              <SelectValue />
                            </SelectTrigger>
                          </FormControl>
                          <SelectContent>
                            <SelectItem
                              value="recipient"
                              disabled={!recipientSchedules}
                            >
                              {translateUi("From when each recipient joins")}
                            </SelectItem>
                            <SelectItem value="calendar">
                              {translateUi("Calendar periods (UTC)")}
                            </SelectItem>
                          </SelectContent>
                        </Select>
                        {!recipientSchedules ? (
                          <p className="text-13 text-muted-foreground">
                            {translateUi(
                              "Recipient scheduling is currently unavailable. Choose calendar periods or try again later.",
                            )}
                          </p>
                        ) : null}
                        <FormMessage />
                      </FormItem>
                    )}
                  />
                ) : null}
                <RecipientTargetFields
                  onLookupBlocked={setLookupBlocked}
                  description={
                    value.recurrence === "one_time"
                      ? translateUi(
                          "Recipients are captured when this allocation is submitted. Retrying preserves that snapshot.",
                        )
                      : value.timing === "recipient"
                        ? translateUi(
                            "New members can receive their full first allocation when they join. Existing members can start on sign-in or during a billing update. Each recipient renews from their own start date.",
                          )
                        : translateUi(
                            "Calendar periods use UTC. New signups and organization or group joins can receive the current period's grant. Use Grant missing credits to recover missed grants. Each issuance gets a fresh total and service limits.",
                          )
                  }
                />
                {value.recurrence === "one_time" ? (
                  <FormField
                    control={form.control}
                    name="expires_at"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>
                          {translateUi("Expiry (optional)")}
                        </FormLabel>
                        <FormControl>
                          <Input type="datetime-local" {...field} />
                        </FormControl>
                        <FormMessage />
                      </FormItem>
                    )}
                  />
                ) : (
                  <>
                    <FormField
                      control={form.control}
                      name="expiry.kind"
                      render={({ field }) => (
                        <FormItem>
                          <FormLabel>
                            {translateUi("Expiry for each issuance")}
                          </FormLabel>
                          <Select
                            value={field.value}
                            onValueChange={(kind) =>
                              form.setValue(
                                "expiry",
                                kind === "after_days"
                                  ? { kind, days: 30 }
                                  : {
                                      kind:
                                        kind === "never"
                                          ? "never"
                                          : "end_of_period",
                                    },
                              )
                            }
                          >
                            <FormControl>
                              <SelectTrigger>
                                <SelectValue />
                              </SelectTrigger>
                            </FormControl>
                            <SelectContent>
                              <SelectItem value="end_of_period">
                                {translateUi("End of period")}
                              </SelectItem>
                              <SelectItem value="after_days">
                                {translateUi("After a number of days")}
                              </SelectItem>
                              <SelectItem value="never">
                                {translateUi("Never")}
                              </SelectItem>
                            </SelectContent>
                          </Select>
                          <FormMessage />
                        </FormItem>
                      )}
                    />
                    {value.expiry.kind === "after_days" ? (
                      <FormField
                        control={form.control}
                        name="expiry.days"
                        render={({ field }) => (
                          <FormItem>
                            <FormLabel>
                              {translateUi("Days until expiry")}
                            </FormLabel>
                            <FormControl>
                              <Input
                                type="number"
                                min={1}
                                max={3650}
                                {...field}
                                value={
                                  Number.isFinite(field.value)
                                    ? field.value
                                    : ""
                                }
                                onChange={(e) =>
                                  field.onChange(e.target.valueAsNumber)
                                }
                              />
                            </FormControl>
                            <FormMessage />
                          </FormItem>
                        )}
                      />
                    ) : null}
                  </>
                )}
                <FormField
                  control={form.control}
                  name="allow_org_transfer"
                  render={({ field }) => (
                    <FormItem className="flex items-center justify-between">
                      <FormLabel>
                        {translateUi(
                          "Allow personal credits to be contributed to organizations",
                        )}
                      </FormLabel>
                      <FormControl>
                        <Switch
                          checked={
                            value.target_kind === "selected_users" &&
                            (field.value ?? false)
                          }
                          disabled={value.target_kind !== "selected_users"}
                          onCheckedChange={field.onChange}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                <FormField
                  control={form.control}
                  name="all_services"
                  render={({ field }) => (
                    <FormItem className="flex items-center justify-between">
                      <FormLabel>
                        {translateUi("All services eligible")}
                      </FormLabel>
                      <FormControl>
                        <Switch
                          checked={field.value}
                          onCheckedChange={(checked) => {
                            field.onChange(checked);
                            if (checked) form.setValue("service_refs", []);
                          }}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                {needsServices && servicesError ? (
                  <ErrorBanner
                    message={translateUi(
                      "Services could not be loaded. Retry to verify service restrictions.",
                    )}
                    onRetry={retryServices}
                  />
                ) : null}
                {needsServices && servicesLoading ? (
                  <p role="status">{translateUi("Loading services…")}</p>
                ) : null}
                {!value.all_services && !servicesError && !servicesLoading ? (
                  <FormField
                    control={form.control}
                    name="service_refs"
                    render={({ field }) => (
                      <FormItem>
                        <FormLabel>
                          {translateUi("Eligible services")}
                        </FormLabel>
                        <FormControl>
                          <ServicePicker
                            services={services}
                            selected={field.value}
                            onChange={field.onChange}
                            multiple
                          />
                        </FormControl>
                        <FormMessage />
                      </FormItem>
                    )}
                  />
                ) : null}
                <ServiceLimitsEditor
                  services={
                    value.all_services
                      ? services
                      : services.filter((s) =>
                          value.service_refs.includes(s.id),
                        )
                  }
                  disabled={servicesError || servicesLoading}
                />
                {(servicesError || servicesLoading) && !needsServices ? (
                  <p className="text-14 text-muted-foreground">
                    {translateUi("Service limits need the service catalog.")}{" "}
                    <Button
                      variant="link"
                      type="button"
                      onClick={retryServices}
                    >
                      {translateUi("Retry services")}
                    </Button>
                  </p>
                ) : null}
                <FormField
                  control={form.control}
                  name="reason"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{translateUi("Reason (optional)")}</FormLabel>
                      <FormControl>
                        <Input {...field} />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />
                <p className="text-14 text-muted-foreground">
                  {translateUi(
                    "The amount is shared across eligible services. Service ceilings do not set aside funds.",
                  )}{" "}
                  {value.recurrence !== "one_time"
                    ? translateUi(
                        "Recurring changes apply to future issuances; existing allocations keep their original limits.",
                      )
                    : translateUi(
                        "You can reclaim the unused part of this allocation, including while requests finish.",
                      )}
                </p>
              </fieldset>
              {mutation.isError ? (
                <p role="alert" className="text-14 text-destructive">
                  {mutation.error.message}
                  {translateUi(
                    " Retry with unchanged settings to safely resume the same allocation.",
                  )}
                </p>
              ) : null}
            </DialogBody>
            <DialogFooter className="flex-wrap">
              <FormSubmitErrors />
              <Button
                type="button"
                variant="outline"
                disabled={mutation.isPending}
                onClick={() => close(false)}
              >
                {translateUi("Cancel")}
              </Button>
              <Button
                type="submit"
                variant="primary"
                disabled={
                  !form.formState.isDirty || !form.formState.isValid || blocked
                }
                isLoading={mutation.isPending}
              >
                {translateUi("Allocate credits")}
              </Button>
            </DialogFooter>
          </form>
        </Form>
      </DialogContent>
    </Dialog>
  );
}
