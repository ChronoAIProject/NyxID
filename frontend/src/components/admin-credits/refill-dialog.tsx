import { useEffect, useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { DetailRow } from "@/components/shared/detail-row";
import { DetailSection } from "@/components/shared/detail-section";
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
  useAppForm,
} from "@/components/ui/form";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import {
  unfinished,
  useRefillJob,
  useRefillWrite,
  type RefillWrite,
} from "@/hooks/use-admin-credit-refills";
import { useAdminCreditSchedules } from "@/hooks/use-billing-credits";
import { offerErrorReason } from "@/hooks/use-credit-offers";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { normalizedBillingTargets } from "@/lib/billing-targets";
import { formatCreditAmount } from "@/lib/credits";
import { sameValue } from "@/lib/form-changes";
import { formatDateTime } from "@/lib/utils";
import {
  refillFormSchema,
  type CreateRefill,
  type RefillForm,
  type RefillJob,
} from "@/schemas/credit-refills";
import { useAuthStore } from "@/stores/auth-store";
import { RecipientTargetFields } from "./recipient-targets";
import {
  RefillAudience,
  RefillError,
  RefillMode,
  RefillProgress,
  RefillStatus,
  ScheduleLabel,
} from "./credit-refills";

export type RefillStart = { jobId: string } | { choices: Partial<RefillForm> };

const actionDelayMs = 500;

