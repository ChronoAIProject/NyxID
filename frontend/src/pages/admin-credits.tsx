import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { CreditOffers } from "@/components/admin-credits/credit-offers";
import { useAdminCreditAccess } from "@/hooks/use-admin-credit-offers";
import { CreditRefills } from "@/components/admin-credits/credit-refills";
import { RefillDialog, type RefillStart } from "@/components/admin-credits/refill-dialog";
import { AllocateDialog } from "@/components/admin-credits/allocate-dialog";
import { useAllocationOverview } from "@/hooks/use-billing-credits";
import {
  exactCredits,
  formatExactCredits,
  parseCredits,
  CREDIT_SCALE,
} from "@/lib/credits";
import { normalizedBillingTargets } from "@/lib/billing-targets";
import {
  changedFields,
  describeChanges,
  hasFieldConflicts,
  normalizedSet,
} from "@/lib/form-changes";
import { useChangeReview } from "@/components/shared/change-review-dialog";
import { useEffect, useState } from "react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import {
  ADMIN_CREDITS_TABS,
  ADMIN_CREDITS_TAB_DEFAULT,
  parseTab,
} from "@/lib/url-tabs";
import { zodResolver } from "@hookform/resolvers/zod";
import { Plus } from "lucide-react";
import { toast } from "sonner";
import {
  useAdminAllowances,
  useAdminCreditGrants,
  useAdminCreditSchedules,
  useCreateAllowanceBundle,
  useCreateCreditSchedule,
  useIssueCreditGrant,
  useRevokeCreditGrant,
  useReplaceAllowanceBundle,
  useSetAllowanceBundleActive,
  useUpdateCreditSchedule,
} from "@/hooks/use-billing-credits";
import { useServices } from "@/hooks/use-services";
import { ApiError } from "@/lib/api-client";
import { formatAllowancePreview } from "@/lib/billing-units";
import { AllowancesTable } from "@/components/admin-credits/allowances-table";
import {
  bundleForm,
  groupAllowances,
  type AllowanceBundle,
} from "@/components/admin-credits/allowance-bundles";
import {
  allowanceBundleFormSchema,
  issueGrantFormSchema,
  scheduleFormSchema,
  type AllowanceBundleForm as AllowanceForm,
  type CreditSchedule,
  type CreditGrant,
  type IssueGrantForm,
  type ScheduleForm,
} from "@/schemas/billing-credits";
import { useAuthStore } from "@/stores/auth-store";
import { canAdminWrite, canManageCreditGrants } from "@/types/api";
import {
  AllowanceDialog,
  GrantDialog,
} from "@/components/admin-credits/credits-dialogs";
import { CreditGrantsTable } from "@/components/admin-credits/credit-grants-table";
import { GrantRevokeDescription } from "@/components/admin-credits/grant-revoke-description";
import { ScheduleDialog } from "@/components/admin-credits/schedule-dialog";
import { SchedulesTable } from "@/components/admin-credits/schedules-table";
import { SeedScheduleDialog } from "@/components/admin-credits/seed-schedule-dialog";
import { rolloutWarningMessage } from "@/components/admin-credits/credit-grant-visibility";
import { PageHeader } from "@/components/shared/page-header";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button, ButtonIcon } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";

const GRANT_DEFAULTS: IssueGrantForm = {
  allow_org_transfer:false,
  amount_credits: 100,
  target_kind: "all_users",
  target_user_ids: [],
  target_org_ids: [],
  target_group_ids: [],
  all_services: true,
  service_refs: [],
  expires_at: "",
  reason: "",
};

const ALLOWANCE_DEFAULTS: AllowanceForm = {
  service_ref: "",
  units: [{ metric: "tokens", quantity: 1_000, recurrence: "monthly" }],
  target_kind: "all_users",
  target_user_ids: [],
  target_org_ids: [],
  target_group_ids: [],
};

