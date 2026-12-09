import { useEffect, useRef, useState } from "react";
import { Alert, AppState, Switch, View } from "react-native";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useAppLanguage } from "../../../i18n/LanguageProvider";
import { useLocalizedState } from "../../../i18n/useLocalizedState";
import {
  ActionButton,
  Card,
  Field,
  Label,
  Notice,
} from "../../../components/workspace/WorkspaceUI";
import { ApiError } from "../../../lib/api/ApiError";
import { getAuthEpoch } from "../../../lib/auth/authEpoch";
import { serviceMonitoringApi } from "../../../lib/api/servicesApi";
import {
  checksFromDraft,
  displayedMonitoringStatus,
  draftFromConfiguration,
  type MonitoringCheckResult,
  type MonitoringDraft,
  type MonitoringResult,
} from "./monitoringContracts";
import type { MonitoringOperation } from "./consoleTransport";
import { createConsoleActivation } from "./consoleActivation";

function CheckSummary({
  title,
  check,
  now,
}: {
  title: string;
  check: MonitoringCheckResult | null;
  now: number;
}) {
  const { t } = useAppLanguage();
  const status = displayedMonitoringStatus(check, now);
  const statusLabels = {
    healthy: t("Healthy"),
    unhealthy: t("Unhealthy"),
    ready: t("Ready"),
    not_ready: t("Not ready"),
    not_configured: t("Not configured"),
    unknown: t("Unknown"),
  };
  return (
    <View style={{ gap: 5 }}>
      <Label>
        {t("{{check}} status: {{status}}", { check: title, status: statusLabels[status] })}
      </Label>
      {check?.checked_at && (
        <Label muted>
          {t("Last checked: {{time}}", {
            time: Number.isFinite(Date.parse(check.checked_at))
              ? new Date(check.checked_at).toLocaleString()
              : t("Unknown"),
          })}
        </Label>
      )}
      {check?.path && (
        <Label mono muted>
          {check.path}
        </Label>
      )}
    </View>
  );
}