export function RefillDialog({
  start,
  onClose,
}: {
  start: RefillStart;
  onClose: () => void;
}) {
  const { t } = useUiTranslation();
  const [step, setStep] = useState(start);
  const write = useRefillWrite();
  const busy = useRef(false);
  const [cooldown, setCooldown] = useState(false);

  useEffect(() => {
    if (!cooldown) return;
    const timer = window.setTimeout(() => {
      busy.current = false;
      setCooldown(false);
    }, actionDelayMs);
    return () => window.clearTimeout(timer);
  }, [cooldown]);

  function submit(request: RefillWrite) {
    if (busy.current || cooldown) return;
    busy.current = true;
    write.mutate(request, {
      onSuccess: (job) => setStep({ jobId: job.id }),
      onSettled: () => setCooldown(true),
    });
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        // Leaving is refused only while a write runs, not during the delay after it.
        if (!open && (!busy.current || cooldown)) onClose();
      }}
    >
      <DialogContent scrollMode="body">
        <DialogHeader>
          <DialogTitle>{t("Refill credits")}</DialogTitle>
          <DialogDescription>
            {"choices" in step
              ? t(
                  "Only people who qualify for this schedule are included. Preview the total before giving credits.",
                )
              : t(
                  "You can close this dialog and return to Refills under Schedules.",
                )}
          </DialogDescription>
        </DialogHeader>
        {"choices" in step ? (
          <RefillSetup
            choices={step.choices}
            write={write}
            cooldown={cooldown}
            submit={submit}
            onClose={onClose}
          />
        ) : (
          <RefillDetails
            id={step.jobId}
            write={write}
            cooldown={cooldown}
            submit={submit}
            onClose={onClose}
            onRestart={(job) => {
              setCooldown(true);
              write.reset();
              setStep({
                choices: {
                  schedule_id: job.schedule_id,
                  mode: job.mode,
                  target_kind: job.target_kind,
                  ...normalizedBillingTargets(job),
                },
              });
            }}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

type StepProps = {
  write: ReturnType<typeof useRefillWrite>;
  cooldown: boolean;
  submit: (request: RefillWrite) => void;
  onClose: () => void;
};

function RefillSetup({
  choices,
  write,
  cooldown,
  submit,
  onClose,
}: StepProps & { choices: Partial<RefillForm> }) {
  const { t } = useUiTranslation();
  const schedules = useAdminCreditSchedules("always");
  const active = schedules.data?.schedules.filter((row) => row.is_active) ?? [];
  const [blocked, setBlocked] = useState(false);
  const [attempt, setAttempt] = useState<CreateRefill>();
  const form = useAppForm<RefillForm>({
    resolver: zodResolver(refillFormSchema),
    mode: "onChange",
    defaultValues: {
      schedule_id: "",
      mode: "fill",
      target_kind: "all_users",
      target_user_ids: [],
      target_org_ids: [],
      target_group_ids: [],
      ...choices,
    },
  });
  const selected = form.watch("schedule_id");
  const schedule = active.find((row) => row.id === selected);
  const { isValid } = form.formState;
  const disabled =
    cooldown ||
    blocked ||
    schedules.isError ||
    schedules.isFetching ||
    !schedule ||
    write.isPending;
  function preview(values: RefillForm) {
    if (disabled || !schedule) return;
    const request = {
      ...values,
      ...normalizedBillingTargets(values),
      expected_updated_at: schedule.updated_at,
    };
    const reason = offerErrorReason(write.error);
    const retry =
      attempt &&
      reason !== "stale" &&
      reason !== "key_reused" &&
      sameValue(attempt, { ...request, request_id: attempt.request_id });
    const next = retry
      ? attempt
      : { ...request, request_id: crypto.randomUUID() };
    setAttempt(next);
    submit(next);
  }
  return (
    <>
      {schedules.isError && (
        <RefillError
          error={schedules.error}
          onRetry={() => void schedules.refetch()}
        />
      )}
      {write.isError && (
        <RefillError creating error={write.error} onVerified={write.reset} />
      )}
      <Form {...form}>
        <form noValidate onSubmit={form.handleSubmit(preview)}>
          <DialogBody>
            <fieldset className="min-w-0 space-y-4" disabled={write.isPending}>
              <FormField
                control={form.control}
                name="schedule_id"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{t("Schedule")}</FormLabel>
                    <Select
                      value={schedule?.id ?? ""}
                      onValueChange={field.onChange}
                      disabled={!active.length}
                    >
                      <FormControl>
                        <SelectTrigger>
                          <SelectValue placeholder={t("Choose a schedule")} />
                        </SelectTrigger>
                      </FormControl>
                      <SelectContent>
                        {active.map((row) => (
                          <SelectItem key={row.id} value={row.id}>
                            <ScheduleLabel schedule={row} />
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                    {schedules.isSuccess &&
                    !schedule &&
                    (selected || !active.length) ? (
                      <p
                        role="status"
                        className="type-body text-muted-foreground"
                      >
                        {selected
                          ? t("This schedule is paused or unavailable.")
                          : t("No active schedules.")}
                      </p>
                    ) : null}
                  </FormItem>
                )}
              />
              <FormField
                control={form.control}
                name="mode"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{t("How much to give")}</FormLabel>
                    <Select value={field.value} onValueChange={field.onChange}>
                      <FormControl>
                        <SelectTrigger>
                          <SelectValue />
                        </SelectTrigger>
                      </FormControl>
                      <SelectContent>
                        <SelectItem value="fill">
                          <RefillMode mode="fill" />
                        </SelectItem>
                        <SelectItem value="add">
                          <RefillMode mode="add" />
                        </SelectItem>
                      </SelectContent>
                    </Select>
                  </FormItem>
                )}
              />
              <RecipientTargetFields peopleOnly onLookupBlocked={setBlocked} />
            </fieldset>
          </DialogBody>
          <DialogFooter className="mt-4">
            <Button
              type="button"
              variant="outline"
              onClick={onClose}
              disabled={write.isPending || cooldown}
            >
              {t("Cancel")}
            </Button>
            <Button
              type="submit"
              variant="primary"
              isLoading={write.isPending}
              disabled={disabled || !isValid}
            >
              {t("Preview")}
            </Button>
          </DialogFooter>
        </form>
      </Form>
    </>
  );
}

function RefillDetails({
  id,
  write,
  cooldown,
  submit,
  onClose,
  onRestart,
}: StepProps & {
  id: string;
  onRestart: (job: RefillJob) => void;
}) {
  const { t } = useUiTranslation();
  const userId = useAuthStore((s) => s.user?.id);
  const query = useRefillJob(id);
  const job = query.data;
  const state = job?.state;
  const [actionState, setActionState] = useState<RefillJob["state"]>();
  useEffect(() => {
    if (!state) return;
    const timer = window.setTimeout(() => setActionState(state), actionDelayMs);
    return () => window.clearTimeout(timer);
  }, [state]);
  const [expired, setExpired] = useState(false);
  const deadline =
    job &&
    !job.confirmed_at &&
    job.confirm_by &&
    (job.state === "ready" || job.state === "stale")
      ? Date.parse(job.confirm_by)
      : undefined;
  useEffect(() => {
    if (deadline === undefined) return;
    const timer = window.setTimeout(
      () => setExpired(true),
      Math.max(0, deadline - Date.now()),
    );
    return () => window.clearTimeout(timer);
  }, [deadline]);
  if (!job)
    return query.isError ? (
      <RefillError error={query.error} onRetry={() => void query.refetch()} />
    ) : (
      <Skeleton className="h-28" />
    );

  const reason = offerErrorReason(write.error);
  const stale = job.state === "stale" || reason === "stale";
  const ready = job.state === "ready" && !stale;
  const other = job.created_by !== userId;
  const canConfirm =
    ready &&
    !other &&
    deadline !== undefined &&
    !expired &&
    reason !== "not_creator" &&
    reason !== "invalid_state";
  const pending =
    cooldown || actionState !== job.state || write.isPending || query.isError;
  const canStop = unfinished(job) && !stale;
  const needsPreview = stale || (ready && (expired || deadline === undefined));
  return (
    <>
      <DialogBody className="space-y-4 type-body">
        <div className="space-y-1">
          <p className="type-body-strong [overflow-wrap:anywhere]">
            <RefillAudience job={job} />
          </p>
          <p>
            <RefillMode mode={job.mode} />
          </p>
          <p className="type-secondary flex flex-wrap gap-x-3 [overflow-wrap:anywhere] text-muted-foreground">
            <span>{t("Refill {{id}}", { id: job.id.slice(0, 8) })}</span>
            <span>{t("Schedule {{id}}", { id: job.schedule_id })}</span>
          </p>
        </div>
        <div role="status" className="space-y-3">
          <RefillStatus state={needsPreview ? "stale" : job.state} />
          {ready && (
            <DetailSection title={t("Preview")}>
              <DetailRow label={t("People")} value={String(job.people)} />
              <DetailRow
                label={t("First credits this period")}
                value={String(job.missing)}
              />
              <DetailRow
                label={t("Need nothing")}
                value={String(job.nothing)}
              />
              <DetailRow
                label={t("Highest possible total")}
                value={formatCreditAmount(job.maximum, 12)}
              />
              {job.mode === "fill" && (
                <p className="px-4 py-3 text-muted-foreground">
                  {t(
                    "Each person gets at most the amount calculated for them in this preview.",
                  )}
                </p>
              )}
            </DetailSection>
          )}
          {(ready || (stale && expired)) &&
            (expired || deadline === undefined ? (
              <p>{t("This preview expired. Make a new preview.")}</p>
            ) : (
              <p>
                {t("Confirm by {{time}}", {
                  time: formatDateTime(job.confirm_by),
                })}
              </p>
            ))}
          {ready && other && (
            <p>
              {t(
                "Only the administrator who made this preview can confirm it.",
              )}
            </p>
          )}
          {(job.state === "running" ||
            job.state === "completed" ||
            job.confirmed_at) && <RefillProgress job={job} />}
          {job.state === "stopped" && (
            <p>{t("People keep the credits already given.")}</p>
          )}
          {job.state === "failed" && (
            <p>
              {t(
                "The refill failed. Check the credits given so far before trying again.",
              )}
            </p>
          )}
          {job.state === "stale" && !expired && (
            <p>{t("Things changed. Make a new preview.")}</p>
          )}
          {canStop && (
            <p className="text-muted-foreground">
              {t("If you stop, people keep the credits already given.")}
            </p>
          )}
        </div>
        {query.isError && (
          <RefillError
            error={query.error}
            onRetry={() => void query.refetch()}
          />
        )}
        {write.isError && job.state !== "stale" && (
          <RefillError error={write.error} onVerified={write.reset} />
        )}
      </DialogBody>
      <DialogFooter>
        <Button
          variant="outline"
          disabled={write.isPending || cooldown}
          onClick={onClose}
        >
          {t("Close")}
        </Button>
        {canStop && (
          <Button
            variant="destructive"
            disabled={pending}
            onClick={() => submit({ id, action: "stop" })}
          >
            {t("Stop")}
          </Button>
        )}
        {canConfirm && (
          <Button
            variant="primary"
            disabled={pending}
            onClick={() => {
              if (Date.now() >= deadline) setExpired(true);
              else submit({ id, action: "confirm" });
            }}
          >
            {t("Confirm")}
          </Button>
        )}
        {needsPreview && (
          <Button
            variant="primary"
            disabled={pending}
            onClick={() => onRestart(job)}
          >
            {t("New preview")}
          </Button>
        )}
      </DialogFooter>
    </>
  );
}
