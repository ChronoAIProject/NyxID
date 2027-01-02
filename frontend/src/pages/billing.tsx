import { useSectionSearchParam } from "@/hooks/use-section-search-param";
import { GroupedFormScope, GroupedFormBar } from "@/components/ui/grouped-form";
import { BILLING_FIELD_LABELS } from "@/lib/billing-sections";
import { SectionPages } from "@/components/ui/section-pages";
import { GroupedDetailContext } from "@/lib/grouped-detail";
import { CompactScroll } from "@/components/ui/compact-title";
import { GroupedList, GroupedRow, GroupedDisclosure } from "@/components/ui/grouped-list";
import { BILLING_SECTIONS, BILLING_SECTION_TITLES, billingSections, type BillingSection } from "@/lib/billing-sections";
import { Wallet, Gift, ReceiptText, Activity, ChartNoAxesCombined, Search } from "lucide-react";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useOrgs } from "@/hooks/use-orgs";
import { Label } from "@/components/ui/label";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { rememberBillingCheckout } from "@/lib/billing-checkout-return";
import { useBillingIdentityRevision } from "@/hooks/use-wallet-readiness";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useCreditOffers } from "@/hooks/use-credit-offers";
import { formatCreditAmount } from "@/lib/credits";
import { useAuthStore } from "@/stores/auth-store";
import { isBillingAvailable } from "@/types/api";
import { BillingProfileCard } from "@/components/billing/billing-profile-card";
import { BillingBill } from "@/components/billing/billing-bill";
import { useAccountPanel } from "@/hooks/use-account-panel";
import {
  billingPanelSearch,
  type AccountPanelParams,
} from "@/lib/assistant/account-panel-search";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { useNavigate, useRouter, useRouterState, useSearch } from "@tanstack/react-router";
import { toast } from "sonner";
import { ApiError } from "@/lib/api-client";
import { openExternal } from "@/lib/navigation";
import {
  useBillingUsage,
  useBillingWallet,
  useProvisionBillingWallet,
  useTopUpBilling,
  createStripePortal,
} from "@/hooks/use-billing";
import { useCatalog } from "@/hooks/use-keys";
import { AvailableBenefits, AvailableBenefitsCount, AvailableBenefitsProvider } from "@/components/billing/available-benefits";
import { TransferHistory, FundingLinkPanel } from "@/components/billing/billing-org-funding";
import { BillingWalletActions } from "@/components/billing/billing-wallet-card";
import { BillingTopUpHistory } from "@/components/billing/billing-topup-history";
import { BillingUsageSummary } from "@/components/billing/billing-usage-summary";
import { BillingUsageExplorer } from "@/components/billing/billing-usage-explorer";
import { BillingActivity } from "@/components/billing/billing-activity";
import { PageHeader } from "@/components/shared/page-header";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Skeleton } from "@/components/ui/skeleton";
import { periods } from "@/lib/billing-display";
import { groupRows } from "@/lib/billing-usage";
import { AnalyticsSelect } from "@/components/billing-analytics/filter-picker";
import { BillingMultiSelect } from "@/components/billing/billing-multi-select";
import {
  BILLING_SERVICE_FILTER_LIMIT,
  normalizeBillingSearch,
  type BillingSearch,
  type BillingUsagePeriod,
} from "@/schemas/billing";
import "@/components/billing/billing-page.css";

