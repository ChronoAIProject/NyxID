import { useAppLanguage } from "../../i18n/LanguageProvider";
import { translateApp } from "../../i18n/appTranslation";
import { useEffect, useMemo, useRef, useState } from "react";
import { AppState } from "react-native";
import { useIsFocused } from "@react-navigation/native";
import { useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { z } from "zod";
import { ActionButton, Label, Notice, WorkspacePage } from "../../components/workspace/WorkspaceUI";
import { SettingsGroup, SettingsPage, SettingsRow } from "../../components/settings/SettingsList";
import { SegmentControl } from "../../components/SegmentControl";
import { SkeletonRows } from "../../components/Skeleton";
import { usePullRefresh } from "../../hooks/usePullRefresh";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { billingApi } from "../../lib/api/billingApi";
import { ApiError } from "../../lib/api/ApiError";
import { useAuthSession } from "../auth/AuthSessionContext";
import { billingPeriodSchema, serviceUsage, type BillingPeriod } from "./billingContracts";
import type { BillingRead } from "./billingTransport";
import { BillingHistoryRow, BillingServiceCard, BillingWalletCard } from "./BillingPresentation";
import { useWalletReadiness } from "./useWalletReadiness";

// ownerId is retained for route compatibility; this screen reads personal billing only.
export type UsageCreditsRouteParams = { period?: BillingPeriod; ownerId?: string;
};
export type UsageCreditsScreenProps = { route?: { params?: UsageCreditsRouteParams };
};
const periods = ["24h", "7d", "30d"] as const;

function message(error: unknown) {
  if (error instanceof z.ZodError) return translateApp(
      "This server returned unsupported billing data. Please try again later.",
    );
  if (error instanceof ApiError && error.statusCode === 403) return translateApp("You do not have access to these billing details.");
  return translateApp("Could not load billing details. Please try again.");
}

type ReadQuery = Pick<UseQueryResult<BillingRead<unknown>>, "data" | "isError" | "error">;
function unavailable(queries: ReadQuery[]) {
  const failed = queries.find((query) => query.isError);
  if (failed) return message(failed.error);
  if (queries.some((query) => query.data?.kind === "unsupported")) return translateApp("Billing isn't available on this server.");
  if (queries.some((query) => query.data?.kind === "disabled")) return translateApp("Billing isn't enabled for this account.");
  return undefined;
}

export function UsageCreditsScreen({ route }: UsageCreditsScreenProps = {}) {
  useAppLanguage();
  const [period, setPeriod] = useState<BillingPeriod>(() => billingPeriodSchema.catch("30d").parse(route?.params?.period));
  const [history, setHistory] = useState({ epoch: getAuthEpoch(), expanded: false });
  const [foreground, setForeground] = useState(AppState.currentState === "active");
  const [serviceLimit, setServiceLimit] = useState(10);
  const focused = useIsFocused();
  const { isConnected, recheckConnection } = useNetworkStatus();
  const { isAuthenticated } = useAuthSession();
  const epoch = getAuthEpoch();
  const expanded = history.epoch === epoch && history.expanded;
  const active = focused && foreground && isConnected && isAuthenticated;
  const canRefresh = useRef(false);
  const mounted = useRef(true);
  const historyOpen = useRef(false);
  canRefresh.current = focused && foreground && isAuthenticated;
  historyOpen.current = expanded;
  const client = useQueryClient();
  const root = ["workspace", "billing", epoch] as const;
  useEffect(() => {
    const listener = AppState.addEventListener("change", (state) => setForeground(state === "active"));
    return () => listener.remove();
  }, []);
  useEffect(() => {
    if (!active) void client.cancelQueries({ queryKey: ["workspace", "billing", epoch] });
  }, [active, epoch, client]);
  useEffect(() => () => { void client.cancelQueries({ queryKey: ["workspace", "billing", epoch] }); }, [epoch, client]);
  useEffect(() => {
    mounted.current = true;
    return () => { canRefresh.current = false; mounted.current = false; };
  }, []);
  useEffect(() => { setPeriod(billingPeriodSchema.catch("30d").parse(route?.params?.period)); }, [route?.params?.period]);
  const setup = useWalletReadiness(active, epoch);
  const readiness = setup.query;
  const wallet = useQuery({ queryKey: [...root, "wallet"], queryFn: ({ signal }) => billingApi.wallet(signal), enabled: active, retry: false, staleTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false });
  const grants = useQuery({ queryKey: [...root, "grants", "personal"], queryFn: ({ signal }) => billingApi.grants(undefined, signal), enabled: active, retry: false, staleTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false });
  const allowances = useQuery({ queryKey: [...root, "allowances", "personal"], queryFn: ({ signal }) => billingApi.allowances(undefined, signal), enabled: active, retry: false, staleTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false });
  const usage = useQuery({ queryKey: [...root, "usage", period], queryFn: ({ signal }) => billingApi.usage(period, signal), enabled: active && expanded, retry: false, staleTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false });
  const services = useMemo(() => usage.data?.kind === "ready" ? serviceUsage(usage.data.data.rows) : [], [usage.data]);
  useEffect(() => { setServiceLimit(10); }, [period, epoch]);
  const status = !readiness.isError && readiness.data?.kind === "ready" ? readiness.data.data.status : undefined;
  // Each ready observation gets one minimal-view recovery read. Initial
  // outages and disabled views can recover just like an earlier null view.
  const readyObservation = `${epoch}:${readiness.dataUpdatedAt}`;
  const readyWalletRefresh = useRef<string | undefined>(undefined);
  const [readyWalletSettled, setReadyWalletSettled] = useState<string>();
  const walletDenied = wallet.isError && wallet.error instanceof ApiError && (wallet.error.statusCode === 401 || wallet.error.statusCode === 403);
  const needsReadyView = status === "ready" && !walletDenied && (
    wallet.isError || wallet.data?.kind === "disabled" || (wallet.data?.kind === "ready" && wallet.data.data === null)
  );
  const readyViewLoading = needsReadyView && (wallet.isFetching || readyWalletSettled !== readyObservation);
  useEffect(() => {
    if (!active || !needsReadyView || wallet.isFetching || readyWalletRefresh.current === readyObservation) return;
    readyWalletRefresh.current = readyObservation;
    const settled = () => {
      if (mounted.current && getAuthEpoch() === epoch && readyWalletRefresh.current === readyObservation) setReadyWalletSettled(readyObservation);
    };
    void wallet.refetch().then(settled, settled);
  }, [active, epoch, needsReadyView, readyObservation, wallet.isFetching, wallet.refetch]);
  const fetching = readiness.isFetching || wallet.isFetching || grants.isFetching || allowances.isFetching || (expanded && usage.isFetching);
  async function refresh() {
    if (fetching || !focused || !foreground || !isAuthenticated) return;
    if (!isConnected && !(await recheckConnection())) return;
    if (!canRefresh.current || getAuthEpoch() !== epoch) return;
    setup.reset();
    await Promise.allSettled([readiness.refetch(), wallet.refetch(), grants.refetch(), allowances.refetch(), ...(historyOpen.current ? [usage.refetch()] : [])]);
  }
  // `fetching` still gates Retry; only a pull shows the spinner.
  const pull = usePullRefresh(refresh);
  function toggleHistory() {
    if (expanded) void client.cancelQueries({ queryKey: [...root, "usage"] });
    historyOpen.current = !expanded;
    setHistory({ epoch, expanded: !expanded });
  }
  if (!isAuthenticated) return (
      <WorkspacePage title={translateApp("Usage & credits")}
        showHeading={false}><Label>
          {translateApp("Sign in to review your usage and credits.")}
        </Label></WorkspacePage>
    );
  const protectedQueries = [readiness, wallet, grants, allowances, ...(expanded ? [usage] : [])];
  const denied = protectedQueries.find((query) => query.isError && query.error instanceof ApiError && (query.error.statusCode === 401 || query.error.statusCode === 403));
  const legacyReadiness = !readiness.isError && readiness.data?.kind === "unsupported";
  const readinessLoading = !readiness.data && !readiness.isError;
  const walletAllowed = readiness.data?.kind !== "disabled" && (!status || status === "ready");
  const walletData = !wallet.isError && wallet.data?.kind === "ready" && walletAllowed ? wallet.data.data : undefined;
  const grantData = !grants.isError && grants.data?.kind === "ready" ? grants.data.data.grants : undefined;
  const allowanceData = !allowances.isError && allowances.data?.kind === "ready" ? allowances.data.data.allowances : undefined;
  let setupMessage: string | undefined;
  if (readiness.isError) setupMessage = message(readiness.error);
  else if (readiness.data?.kind === "unsupported") setupMessage = translateApp("Account setup status isn't available on this server.");
  else if (readiness.data?.kind === "disabled") setupMessage = translateApp("Billing isn't enabled for this account.");
  else if (readiness.data?.kind === "ready" && status === "disabled") setupMessage = readiness.data.data.reason === "rollout_disabled"
    ? translateApp("Billing isn't enabled for this account.") : translateApp("Billing isn't available on this server.");
  else if (status === "not_eligible") setupMessage = translateApp("This account isn't eligible for billing.");
  else if (status === "provisioning") setupMessage = translateApp("Preparing your billing account.");
  else if (status === "failed") setupMessage = readiness.data?.kind === "ready" && readiness.data.data.retryable
    ? translateApp("Account setup is temporarily unavailable. We'll check again.")
    : translateApp("Could not prepare your billing account. Please try again later.");
  if (setup.exhausted) setupMessage = translateApp("Automatic account checks have paused. Try refreshing again later.");
  const notices = new Map<string, "info" | "error">();
  if (setupMessage) notices.set(setupMessage, readiness.isError || status === "failed" ? "error" : "info");
  const walletIssue = unavailable([wallet]);
  if (walletIssue && !readyViewLoading && (status === "ready" || legacyReadiness || readiness.isError)) notices.set(walletIssue, wallet.isError ? "error" : "info");
  if (!wallet.isError && wallet.data?.kind === "ready" && wallet.data.data === null) {
    if (legacyReadiness) notices.set(translateApp("No billing account yet."), "info");
    else if (status === "ready" && !readyViewLoading) notices.set(translateApp("Your balance is unavailable. Try refreshing."), "info");
  }
  if (grants.isError) notices.set(translateApp("Could not load included credits. Please try again."), "error");
  else if (grants.data && grants.data.kind !== "ready") notices.set(translateApp("Included credits are unavailable on this account or server."), "info");
  if (allowances.isError) notices.set(translateApp("Could not load free usage. Please try again."), "error");
  else if (allowances.data && allowances.data.kind !== "ready") notices.set(translateApp("Free usage is unavailable on this account or server."), "info");
  const historyIssue = expanded ? unavailable([usage]) : undefined;
  return (
    <SettingsPage refreshing={pull.refreshing} onRefresh={pull.onRefresh}>
      {denied ? (
        <>
          <Notice tone="error" message={message(denied.error)} />
          <ActionButton label={translateApp("Retry")} variant="secondary" disabled={fetching} onPress={() => void refresh()} />
        </>
      ) : (
        <>
          {!isConnected && <Notice message={walletData ? translateApp("Offline. Showing your saved balance.") : translateApp("Offline. Connect to load your balance.")} />}
          {[...notices].map(([notice, tone]) => <Notice key={notice} message={notice} tone={tone} />)}
          {notices.size > 0 && <ActionButton label={translateApp("Retry")} variant="secondary" disabled={fetching} onPress={() => void refresh()} />}
          {isConnected && (readyViewLoading || (readinessLoading && !walletData) || (!wallet.data && !wallet.isError)) && <SkeletonRows rows={3} icon={false} detail={false} title accessibilityLabel={translateApp("Loading balance")} />}
          {(walletData || grantData || allowanceData) && <BillingWalletCard wallet={walletData} grants={grantData ?? []} allowances={allowanceData ?? []} now={Date.now()} />}
          {(!grantData && !grants.data && !grants.isError || !allowanceData && !allowances.data && !allowances.isError) && isConnected &&
            <SkeletonRows rows={2} icon={false} title accessibilityLabel={translateApp("Loading included credits and free usage")} />}
          {!isConnected && notices.size === 0 && <ActionButton label={translateApp("Retry")} variant="secondary" disabled={fetching} onPress={() => void refresh()} />}
          <BillingHistoryRow expanded={expanded} onPress={toggleHistory} />
          {expanded && (
            <>
              <SegmentControl segments={[{ label: translateApp("24 hours") }, { label: translateApp("7 days") }, { label: translateApp("30 days") }]} activeIndex={periods.indexOf(period)} onPress={(index) => setPeriod(periods[index] ?? "30d")} />
              {historyIssue ? (
                <>
                  <Notice tone="error" message={historyIssue} />
                  <ActionButton label={translateApp("Retry")} variant="secondary" disabled={fetching} onPress={() => void refresh()} />
                </>
              ) : usage.data?.kind === "ready" ? (
                <SettingsGroup title={translateApp("Usage by service")} inset={false} footer={usage.data.data.billing.rates_are_approximate ? translateApp("Usage costs are estimates.") : undefined}>
                  {services.length === 0 && <SettingsRow label={translateApp("No usage recorded for this period")} />}
                  {services.slice(0, serviceLimit).map((service) => <BillingServiceCard key={`${period}:${service.key}`} service={service} />)}
                  {services.length > serviceLimit && <SettingsRow tone="action" label={translateApp("Show More Services")} onPress={() => setServiceLimit((limit) => limit + 10)} />}
                </SettingsGroup>
              ) : isConnected ? (
                <SkeletonRows rows={3} icon={false} title accessibilityLabel={translateApp("Loading usage")} />
              ) : <Label muted>{translateApp("Offline. Connect to load usage.")}</Label>}
            </>
          )}
        </>
      )}
    </SettingsPage>
  );
}
