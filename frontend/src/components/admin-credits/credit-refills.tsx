import { useState } from "react";
import { MfaStepUpForm } from "@/components/auth/mfa-step-up";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useAdminUser, useAdminUsers } from "@/hooks/use-admin";
import { useAdminCreditPage } from "@/hooks/use-admin-credit-offers";
import { refillsPath, unfinished } from "@/hooks/use-admin-credit-refills";
import { offerErrorReason } from "@/hooks/use-credit-offers";
import { useGroups } from "@/hooks/use-rbac";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-client";
import { exactCredits, formatCreditAmount } from "@/lib/credits";
import { formatDateTime } from "@/lib/utils";
import type { CreditSchedule } from "@/schemas/billing-credits";
import { refillJobsSchema, type RefillJob } from "@/schemas/credit-refills";
import { Pagination } from "./credit-offers";

export function RefillError({
  error,
  onRetry,
  creating,
  onVerified,
}: {
  error: unknown;
  onRetry?: () => void;
  creating?: boolean;
  onVerified?: () => void;
}) {
  const { t } = useUiTranslation();
  const [verify, setVerify] = useState(true);
  const reason = offerErrorReason(error);
  const code = error instanceof ApiError ? error.errorCode : undefined;
  if (code === 2003) {
    const message = t("Verify your identity to manage refills.");
    return verify ? (
      <MfaStepUpForm
        message={message}
        onCancel={() => setVerify(false)}
        onVerified={async () => {
          setVerify(false);
          (onVerified ?? onRetry)?.();
        }}
      />
    ) : (
      <ErrorBanner message={message} onRetry={() => setVerify(true)} />
    );
  }
  function message() {
    switch (code) {
      case 1008:
        return t("Check the schedule and recipients and try again.");
      case 1001:
        return t("Sign in again to manage refills.");
      case 1002:
        return reason === "not_creator"
          ? t("Only the administrator who made this preview can confirm it.")
          : t("Only platform administrators can manage refills.");
      case 1003:
        return t("Refill or schedule not found.");
      case 1004:
        if (reason === "key_reused")
          return t("This request was already used. Make a new preview.");
        if (reason === "invalid_state")
          return creating
            ? t("This schedule is paused. Choose an active schedule.")
            : t("This refill can no longer be confirmed.");
        return t("Things changed. Make a new preview.");
      case 11302:
      case 12900:
        return t("Refills are temporarily unavailable. Try again later.");
      default:
        return t("Could not reach the refill service. Try again.");
    }
  }
  return <ErrorBanner message={message()} onRetry={onRetry} />;
}

export function ScheduleLabel({ schedule }: { schedule: CreditSchedule }) {
  const { t } = useUiTranslation();
  const recurrence = {
    daily: t("Daily"),
    weekly: t("Weekly"),
    monthly: t("Monthly"),
  };
  const period = schedule.current_period;
  const amount = period
    ? exactCredits(period.amount, period.amount_micros)
    : exactCredits(schedule.amount, schedule.amount_credits, "whole");
  return [
    recurrence[schedule.recurrence],
    formatCreditAmount(amount ?? "0", 12),
    schedule.id.slice(0, 8),
    schedule.reason,
  ]
    .filter(Boolean)
    .join(" · ");
}

export function RefillStatus({ state }: { state: RefillJob["state"] }) {
  const { t } = useUiTranslation();
  const states = {
    previewing: [t("Preparing preview"), "info"],
    ready: [t("Ready to confirm"), "info"],
    running: [t("Running"), "info"],
    completed: [t("Completed"), "success"],
    stopped: [t("Stopped"), "secondary"],
    stale: [t("Out of date"), "warning"],
    failed: [t("Failed"), "destructive"],
  } as const;
  const [label, variant] = states[state];
  return <Badge variant={variant}>{label}</Badge>;
}

export function RefillMode({ mode }: { mode: RefillJob["mode"] }) {
  const { t } = useUiTranslation();
  return mode === "fill"
    ? t("Fill up to the full amount")
    : t("Add the full amount again");
}