export function BillingPage({
  presentation = "page",
}: { readonly presentation?: "page" | "panel" } = {}) {
  useUiTranslation();
  const account = useAccountPanel();
  const locationSearch = useSearch({ strict: false });
  const search = normalizeBillingSearch(
    presentation === "panel"
      ? billingPanelSearch(account.current)
      : locationSearch,
  );
  const orgs = useOrgs();
  const navigate = useNavigate();
  const admins = (orgs.data ?? []).filter(
    (org) => org.your_role === "admin" || org.your_role === "owner",
  );
  const actorId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const ownerId = search.ownerId === actorId ? undefined : search.ownerId;
  const selected = admins.find((org) => org.id === ownerId);
  const allowed = !ownerId || Boolean(selected);
  function selectOwner(value: string) {
    const next = value === "personal" ? undefined : value;
    if (presentation === "panel") {
      void account.update(
        {
          panelOwnerId: next,
          panelService: undefined,
          panelServices: undefined,
          panelUsageGroup: undefined,
          panelAction: undefined,
        },
        "push",
      );
    } else {
      void navigate({
        to: "/billing",
        search: billingUrlSearch({
          ...search,
          ownerId: next,
          services: [],
          usageGroup: undefined,
          action: undefined,
        }),
      });
    }
  }
  return (
    <div data-page-viewport={presentation === "page" ? "" : undefined} className="billing-page flex min-h-0 flex-1 flex-col gap-6 data-page-viewport:h-full">
      {presentation === "page" && (
        <PageHeader
          className="shrink-0"
          title={translateUi("Billing & Usage")}
          description={translateUi("Your balance, benefits, and usage in one place.")}
        />
      )}
      <div className="flex flex-wrap items-center gap-3">
        <Label htmlFor="billing-owner">{translateUi("Billing owner")}</Label>
        <Select value={ownerId ?? "personal"} onValueChange={selectOwner}>
          <SelectTrigger id="billing-owner" className="w-full sm:w-64">
            <SelectValue placeholder={translateUi("Organization")} />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="personal">{translateUi("Personal")}</SelectItem>
            {admins.map((org) => (
              <SelectItem key={org.id} value={org.id}>
                {org.display_name ?? org.slug}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>
      {orgs.isError && (
        <ErrorBanner
          message={translateUi("Organizations could not be loaded.")}
          onRetry={() => void orgs.refetch()}
        />
      )}
      {ownerId && orgs.isLoading ? (
        <Skeleton className="h-40 w-full" />
      ) : !allowed ? (
        <p role="alert" className="type-body text-muted-foreground">{translateUi("Organization billing is available only to its admins. Select Personal or an organization you administer.")}</p>
      ) : (
        <BillingContent
          key={`${actorId}:${revision}:${ownerId ?? "personal"}`}
          presentation={presentation}
          ownerId={ownerId}
          orgNames={Object.fromEntries((orgs.data ?? []).map((org) => [org.id, org.display_name ?? org.slug]))}
        />
      )}
    </div>
  );
}

function BillingContent({
  presentation,
  ownerId,
  orgNames,
}: {
  presentation: "page" | "panel";
  ownerId?: string;
  orgNames: Readonly<Record<string, string>>;
}) {
  useUiTranslation();
  const account = useAccountPanel();
  const router = useRouter();
  const href = useRouterState({ select: (state) => state.location.href });
  const locationSearch: Record<string, unknown> = useSearch({ strict: false });
  const rawSearch =
    presentation === "panel"
      ? billingPanelSearch(account.current)
      : locationSearch;
  const search = normalizeBillingSearch(rawSearch);
  const navigate = useNavigate();
  const { tab, period } = search;
  const availability = { "billing/activity": !ownerId };
  const { value: rawSection, settled } = useSectionSearchParam(presentation === "panel" ? "panelSection" : "section");
  const requested = billingSections.available(search.section, availability);
  const section = requested?.startsWith(`${tab}/`) ? requested : undefined;
  const [pageContainer, setPageContainer] = useState<HTMLDivElement | null>(null);
  const [topUpOpen, setTopUpOpen] = useState(false);
  const topUpInvokerRef = useRef<HTMLElement | null>(null);
  const offers = useCreditOffers(!ownerId);
  const walletQuery = useBillingWallet(ownerId);
  const user = useAuthStore((state) => state.user);
  const revision = useBillingIdentityRevision();
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const currentActor = () => alive.current && useAuthStore.getState().user?.id === user?.id && getAssistantIdentityRevision() === revision;
  const usageQuery = useBillingUsage(period, undefined, ownerId, { revalidate: true });
  const catalogQuery = useCatalog({ includeAll: true });
  const provisionWallet = useProvisionBillingWallet();
  const topUpBilling = useTopUpBilling();
  const catalog = catalogQuery.data ?? [];
  const services = groupRows(catalog, usageQuery.data?.rows ?? [], "service");
  const selected = search.services;
  const rows = selected.length
    ? services
        .filter((group) => selected.includes(group.key))
        .flatMap((group) => group.rows)
    : (usageQuery.data?.rows ?? []);
  const walletUnavailable =
    (Boolean(ownerId) && walletQuery.data === null) ||
    isBillingNotConfigured(walletQuery.error);
  const wallet = walletQuery.data ?? undefined;
  const needsSubscription = Boolean(
    ownerId && wallet && !wallet.lago_subscription_id,
  );
  const billingCapability = usageQuery.data?.billing;
  const fundingEnabled = Boolean(billingCapability?.org_credit_funding_available);
  // /users/me already checks charging, Lago and personal rollout. An available
  // personal wallet can use that answer while usage history is slow or offline.
  const usageDenied = usageQuery.error instanceof ApiError &&
    (usageQuery.error.status === 401 || usageQuery.error.status === 403);
  const billingReady = !usageDenied && (billingCapability
    ? billingCapability.charging_enabled && billingCapability.lago_configured
    : !ownerId && walletQuery.isSuccess && Boolean(wallet) && isBillingAvailable(user));
  const walletReady = billingReady && (Boolean(ownerId) || !walletQuery.error && walletQuery.readiness?.status === "ready");

  // Automatic replace cleanup preserves `action`, so filter cleanup that
  // settles before the wallet cannot swallow the deep link. A user-initiated
  // (pushed) navigation abandons a pending top-up: it is consumed in the
  // current entry first and never copied forward, so Back cannot replay it.
  function updateSearch(patch: Partial<BillingSearch>, replace = false, userAction = !replace) {
    if (presentation === "panel") {
      const params: AccountPanelParams = {
        ...("tab" in patch ? { panelTab: patch.tab } : {}),
        ...("section" in patch ? { panelSection: patch.section } : {}),
        ...("period" in patch ? { panelPeriod: patch.period } : {}),
        ...("usageGroup" in patch ? { panelUsageGroup: patch.usageGroup } : {}),
        ...("services" in patch
          ? {
              panelServices: patch.services?.length
                ? patch.services
                : undefined,
              panelService: undefined,
            }
          : {}),
        ...(userAction ? { panelAction: undefined } : {}),
        ...("action" in patch ? { panelAction: patch.action } : {}),
      };
      void account.update(params, replace ? "replace" : "push", { force: replace });
      return;
    }
    if (!replace && search.action) {
      void navigate({
        to: "/billing",
        search: billingUrlSearch({ ...search, action: undefined }),
        replace: true,
      });
    }
    void navigate({
      to: "/billing",
      search: billingUrlSearch({
        ...search,
        ...(userAction ? { action: undefined } : {}),
        ...patch,
      }),
      replace,
    });
  }
  const topUpReady = Boolean(wallet) && walletReady && !needsSubscription && (!wallet?.stripe_funded || !!wallet.stripe_purchase_offer);
  const topUpSettled =
    !walletQuery.isLoading && !(!ownerId && walletQuery.readiness?.retryable) && (topUpReady || !usageQuery.isLoading || !wallet);
  // `action=topup` opens Add credits once the wallet can take a top-up (else
  // it just lands on the Billing tab), then leaves the URL so refresh or Back
  // never reopens it.
  const wantsTopUp = search.action === "topup" && topUpSettled;
  const [topUpHandled, setTopUpHandled] = useState(false);
  if (wantsTopUp && !topUpHandled) {
    setTopUpHandled(true);
    if (topUpReady) setTopUpOpen(true);
  } else if (!search.action && topUpHandled) {
    setTopUpHandled(false);
  }
  const consumeTopUp = useEffectEvent(() =>
    updateSearch({ tab: "billing", section: undefined, action: undefined }, true),
  );
  useEffect(() => {
    if (wantsTopUp) consumeTopUp();
  }, [wantsTopUp]);

  useEffect(() => {
    if (wantsTopUp || !currentActor() || router.state.location.href !== href) return;
    const { data } = usageQuery;
    // Cached rows may render while the current report is being refreshed.
    // Only a fresh, settled report can authorize a change to the URL.
    const canReconcile = usageQuery.isSuccess && usageQuery.isFetchedAfterMount &&
      usageQuery.fetchStatus === "idle" && !usageQuery.isPlaceholderData &&
      data?.owner_id === (ownerId ?? user?.id) && data?.period === period && services.length > 0;
    const matching = canReconcile
      ? selected.filter(key => services.some(group => group.key === key))
      : selected;
    if (matching.length === selected.length && rawSearch.service === undefined) return;
    const next = matching.length ? matching : undefined;
    if (presentation === "panel") {
      void account.update(
        { panelServices: next, panelService: undefined },
        "replace",
        { force: true, ifUnchanged: true },
      );
    } else {
      void navigate({
        to: "/billing",
        search: previous => ({ ...previous, services: next, service: undefined }),
        replace: true,
        resetScroll: false,
      });
    }
  });
  async function handleProvisionWallet() {
    if (!ownerId) return;
    try {
      await provisionWallet.mutateAsync({ owner_id: ownerId });
      if (!currentActor()) return;
      toast.success(translateUi("Billing wallet provisioned"));
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Failed to provision billing wallet")));
    }
  }

  const [portalPending, setPortalPending] = useState(false);
  async function handleStripePortal() {
    setPortalPending(true);
    try {
      const url = await createStripePortal(ownerId);
      if (!currentActor()) return;
      rememberBillingCheckout(user?.id, ownerId, presentation);
      openExternal(url);
    } catch (error) {
      toast.error(translateErrorMessage(errorMessage(error, "Unable to open Stripe billing settings")));
    } finally {
      setPortalPending(false);
    }
  }

  async function handleTopUp(amountCredits: number) {
    const checkout = await topUpBilling.mutateAsync({
      ...(ownerId ? { owner_id: ownerId } : {}),
      amount_credits: amountCredits,
      idempotency_key: crypto.randomUUID(),
    });
    if (!currentActor()) return;
    rememberBillingCheckout(user?.id, ownerId, presentation);
    openExternal(checkout.checkout_url);
  }

  function go(next?: BillingSection) {
    updateSearch({ section: next === tab ? undefined : next }, true, true);
  }
  useEffect(() => {
    if (settled && rawSection !== section) {
      if (presentation === "panel")
        void account.update({ panelSection: section }, "replace", { force: true, ifUnchanged: true });
      else updateSearch({ section }, true);
    }
  });
  const walletActions = <BillingWalletActions
    ownerId={ownerId}
    fundingOrgId={fundingEnabled ? ownerId : undefined}
    wallet={wallet} loading={walletQuery.isLoading} unavailable={walletUnavailable} error={walletQuery.error}
    readiness={walletQuery.readiness} automaticRefreshPaused={walletQuery.automaticRefreshPaused}
    onRetry={() => void walletQuery.refetch()} onProvision={() => void handleProvisionWallet()} provisioning={provisionWallet.isPending}
    billingReady={walletReady} needsSubscription={needsSubscription} onTopUp={handleTopUp} topUpPending={topUpBilling.isPending}
    topUpOpen={topUpOpen} onTopUpOpenChange={setTopUpOpen}
    topUpInvokerRef={topUpInvokerRef}
  />;
  function disclosures(root: BillingSection) {
    return <GroupedList>{BILLING_SECTIONS.filter(child => billingSections.parent(child) === root && availability[child as keyof typeof availability] !== false).map(child => {
      const Icon = child.endsWith("topup") ? Wallet : child.includes("benefits") ? Gift : child.endsWith("bill") ? ReceiptText : child.endsWith("activity") ? Activity : child.endsWith("explorer") ? Search : ChartNoAxesCombined;
      return <GroupedDisclosure key={child} leading={root === "billing" || root === "usage" ? <Icon aria-hidden /> : undefined} accessory={child === "billing/benefits" ? <AvailableBenefitsCount /> : undefined} data-drawer-page-trigger={child} onClick={() => go(child)}>{translateUi(BILLING_SECTION_TITLES[child])}</GroupedDisclosure>;
    })}</GroupedList>;
  }
  const filters = <>
    <UsageFilters services={services} values={selected} disabled={usageQuery.isLoading || usageQuery.isError} onServicesChange={values => updateSearch({ services: values })} period={period} onPeriodChange={value => updateSearch({ period: value })} />
    {rows.some(row => row.summarized_for_volume) && (
      <p className="type-secondary text-muted-foreground">
        {translateUi("This period has too many records to show all agent, API key and operation details. Choose a shorter period to see more detail.")}
      </p>
    )}
  </>;
  function detailPage(value: BillingSection) {
    if (value === "billing/topup") return <><GroupedList><GroupedRow><Button disabled={!topUpReady} onClick={(event) => { topUpInvokerRef.current = event.currentTarget; setTopUpOpen(true); }}>{translateUi(BILLING_FIELD_LABELS.addCredits)}</Button></GroupedRow>{wallet?.stripe_purchase_offer && <GroupedRow><Button variant="outline" disabled={!walletReady} isLoading={portalPending} onClick={() => void handleStripePortal()}>{translateUi("Manage payment methods")}</Button></GroupedRow>}</GroupedList>{wallet?.stripe_purchase_offer && <p className="type-secondary text-muted-foreground">{translateUi("For company, address and tax details, use Billing & invoice details below. Changes in the payment portal do not update your invoice details here.")}</p>}{billingReady && <BillingProfileCard ownerId={ownerId} />}{fundingEnabled && <><FundingLinkPanel orgId={ownerId} orgNames={orgNames} /><TransferHistory orgId={ownerId} /></>}<BillingTopUpHistory ownerId={ownerId} presentation={presentation} /></>;
    if (value === "billing/benefits") return <AvailableBenefits catalog={catalog} view="details" />;
    if (value === "billing/bill") return <BillingBill enabled={billingReady && (!ownerId || Boolean(wallet?.lago_subscription_id))} ownerId={ownerId} />;
    if (value === "billing/activity") return <BillingActivity />;
    const fallback = usageQuery.isError
      ? <ErrorBanner message={errorMessage(usageQuery.error, "Failed to load billing usage.")} onRetry={() => void usageQuery.refetch()} />
      : usageQuery.isLoading && <Skeleton className="h-[320px] w-full" />;
    return <>
      {filters}
      <BillingUsageExplorer catalog={catalog} rows={rows} totals={selected.length ? undefined : usageQuery.data?.totals}
        dimension={search.usageGroup ?? "service"}
        onDimensionChange={usageGroup => updateSearch({ usageGroup }, true, true)}
        view={value === "usage/charts" ? "charts" : "explorer"} fallback={fallback} />
    </>;
  }
  return <AvailableBenefitsProvider key={ownerId ?? "personal"} ownerId={ownerId}><GroupedFormScope viewport><div className={`billing-page flex flex-1 flex-col gap-6 ${presentation === "page" ? "min-h-min" : "min-h-0"}`}>
    <Tabs value={tab} onValueChange={value => updateSearch({ tab: value === "usage" ? "usage" : "billing", section: undefined })} className={`tabbed-billing flex flex-1 flex-col ${presentation === "page" ? "min-h-min" : "min-h-0"}`}>
      <TabsList aria-label={translateUi("Billing and usage")}><TabsTrigger value="billing">{translateUi("Billing")}</TabsTrigger><TabsTrigger value="usage">{translateUi("Usage")}</TabsTrigger></TabsList>
      <div ref={setPageContainer} className={`relative flex flex-1 flex-col ${presentation === "page" ? "min-h-120" : "min-h-0"}`}>
        <GroupedDetailContext.Provider value={{ container: pageContainer, visible: true }}>
          <CompactScroll active={!section} hidden={Boolean(section)} style={section ? { display: "none" } : undefined} className="assistant-scrollbar flex-1 space-y-6 pb-6">
            {filters}
            <AvailableBenefits catalog={catalog} view="summary" actions={walletActions} />
            {!ownerId && !offers.isError && offers.data?.enabled && offers.data.items
              .filter(offer => offer.state === "claimable")
              .map(offer => (
                <a key={offer.id} href={`/credits/offers/${offer.id}`}
                  className="flex flex-wrap items-center gap-3 rounded-xl border border-border/50 bg-card p-4 hover:border-hairline-strong">
                  <Gift className="size-5 text-muted-foreground" aria-hidden />
                  <span className="min-w-0 flex-1 type-card-title [overflow-wrap:anywhere]">{offer.title}</span>
                  <span className="type-body tabular-nums">{formatCreditAmount(offer.amount, 12)}</span>
                  <span className="type-body-strong">{translateUi("View offer")}</span>
                </a>
              ))}
            {billingCapability && !billingReady && <GroupedList footer={translateUi("Billing is not available on this deployment.")} />}
            {catalogQuery.isError && <ErrorBanner message={translateUi("Service display names could not be loaded.")} onRetry={() => void catalogQuery.refetch()} />}
            {usageQuery.isError && !billingReady && <ErrorBanner message={translateUi("Billing availability could not be verified. Retry to enable wallet actions.")} onRetry={() => void usageQuery.refetch()} />}{usageQuery.isSuccess && <BillingUsageSummary rows={rows} compact={tab === "billing"} />}
            {disclosures(tab)}
          </CompactScroll>
          {(["billing", "usage"] as const).map(root => <SectionPages key={root} sections={BILLING_SECTIONS} titles={BILLING_SECTION_TITLES} root={root} rootTitle={BILLING_SECTION_TITLES[root]} selected={tab === root ? section : undefined} navigate={go} available={availability} render={detailPage} />)}
        </GroupedDetailContext.Provider>
      </div>
    </Tabs>
    <GroupedFormBar viewport />
  </div></GroupedFormScope></AvailableBenefitsProvider>;
}

function billingUrlSearch(search: BillingSearch) {
  return {
    tab: search.tab,
    section: search.section,
    period: search.period,
    usageGroup: search.usageGroup,
    services: search.services.length ? search.services : undefined,
    action: search.action,
    ownerId: search.ownerId,
  };
}

function UsageFilters({
  services,
  values,
  disabled,
  onServicesChange,
  period,
  onPeriodChange,
}: {
  services: ReturnType<typeof groupRows>;
  values: string[];
  disabled: boolean;
  onServicesChange: (values: string[]) => void;
  period: BillingUsagePeriod;
  onPeriodChange: (period: BillingUsagePeriod) => void;
}) {
  useUiTranslation();
  return (
    <BillingMultiSelect
      label={translateUi(BILLING_FIELD_LABELS.services)}
      itemLabel={translateUi("Service")}
      emptyLabel={translateUi("All")}
      description={translateUi("Services with recorded usage in this period.")}
      className="rounded-xl border border-border/50 bg-card px-4 py-3"
      disabled={disabled}
      values={values}
      onChange={onServicesChange}
      options={services.map((group) => ({
        id: group.key,
        label: group.name,
        detail: group.slug ?? undefined,
      }))}
      limit={BILLING_SERVICE_FILTER_LIMIT}
    >
      <div className="ml-auto min-w-0">
        <AnalyticsSelect
          label={translateUi("Time range")}
          inline
          value={period}
          onChange={(value) => onPeriodChange(value as BillingUsagePeriod)}
          options={Object.entries(periods).map(([value, label]) => ({
            value,
            label: translateUi(label),
          }))}
        />
      </div>
    </BillingMultiSelect>
  );
}

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

function isBillingNotConfigured(error: unknown): boolean {
  return error instanceof ApiError && error.errorCode === 11301;
}