export function ServiceMonitoringCard({
  serviceId,
  active,
  parentBusy = false,
  onEditingChange,
  onBusyChange,
  canAct,
  captureScreenAuthority,
}: {
  serviceId: string;
  active: boolean;
  parentBusy?: boolean;
  onEditingChange?: (editing: boolean) => void;
  onBusyChange?: (busy: boolean) => void;
  canAct: () => boolean;
  captureScreenAuthority: () => () => void;
}) {
  const { t } = useAppLanguage();
  const client = useQueryClient();
  const [epoch] = useState(getAuthEpoch);
  const live = useRef(active);
  live.current = active;
  const mounted = useRef(true);
  const activation = useRef(createConsoleActivation(getAuthEpoch, active));
  activation.current.update(active && AppState.currentState === "active");
  const lock = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useLocalizedState<string>();
  const [notice, setNotice] = useLocalizedState<string>();
  const uncertainKey = [
    "workspace",
    "services",
    "monitoring-uncertain",
    epoch,
    serviceId,
  ] as const;
  const [mustReload, setMustReload] = useState(
    () => client.getQueryData(uncertainKey) === true,
  );
  const [now, setNow] = useState(Date.now);
  const [draft, setDraft] = useState<{
    revision: number;
    values: MonitoringDraft;
    needsReview?: boolean;
  }>();
  const [clearing, setClearing] = useState<number>();
  const [manual, setManual] = useState<{
    result: MonitoringResult;
    expiresAt: number;
  }>();
  const key = [
    "workspace",
    "services",
    "monitoring",
    epoch,
    serviceId,
  ] as const;
  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) =>
      serviceMonitoringApi.readMonitoring(
        serviceId,
        signal,
        activation.current.capture(),
      ),
    enabled: active,
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  useEffect(() => {
    mounted.current = true;
    activation.current.mount();
    const subscription = AppState.addEventListener("change", (state) =>
      activation.current.update(state === "active" && live.current),
    );
    return () => {
      subscription.remove();
      mounted.current = false;
      activation.current.dispose();
      onBusyChange?.(false);
    };
  }, []);
  useEffect(() => {
    onEditingChange?.(Boolean(draft));
    return () => onEditingChange?.(false);
  }, [Boolean(draft), onEditingChange]);
  useEffect(() => {
    if (!active) {
      setManual(undefined);
      setClearing(undefined);
      if (lock.current) setMustReload(true);
      void client.cancelQueries({ queryKey: key, exact: true });
      return;
    }
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 10_000);
    return () => clearInterval(timer);
  }, [active, client, epoch, serviceId]);

  function captureAuthority() {
    const checkActivation = activation.current.capture();
    const checkScreenAuthority = captureScreenAuthority();
    return () => {
      checkActivation();
      checkScreenAuthority();
    };
  }

  async function refresh(discardDraft = false) {
    if (lock.current || query.isFetching || !canAct()) return;
    const guard = captureAuthority();
    if (discardDraft) setDraft(undefined);
    setManual(undefined);
    setClearing(undefined);
    setError(undefined);
    setNotice(undefined);
    const result = await query.refetch();
    if (!result.isSuccess || !result.data) return;
    try {
      guard();
    } catch {
      return;
    }
    if (mustReload) {
      setDraft((current) => current && { ...current, needsReview: true });
    }
    setMustReload(false);
    client.setQueryData(uncertainKey, false);
  }
  async function execute(input: MonitoringOperation) {
    if (
      lock.current ||
      !canAct() ||
      mustReload ||
      client.getQueryData(uncertainKey) === true ||
      !query.data ||
      query.isFetching
    )
      return;
    const guard = captureAuthority();
    lock.current = true;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    setManual(undefined);
    client.setQueryData(uncertainKey, true);
    onBusyChange?.(true);
    try {
      guard();
      const value = await serviceMonitoringApi.operate(
        serviceId,
        query.data.user.id,
        input,
        guard,
      );
      guard();
      if (value.kind !== "validate") {
        setDraft(undefined);
        setClearing(undefined);
        const result = await query.refetch();
        guard();
        if (result.isError) {
          setMustReload(true);
          setError(() => t("The latest monitoring status could not be read. Refresh before continuing."));
        } else {
          client.setQueryData(uncertainKey, false);
          setNotice(() =>
            input.kind === "clear"
              ? t("Monitoring overrides cleared.")
              : input.kind === "save" ? t("Monitoring configuration saved.") : undefined,
          );
        }
      } else {
        client.setQueryData(uncertainKey, false);
        const at = Date.now();
        setNow(at);
        setManual({
          result: value.result,
          expiresAt: at + 60_000,
        });
      }
    } catch (cause) {
      if (mounted.current && getAuthEpoch() === epoch) {
        setMustReload(true);
        setError(() =>
          cause instanceof ApiError && cause.statusCode === 409
            ? t("Configuration changed in another editor. Reload and review the latest values before saving.")
            : t("{{error}} Refresh and review monitoring before trying again.", {
                error: cause instanceof Error ? cause.message : t("Monitoring action failed."),
              }),
        );
      }
    } finally {
      lock.current = false;
      if (mounted.current) {
        setBusy(false);
        onBusyChange?.(false);
      }
    }
  }
  function submitDraft(kind: "save" | "validate") {
    if (!draft || draft.needsReview) return;
    try {
      const checks = checksFromDraft(draft.values);
      if (kind === "validate" && !checks.health && !checks.readiness) {
        setError(() => t("Enable at least one check to test a draft."));
        return;
      }
      void execute(
        kind === "save"
          ? { kind, revision: draft.revision, checks }
          : { kind, checks },
      );
    } catch (cause) {
      setError(() =>
        cause instanceof Error
          ? cause.message
          : t("Review your check configuration."),
      );
    }
  }
  const unavailable =
    query.data === null ||
    (query.error instanceof ApiError &&
      query.error.errorKey === "monitoring_not_configured");
  if (
    !active ||
    getAuthEpoch() !== epoch ||
    (!draft && (query.isPending || unavailable))
  )
    return null;
  const data =
    query.isError || query.isFetching ? undefined : query.data?.response;
  const blocked = busy || parentBusy || query.isFetching || mustReload;
  const draftBlocked = blocked || draft?.needsReview || !data?.can_manage;
  return (
    <Card>
      <Label accessibilityRole="header">{t("Health and readiness")}</Label>
      {(query.isError || unavailable) && (
        <Notice
          tone="error"
          message={query.error instanceof ApiError && query.error.statusCode === 403
            ? t("You do not have access to monitoring for this connection.")
            : t("Monitoring is unavailable. Health and readiness are unknown.")}
        />
      )}
      {data && (
        <>
          <CheckSummary title={t("Health")} check={data.status.health} now={now} />
          <CheckSummary
            title={t("Readiness")}
            check={data.status.readiness}
            now={now}
          />
          {data.can_probe && <Label muted>{t("Running a check may require approval or use service credits.")}</Label>}
          {!data.can_manage && <Label muted>{t("Only an authorized manager can configure monitoring.")}</Label>}
        </>
      )}
      {notice && <Notice tone="success" message={notice} />}
      {error && <Notice tone="error" message={error} />}
      <ActionButton
        label={
          mustReload
            ? t("Reload and review latest monitoring")
            : t("Refresh monitoring")
        }
        variant="secondary"
        disabled={busy || parentBusy || query.isFetching}
        onPress={() => {
          if (!draft || mustReload || draft.needsReview) {
            void refresh();
            return;
          }
          Alert.alert(t("Discard monitoring changes?"), undefined, [
            { text: t("Cancel"), style: "cancel" },
            { text: t("Discard"), style: "destructive", onPress: () => void refresh(true) },
          ]);
        }}
      />
      {data?.can_probe && (
        <ActionButton
          label={t("Check now")}
          variant="secondary"
          disabled={blocked || Boolean(draft) || clearing !== undefined}
          loading={busy}
          onPress={() => void execute({ kind: "probe" })}
        />
      )}
      {manual && !query.isError && (
        <View style={{ gap: 10 }}>
          <Label>{t("Draft test result")}</Label>
          {now >= manual.expiresAt ? (
            <Label muted>
              {t("Draft test result expired.")}
            </Label>
          ) : (
            <>
              <CheckSummary
                title={t("Health")}
                check={manual.result.health}
                now={now}
              />
              <CheckSummary
                title={t("Readiness")}
                check={manual.result.readiness}
                now={now}
              />
            </>
          )}
        </View>
      )}
      {data?.can_manage && data.configuration && !draft && clearing === undefined && (
        <>
          <ActionButton
            label={t("Configure monitoring")}
            variant="secondary"
            disabled={blocked}
            onPress={() => {
              setError(undefined);
              setDraft({
                revision: data.configuration!.revision,
                values: draftFromConfiguration(data.configuration!),
              });
            }}
          />
          {(data.configuration.owner_config.health ||
            data.configuration.owner_config.readiness) && (
            <ActionButton
              label={t("Clear monitoring overrides")}
              variant="secondary"
              disabled={blocked}
              onPress={() => setClearing(data.configuration!.revision)}
            />
          )}
        </>
      )}
      {clearing !== undefined && data?.can_manage && data.configuration && (
        <>
          <Notice message={t("Clear health and readiness overrides? A built-in or discovered health check can take over.")} />
          <ActionButton
            label={t("Confirm clear configuration")}
            variant="danger"
            disabled={blocked}
            onPress={() =>
              void execute({
                kind: "clear",
                revision: clearing,
              })
            }
          />
          <ActionButton
            label={t("Keep configuration")}
            variant="secondary"
            disabled={busy}
            onPress={() => setClearing(undefined)}
          />
        </>
      )}
      {draft && (
        <View style={{ gap: 14 }}>
          <Label>{t("Configure monitoring")}</Label>
          {draft.needsReview && (
            <Notice
              message={t("Your draft is preserved. Cancel monitoring changes, then open Configure monitoring to review the latest saved values.")}
            />
          )}
          <Label muted>
            {t("Use service-relative GET paths such as healthz. Readiness requires an owner check.")}
          </Label>
          {(["health", "readiness"] as const).map((kind) => {
            const value = draft.values[kind];
            const change = (patch: Partial<typeof value>) => {
              setManual(undefined);
              setDraft({
                ...draft,
                values: { ...draft.values, [kind]: { ...value, ...patch } },
              });
            };
            const checkLabel = kind === "health" ? t("Health") : t("Readiness");
            const editable = !draftBlocked;
            return (
              <View key={kind} style={{ gap: 10 }}>
                <Label>
                  {kind === "health" ? t("Health override") : t("Readiness check")}
                </Label>
                <Switch
                  accessibilityLabel={t("Enable {{check}} check", { check: checkLabel })}
                  value={value.enabled}
                  disabled={!editable}
                  onValueChange={(enabled) => change({ enabled })}
                />
                {value.enabled && (
                  <>
                    <Field
                      label={t("GET path")}
                      value={value.path}
                      onChangeText={(path) => change({ path })}
                      autoCorrect={false}
                      editable={editable}
                    />
                    <Field
                      label={t("Expected HTTP status codes")}
                      value={value.statuses}
                      onChangeText={(statuses) => change({ statuses })}
                      autoCorrect={false}
                      editable={editable}
                    />
                    <Field
                      label={t("Body contains (optional)")}
                      value={value.body}
                      onChangeText={(body) => change({ body })}
                      autoCorrect={false}
                      editable={editable}
                    />
                  </>
                )}
              </View>
            );
          })}
          <ActionButton
            label={t("Test draft")}
            variant="secondary"
            disabled={draftBlocked || !data?.can_probe}
            onPress={() => submitDraft("validate")}
          />
          <ActionButton
            label={t("Save monitoring")}
            disabled={draftBlocked}
            onPress={() => submitDraft("save")}
          />
          <ActionButton
            label={t("Cancel monitoring changes")}
            variant="secondary"
            disabled={busy}
            onPress={() => {
              setDraft(undefined);
              setManual(undefined);
              setError(undefined);
            }}
          />
        </View>
      )}
    </Card>
  );
}