function AccountName({ id, kind }: { id: string; kind: "person" | "org" }) {
  const { data } = useAdminUsers(1, 100, undefined, kind);
  const match = data?.users.find((user) => user.id === id);
  const offPage = data && !match && data.total > data.users.length;
  const account = useAdminUser(offPage ? id : "");
  const user = match ?? account.data;
  return user?.display_name || user?.slug || user?.email || id;
}

function GroupName({ id }: { id: string }) {
  const { data } = useGroups();
  return data?.groups.find((group) => group.id === id)?.name || id;
}

export function RefillAudience({ job }: { job: RefillJob }) {
  const { t } = useUiTranslation();
  if (job.target_kind === "all_users") return t("Everyone");
  const [label, ids] = (
    {
      selected_users: [t("Selected people"), job.target_user_ids],
      org_members: [t("Organization members"), job.target_org_ids],
      groups: [t("Group members"), job.target_group_ids],
    } as const
  )[job.target_kind];
  return (
    <>
      {label} ({ids.length}) ·{" "}
      {ids.slice(0, 3).map((id, index) => (
        <span key={id}>
          {index > 0 && ", "}
          {job.target_kind === "groups" ? (
            <GroupName id={id} />
          ) : (
            <AccountName
              id={id}
              kind={job.target_kind === "org_members" ? "org" : "person"}
            />
          )}
        </span>
      ))}
      {ids.length > 3 && "…"}
    </>
  );
}

export function RefillProgress({ job }: { job: RefillJob }) {
  const { t } = useUiTranslation();
  return (
    <p className="type-body tabular-nums [overflow-wrap:anywhere]">
      {t("Processed {{processed}} of {{people}} · Skipped {{skipped}}", {
        processed: job.processed,
        people: job.people,
        skipped: job.skipped,
      })}
      <span className="block text-muted-foreground">
        {t("Given so far · {{amount}}", {
          amount: formatCreditAmount(job.issued, 12),
        })}
      </span>
    </p>
  );
}

export function CreditRefills({
  schedules,
  onView,
}: {
  schedules: CreditSchedule[];
  onView: (id: string) => void;
}) {
  const { t } = useUiTranslation();
  const page = useAdminCreditPage(refillJobsSchema, refillsPath, (data) =>
    data.items.some(unfinished),
  );
  const { query } = page;
  return (
    <section className="space-y-3" aria-label={t("Refills")}>
      <h2 className="type-section-heading">{t("Refills")}</h2>
      {query.isPending && <Skeleton className="h-24" />}
      {query.isError && (
        <RefillError error={query.error} onRetry={() => void query.refetch()} />
      )}
      {query.data?.items.length === 0 && (
        <p className="type-body text-muted-foreground">
          {t("No refills yet.")}
        </p>
      )}
      {query.data?.items.map((job) => {
        const schedule = schedules.find((row) => row.id === job.schedule_id);
        return (
          <article
            key={job.id}
            className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border/50 bg-card p-4"
          >
            <div className="min-w-0 space-y-1 [overflow-wrap:anywhere]">
              <h3 className="type-card-title [overflow-wrap:anywhere]">
                {schedule ? (
                  <ScheduleLabel schedule={schedule} />
                ) : (
                  t("Schedule {{id}}", { id: job.schedule_id })
                )}
              </h3>
              <p className="type-body-strong">
                <RefillAudience job={job} />
              </p>
              <p className="type-body">
                <RefillMode mode={job.mode} />
              </p>
              <p className="type-secondary text-muted-foreground">
                {t("Refill {{id}}", { id: job.id.slice(0, 8) })} ·{" "}
                {formatDateTime(job.created_at)}
              </p>
            </div>
            <RefillProgress job={job} />
            <div className="flex items-center gap-3">
              <RefillStatus state={job.state} />
              <Button variant="outline" onClick={() => onView(job.id)}>
                {t("View refill")}
              </Button>
            </div>
          </article>
        );
      })}
      <Pagination {...page} />
    </section>
  );
}