const SCHEDULE_DEFAULTS: ScheduleForm = {
  allow_org_transfer:false,
  amount_credits: 100,
  recurrence: "monthly",
  expiry: { kind: "end_of_period" },
  target_kind: "all_users",
  target_user_ids: [],
  target_org_ids: [],
  target_group_ids: [],
  all_services: true,
  service_refs: [],
  reason: "",
};

const GRANTS_PER_PAGE = 50;

export function AdminCreditsPage() {
  useUiTranslation();
  const search = useSearch({ strict: false });
  const navigate = useNavigate();
  const tab = parseTab(
    search.tab,
    ADMIN_CREDITS_TABS,
    ADMIN_CREDITS_TAB_DEFAULT,
  );
  const currentUser = useAuthStore((state) => state.user);
  const canWrite = canAdminWrite(currentUser);
  const canManageGrants = canManageCreditGrants(currentUser);
  const { showOffers, showRefills, pending } = useAdminCreditAccess(canWrite);
  const [refill, setRefill] = useState<RefillStart>();
  useEffect(() => {
    if (tab === "offers" && !showOffers && !pending) {
      void navigate({ to: "/admin/credits", search: { tab: ADMIN_CREDITS_TAB_DEFAULT }, replace: true });
    }
  }, [tab, showOffers, pending, navigate]);
  const overview = useAllocationOverview();
  const allocationPolicies =
    overview.data?.allocations_v1 === true && !overview.isError;
  const [allocationRecurrence, setAllocationRecurrence] = useState<
    "one_time" | "monthly"
  >("one_time");
  const [allocateOpen, setAllocateOpen] = useState(false);
  const [grantPage, setGrantPage] = useState(1);
  const grantsQuery = useAdminCreditGrants(grantPage, GRANTS_PER_PAGE);
  const allowancesQuery = useAdminAllowances();
  const schedulesQuery = useAdminCreditSchedules();
  const servicesQuery = useServices();
  const issueGrant = useIssueCreditGrant();
  const revokeGrant = useRevokeCreditGrant();
  const createAllowance = useCreateAllowanceBundle();
  const updateAllowance = useReplaceAllowanceBundle();
  const toggleBundle = useSetAllowanceBundleActive();
  const bundles = groupAllowances(allowancesQuery.data?.allowances ?? []);
  const createSchedule = useCreateCreditSchedule();
  const updateSchedule = useUpdateCreditSchedule();
  const [grantOpen, setGrantOpen] = useState(false);
  const [allowanceOpen, setAllowanceOpen] = useState(false);
  const [scheduleOpen, setScheduleOpen] = useState(false);
  const [editingAllowance, setEditingAllowance] =
    useState<AllowanceBundle | null>(null);
  const [editingSchedule, setEditingSchedule] = useState<CreditSchedule | null>(
    null,
  );
  const [grantToRevoke, setGrantToRevoke] = useState<CreditGrant | null>(null);
  const [scheduleToSeed, setScheduleToSeed] = useState<CreditSchedule | null>(
    null,
  );

  const grantForm = useAppForm<IssueGrantForm>({
    resolver: zodResolver(issueGrantFormSchema),
    defaultValues: GRANT_DEFAULTS,
  });
  const allowanceForm = useAppForm<AllowanceForm>({
    resolver: zodResolver(allowanceBundleFormSchema),
    defaultValues: ALLOWANCE_DEFAULTS,
  });
  const scheduleForm = useAppForm<ScheduleForm>({
    resolver: zodResolver(scheduleFormSchema),
    defaultValues: SCHEDULE_DEFAULTS,
  });

  function openGrantDialog() {
    grantForm.reset(GRANT_DEFAULTS);
    if (allocationPolicies) {
      setAllocationRecurrence("one_time");
      setAllocateOpen(true);
    } else setGrantOpen(true);
  }

  function openAllowanceDialog(allowance?: AllowanceBundle) {
    setEditingAllowance(allowance ?? null);
    allowanceForm.reset(allowance ? bundleForm(allowance) : ALLOWANCE_DEFAULTS);
    setAllowanceOpen(true);
  }

  const recipientSchedules =
    overview.data?.recipient_schedules === true && !overview.isError;

  function openScheduleDialog(schedule?: CreditSchedule) {
    setEditingSchedule(schedule ?? null);
    scheduleForm.reset(
      schedule
        ? {
            allow_org_transfer:schedule.allow_org_transfer ?? false,
            amount_credits: schedule.amount_credits,
            amount: exactScheduleEdit(schedule)
              ? (schedule.amount ??
                exactCredits(undefined, schedule.amount_credits, "whole") ??
                "0")
              : undefined,
            service_limits: schedule.service_limits?.map((r) => ({
              label: r.label ?? "",
              amount: r.limit,
              service_refs: r.service_ids,
            })),
            recurrence: schedule.recurrence,
            timing: schedule.timing,
            expiry: schedule.expiry,
            target_kind: schedule.target_kind,
            ...normalizedBillingTargets(schedule),
            all_services: schedule.scope.all_services,
            service_refs: schedule.scope.service_ids,
            reason: schedule.reason ?? "",
          }
        : {
            ...SCHEDULE_DEFAULTS,
            timing: recipientSchedules ? "recipient" : undefined,
          },
    );
    setScheduleOpen(true);
  }

  async function submitGrant(value: IssueGrantForm) {
    try {
      const result = await issueGrant.mutateAsync(value);
      toast.success(
        result.pending_activation_count > 0
          ? translateUi("Issued credits to {{count}} owners; {{pending}} pending activation", { count: result.created_count, pending: result.pending_activation_count })
          : translateUi("Issued credits to {{count}} owners", { count: result.created_count }),
      );
      const rolloutWarning = rolloutWarningMessage(result.recipients);
      if (rolloutWarning) toast.warning(translateUi(rolloutWarning));
      setGrantPage(1);
      setGrantOpen(false);
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Failed to issue credits")));
    }
  }

  function exactScheduleEdit(row: CreditSchedule) {
    return (
      allocationPolicies ||
      Boolean(row.service_limits?.length) ||
      (row.amount !== undefined &&
        parseCredits(row.amount) % CREDIT_SCALE !== 0n)
    );
  }
  function scheduleProjection(row: CreditSchedule) {
    return {
      allow_org_transfer:row.allow_org_transfer ?? false,
      ...(!exactScheduleEdit(row)
        ? { amount_credits: row.amount_credits }
        : {}),
      ...(exactScheduleEdit(row)
        ? {
            amount:
              row.amount ??
              exactCredits(undefined, row.amount_credits, "whole") ??
              "0",
            service_limits:
              row.service_limits?.map((r) => ({
                label: r.label ?? "",
                amount: r.limit,
                service_refs: r.service_ids,
              })) ?? [],
          }
        : {}),
      expiry: row.expiry,
      target_kind: row.target_kind,
      ...normalizedBillingTargets(row),
      all_services: row.scope.all_services,
      service_refs: row.scope.all_services
        ? []
        : normalizedSet(row.scope.service_ids),
      reason: row.reason ?? "",
      is_active: row.is_active,
    };
  }
  const allowanceReview = useChangeReview<
    Parameters<typeof updateAllowance.mutateAsync>[0] & { before: object }
  >(
    async ({ before: _before, ...update }) => {
      void _before;
      await updateAllowance.mutateAsync(update);
      toast.success(translateUi("Allowance updated"));
      setAllowanceOpen(false);
    },
    (pending) => {
      const live = bundles.find((row) => row.id === pending.id);
      return (
        !live ||
        hasFieldConflicts(pending.before, bundleForm(live), pending.body)
      );
    },
    editingAllowance?.id ?? "",
  );
  const scheduleReview = useChangeReview<
    Parameters<typeof updateSchedule.mutateAsync>[0] & { before: object }
  >(
    async ({ before: _before, ...update }) => {
      void _before;
      await updateSchedule.mutateAsync(update);
      toast.success(translateUi("Credit schedule updated"));
      setScheduleOpen(false);
    },
    (pending) => {
      const live = schedulesQuery.data?.schedules.find(
        (row) => row.id === pending.id,
      );
      return (
        !live ||
        hasFieldConflicts(
          pending.before,
          scheduleProjection(live),
          pending.body,
        )
      );
    },
    editingSchedule?.id ?? "",
  );

  async function submitAllowance(value: AllowanceForm) {
    try {
      const normalized = {
        ...value,
        ...normalizedBillingTargets(value),
      };
      if (editingAllowance) {
        const defaults = allowanceForm.formState.defaultValues as AllowanceForm;
        const before = {
          ...defaults,
          ...normalizedBillingTargets(defaults),
        };
        const { units: _units, ...shared } = changedFields(before, normalized);
        void _units;
        const metrics = new Set(
          [...before.units, ...normalized.units].map((u) => u.metric),
        );
        const unitChanges = [...metrics].flatMap((metric) => {
          const oldUnit = before.units.find((u) => u.metric === metric);
          const newUnit = normalized.units.find((u) => u.metric === metric);
          const show = (unit: typeof oldUnit) =>
            unit
              ? (formatAllowancePreview(
                  unit.quantity,
                  unit.metric,
                  unit.recurrence,
                ) ?? "Invalid quantity")
              : "Disabled";
          // A fully disabled bundle preloads all units, but their persisted
          // status must still appear as Disabled in the change review.
          const wasActive = editingAllowance.rows.some(
            (row) => row.metric === metric && row.is_active,
          );
          const beforeDisplay = show(wasActive ? oldUnit : undefined);
          const afterDisplay = show(newUnit);
          return beforeDisplay === afterDisplay
            ? []
            : [
                {
                  field: metric.replaceAll("_", " "),
                  before: beforeDisplay,
                  after: afterDisplay,
                },
              ];
        });
        allowanceReview.review(
          { id: editingAllowance.id, body: normalized, before },
          [...describeChanges(before, shared), ...unitChanges],
        );
        return;
      } else {
        await createAllowance.mutateAsync(normalized);
        toast.success(translateUi("Allowance created"));
      }
      setAllowanceOpen(false);
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Failed to save allowance")));
    }
  }

  async function submitSchedule(value: ScheduleForm) {
    try {
      const serviceRefs = value.all_services ? [] : value.service_refs;
      if (editingSchedule) {
        const normalize = (data: ScheduleForm) => ({
          allow_org_transfer:data.allow_org_transfer ?? false,
          ...(data.amount === undefined
            ? { amount_credits: data.amount_credits }
            : {}),
          ...(data.amount !== undefined
            ? { amount: data.amount, service_limits: data.service_limits ?? [] }
            : {}),
          expiry: data.expiry,
          target_kind: data.target_kind,
          ...normalizedBillingTargets(data),
          all_services: data.all_services,
          service_refs: data.all_services
            ? []
            : normalizedSet(data.service_refs),
          reason: data.reason,
        });
        const before = normalize(
          scheduleForm.formState.defaultValues as ScheduleForm,
        );
        const body = changedFields(before, normalize(value));
        scheduleReview.review(
          { id: editingSchedule.id, body, before },
          describeChanges(before, body),
        );
        return;
      } else {
        await createSchedule.mutateAsync({
          ...value,
          ...normalizedBillingTargets(value),
          service_refs: serviceRefs,
        });
        toast.success(translateUi("Credit schedule created"));
      }
      setScheduleOpen(false);
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Failed to save credit schedule")));
    }
  }

  async function handleRevoke() {
    if (!grantToRevoke) return;
    try {
      await revokeGrant.mutateAsync(
        allocationPolicies
          ? { id: grantToRevoke.id, allocation: true }
          : grantToRevoke.id,
      );
      toast.success(
        translateUi("Reclaim requested. Any held requests finish before the unused remainder is reclaimed."),
      );
      setGrantToRevoke(null);
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Failed to reclaim credits")));
    }
  }

  const statusReview = useChangeReview<{
    kind: "allowance" | "schedule";
    id: string;
    wasActive: boolean;
  }>(
    async ({ kind, id, wasActive }) => {
      const variables = { id, body: { is_active: !wasActive } };
      if (kind === "allowance") await toggleBundle.mutateAsync(variables);
      else await updateSchedule.mutateAsync(variables);
      toast.success(
        translateUi(kind === "allowance"
          ? wasActive
            ? "Allowance disabled"
            : "Allowance enabled"
          : wasActive
            ? "Schedule paused"
            : "Schedule resumed"),
      );
    },
    ({ kind, id, wasActive }) => {
      const rows =
        kind === "allowance" ? bundles : schedulesQuery.data?.schedules;
      return rows?.find((row) => row.id === id)?.is_active !== wasActive;
    },
  );

  function toggleAllowance(allowance: AllowanceBundle) {
    statusReview.review(
      { kind: "allowance", id: allowance.id, wasActive: allowance.is_active },
      [
        {
          field: `Allowance ${allowance.service_slug} (${allowance.id})`,
          before: allowance.is_active ? "Enabled" : "Disabled",
          after: allowance.is_active ? "Disabled" : "Enabled",
        },
      ],
    );
  }

  function toggleSchedule(schedule: CreditSchedule) {
    statusReview.review(
      { kind: "schedule", id: schedule.id, wasActive: schedule.is_active },
      [
        {
          field: `Credit schedule ${schedule.id}`,
          before: schedule.is_active ? "Active" : "Paused",
          after: schedule.is_active ? "Paused" : "Active",
        },
      ],
    );
  }

  const services = servicesQuery.data ?? [];

  return (
    <div className="space-y-6">
      {allowanceReview.dialog}
      {scheduleReview.dialog}
      {statusReview.dialog}
      <PageHeader
        title={translateUi("Credits")}
        description={translateUi("Allocate credits, set optional service ceilings, and reclaim unused amounts.")}
      />

      <section
        aria-label={translateUi("Issued credit balance")}
        className="min-w-0 rounded-lg border border-border p-4"
      >
        <p className="text-14 text-muted-foreground">{translateUi("Remaining issued credits")}</p>
        {overview.data ? (
          <>
            <p className="min-w-0 break-all type-metric tabular-nums">
              {formatExactCredits(overview.data.summary.remaining, 12)}{translateUi(" credits")}</p>
            {overview.isError ? (
              <p role="alert" className="text-14 text-warning">{translateUi("This total is stale. The refresh failed.")}</p>
            ) : null}
            <details className="mt-2 text-14">
              <summary className="cursor-pointer">{translateUi("Balance details")}</summary>
              <dl className="mt-3 grid gap-3 sm:grid-cols-2">
                {[
                  ["Unreserved", overview.data.summary.unreserved],
                  ["Held for requests", overview.data.summary.held],
                  [
                    "Pending activation",
                    overview.data.summary.pending_activation,
                  ],
                  ["Pending reclaim", overview.data.summary.pending_reclaim],
                  [
                    "Expired, awaiting processing (excluded)",
                    overview.data.summary.expired_awaiting_cleanup,
                  ],
                  [
                    "With restrictions (subset of unreserved)",
                    overview.data.summary.restricted,
                  ],
                ].map(([label, amount]) => (
                  <div key={label} className="min-w-0">
                    <dt>{label}</dt>
                    <dd className="break-all tabular-nums">
                      {formatExactCredits(amount ?? "0", 12)}{translateUi(" credits")}</dd>
                  </div>
                ))}
              </dl>
              <p className="mt-3">{translateUi("Unreserved values reflect allocation eligibility, before recipient account or plan checks. Service ceilings may limit how much of the remaining total can be used. Held and pending values are included in remaining credits; expired unheld credits are excluded.")}</p>
              <p>{translateUi("Updated")}{" "}
                {new Date(overview.data.summary.generated_at).toLocaleString(getFormattingLocale())}
              </p>
            </details>
          </>
        ) : (
          <p className="text-14 text-muted-foreground">
            {overview.isLoading
              ? translateUi("Loading credit balance…")
              : translateUi("Balance summary unavailable. Individual allocations and existing actions remain available below.")}
          </p>
        )}
        {overview.isError ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => void overview.refetch()}
          >{translateUi("Retry balance")}</Button>
        ) : null}
      </section>

      <Tabs
        value={tab === "offers" && !showOffers ? ADMIN_CREDITS_TAB_DEFAULT : tab}
        onValueChange={(value) => {
          void navigate({
            to: "/admin/credits",
            search: { tab: value },
            replace: true,
          });
        }}
      >
        <TabsList>
          <TabsTrigger value="grants">{translateUi("Credit grants")}</TabsTrigger>
          <TabsTrigger value="allowances">{translateUi("Free allowances")}</TabsTrigger>
          <TabsTrigger value="schedules">{translateUi("Schedules")}</TabsTrigger>
          {showOffers && <TabsTrigger value="offers">{translateUi("Offers")}</TabsTrigger>}
        </TabsList>

        <TabsContent value="grants" className="space-y-4">
          <div className="flex items-center justify-between gap-3">
            <p className="text-14 text-muted-foreground">{translateUi("Promotional credits are consumed before purchased wallet credits.")}</p>
            {canManageGrants ? (
              <Button size="sm" variant="primary" onClick={openGrantDialog}>
                <ButtonIcon variant="primary">
                  <Plus className="h-3.5 w-3.5" />
                </ButtonIcon>{translateUi("Allocate credits")}</Button>
            ) : null}
          </div>
          {grantsQuery.isError ? (
            <ErrorBanner
              message={errorMessage(grantsQuery.error, "Failed to load grants")}
              onRetry={() => void grantsQuery.refetch()}
            />
          ) : grantsQuery.isLoading ? (
            <Skeleton className="h-52 w-full" />
          ) : (
            <CreditGrantsTable
              grants={grantsQuery.data?.grants ?? []}
              canWrite={canManageGrants}
              revokePending={revokeGrant.isPending}
              allocationPolicies={allocationPolicies}
              page={grantsQuery.data?.page ?? grantPage}
              perPage={grantsQuery.data?.per_page ?? GRANTS_PER_PAGE}
              total={grantsQuery.data?.total ?? 0}
              fetching={grantsQuery.isFetching}
              onPageChange={setGrantPage}
              onRevoke={(grant) => setGrantToRevoke(grant)}
            />
          )}
        </TabsContent>

        <TabsContent value="allowances" className="space-y-4">
          <div className="flex items-center justify-between gap-3">
            <p className="text-14 text-muted-foreground">{translateUi("Free metric units reset on UTC recurrence windows and settle against actual usage.")}</p>
            {canWrite ? (
              <Button
                size="sm"
                variant="primary"
                onClick={() => openAllowanceDialog()}
              >
                <ButtonIcon variant="primary">
                  <Plus className="h-3.5 w-3.5" />
                </ButtonIcon>{translateUi("Create allowance")}</Button>
            ) : null}
          </div>
          {allowancesQuery.isError ? (
            <ErrorBanner
              message={errorMessage(
                allowancesQuery.error,
                "Failed to load allowances",
              )}
              onRetry={() => void allowancesQuery.refetch()}
            />
          ) : allowancesQuery.isLoading ? (
            <Skeleton className="h-52 w-full" />
          ) : (
            <AllowancesTable
              bundles={bundles}
              services={services}
              canWrite={canWrite}
              pending={toggleBundle.isPending}
              onEdit={openAllowanceDialog}
              onToggle={toggleAllowance}
            />
          )}
        </TabsContent>

        {showOffers && (
          <TabsContent value="offers">
            <CreditOffers
              key={currentUser?.id}
              services={services}
              servicesUnavailable={servicesQuery.isError || servicesQuery.isLoading}
              retryServices={() => void servicesQuery.refetch()}
            />
          </TabsContent>
        )}

        <TabsContent value="schedules" className="space-y-4">
          <div className="flex items-center justify-between gap-3">
            <p className="text-14 text-muted-foreground">{translateUi("Recurring allocations issue a fresh credit total and fresh service ceilings each UTC period. Pausing stops future issuance.")}</p>
            {canWrite ? (
              <Button
                size="sm"
                variant="primary"
                onClick={() => {
                  if (allocationPolicies) {
                    setAllocationRecurrence("monthly");
                    setAllocateOpen(true);
                  } else openScheduleDialog();
                }}
              >
                <ButtonIcon variant="primary">
                  <Plus className="h-3.5 w-3.5" />
                </ButtonIcon>{translateUi("Create schedule")}</Button>
            ) : null}
          </div>
          {schedulesQuery.isError ? (
            <ErrorBanner
              message={errorMessage(
                schedulesQuery.error,
                "Failed to load credit schedules",
              )}
              onRetry={() => void schedulesQuery.refetch()}
            />
          ) : schedulesQuery.isLoading ? (
            <Skeleton className="h-52 w-full" />
          ) : (
            <SchedulesTable
              schedules={schedulesQuery.data?.schedules ?? []}
              canWrite={canWrite}
              updatePending={updateSchedule.isPending}
              onEdit={openScheduleDialog}
              onToggle={(schedule) => void toggleSchedule(schedule)}
              onRefill={showRefills ? (schedule_id) => setRefill({ choices: { schedule_id } }) : undefined}
              onSeed={
                overview.data?.schedule_seeding === true && !overview.isError
                  ? setScheduleToSeed
                  : undefined
              }
            />
          )}
          {showRefills && (
            <CreditRefills
              key={currentUser?.id}
              schedules={schedulesQuery.data?.schedules ?? []}
              onView={(jobId) => setRefill({ jobId })}
            />
          )}
        </TabsContent>
      </Tabs>

      {showRefills && refill && (
        <RefillDialog key={currentUser?.id} start={refill} onClose={() => setRefill(undefined)} />
      )}

      <AllocateDialog
        initialRecurrence={allocationRecurrence}
        open={allocateOpen}
        onOpenChange={setAllocateOpen}
        services={services}
        servicesError={servicesQuery.isError}
        servicesLoading={servicesQuery.isLoading}
        retryServices={() => void servicesQuery.refetch()}
        canRecurring={canWrite}
        recipientSchedules={recipientSchedules}
      />
      {scheduleToSeed ? (
        <SeedScheduleDialog
          schedule={scheduleToSeed}
          onClose={() => setScheduleToSeed(null)}
        />
      ) : null}
      <GrantDialog
        open={grantOpen}
        onOpenChange={setGrantOpen}
        form={grantForm}
        services={services}
        pending={issueGrant.isPending}
        onSubmit={submitGrant}
      />
      <AllowanceDialog
        open={allowanceOpen}
        onOpenChange={setAllowanceOpen}
        form={allowanceForm}
        services={services}
        pending={createAllowance.isPending || updateAllowance.isPending}
        editingAllowance={editingAllowance}
        onSubmit={submitAllowance}
      />
      <ScheduleDialog
        open={scheduleOpen}
        onOpenChange={setScheduleOpen}
        form={scheduleForm}
        services={services}
        pending={createSchedule.isPending || updateSchedule.isPending}
        editingSchedule={editingSchedule}
        allocationPolicies={allocationPolicies}
        recipientSchedules={recipientSchedules}
        servicesError={servicesQuery.isError}
        servicesLoading={servicesQuery.isLoading}
        retryServices={() => void servicesQuery.refetch()}
        onSubmit={submitSchedule}
      />
      <Dialog
        open={grantToRevoke !== null}
        onOpenChange={(open) => {
          if (!open && !revokeGrant.isPending) setGrantToRevoke(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Reclaim remaining credits")}</DialogTitle>
            {grantToRevoke ? (
              <GrantRevokeDescription grant={grantToRevoke} />
            ) : null}
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={revokeGrant.isPending}
              onClick={() => setGrantToRevoke(null)}
            >{translateUi("Cancel")}</Button>
            <Button
              type="button"
              variant="destructive"
              isLoading={revokeGrant.isPending}
              onClick={() => void handleRevoke()}
            >{translateUi("Reclaim remaining credits")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof ApiError ? error.message : fallback;
}
