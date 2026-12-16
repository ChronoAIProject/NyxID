import { useRef, useState } from "react";
import { useIsFocused } from "@react-navigation/native";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useWorkspaceBack } from "../../app/WorkspaceHeader";
import type { SheetScreenProps } from "../../app/navigationTypes";
import { SettingsGroup, SettingsPage, SettingsRow } from "../../components/settings/SettingsList";
import { Field, Notice } from "../../components/workspace/WorkspaceUI";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { localizedError } from "../../i18n/localizedError";
import { requestJson } from "../../lib/api/http";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { limitFields, limitsPatch, nyxbotLimitsSchema, type LimitDraft, type NyxbotLimits } from "./nyxbotLimits";
import { useAccountSecurityRefresh } from "./useAccountSecurityRefresh";

const path = "/assistant/nyxagent/settings";
async function fetchLimits(signal?: AbortSignal) {
  return nyxbotLimitsSchema.parse(await requestJson(path, { signal }));
}

export function NyxbotLimitsScreen({ navigation }: SheetScreenProps<"NyxbotLimits">) {
  const { t } = useAppLanguage();
  const client = useQueryClient();
  const focused = useIsFocused();
  const { isConnected } = useNetworkStatus();
  const online = useRef(isConnected);
  online.current = isConnected;
  const epoch = getAuthEpoch();
  const key = ["workspace", "nyxbot-limits", epoch] as const;
  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => fetchLimits(signal),
    enabled: focused && isConnected,
    retry: false,
  });
  const scope = useAccountSecurityRefresh(() => {
    if (online.current) void client.invalidateQueries({ queryKey: key, exact: true });
  });
  const [{ draft, snapshot }, setEdit] = useState<{
    draft: LimitDraft;
    snapshot?: NyxbotLimits;
  }>({ draft: {} });
  const [busy, setBusy] = useState(false);
  const [needsReload, setNeedsReload] = useState(false);
  const [error, setError] = useState<string>();
  const [saved, setSaved] = useState(false);
  const lock = useRef(false);
  const baseline = snapshot ?? query.data;
  const candidate = baseline && limitsPatch(draft, baseline, query.data ?? baseline);
  const dirty = Boolean(baseline && limitFields.some(([field]) => draft[field] !== undefined && draft[field] !== String(baseline[field])));
  useWorkspaceBack({
    active: false,
    onBack: () => navigation.goBack(),
    defaultRole: "back",
    disabled: busy,
    discardOnClose: dirty ? {
      title: t("Discard unsaved changes?"),
      message: t("Your unsaved NyxBot limits will be discarded."),
    } : undefined,
  });

  function clearDraft() {
    setEdit({ draft: {} });
  }

  async function save() {
    if (!baseline || !dirty || candidate?.error || lock.current || needsReload || !scope() || !online.current) return;
    const ticket = scope.capture();
    function authorityGuard() {
      ticket.assertCurrent();
      if (!online.current) throw localizedError("Reconnect before saving.");
    }
    lock.current = true;
    setBusy(true);
    setError(undefined);
    setSaved(false);
    let sent = false;
    try {
      const latest = await fetchLimits();
      authorityGuard();
      const result = limitsPatch(draft, baseline, latest);
      if (!result.patch) {
        setNeedsReload(true);
        setError(t("Limits changed. Reload the current limits before saving."));
        return;
      }
      let confirmed = latest;
      if (Object.keys(result.patch).length > 0) {
        sent = true;
        confirmed = nyxbotLimitsSchema.parse(await requestJson(path, {
          method: "PUT",
          body: result.patch,
          authorityGuard,
          retryOnAuthFailure: false,
        }));
      }
      authorityGuard();
      await client.cancelQueries({ queryKey: key, exact: true });
      authorityGuard();
      client.setQueryData(key, confirmed);
      void client.invalidateQueries({ queryKey: ["workspace", "agents", "list"] });
      clearDraft();
      setSaved(true);
    } catch (cause) {
      if (epoch === getAuthEpoch()) {
        if (sent) setNeedsReload(true);
        if (ticket.isCurrent())
          setError(cause instanceof Error ? cause.message : t("The request could not be completed. Try again."));
      }
    } finally {
      lock.current = false;
      if (epoch === getAuthEpoch()) setBusy(false);
    }
  }

  async function reload() {
    if (!scope() || !online.current || lock.current) return;
    const ticket = scope.capture();
    const result = await query.refetch();
    if (result.isSuccess && ticket.isCurrent()) {
      clearDraft();
      setNeedsReload(false);
      setError(undefined);
      setSaved(false);
    }
  }

  return (
    <SettingsPage>
      <SettingsGroup footer={t("These limits apply to your personal NyxBot workspace.")}>
        {query.data && limitFields.map(([field, label, minimum]) => (
          <Field
            key={field}
            label={t("{{label}} ({{minimum}}–{{maximum}})", {
              label: t(label),
              minimum,
              maximum: query.data[`${field}_limit`],
            })}
            keyboardType="number-pad"
            value={draft[field] ?? String(query.data[field])}
            editable={focused && isConnected && !busy && !query.isError && !needsReload}
            onChangeText={(value) => {
              const displayed = query.data;
              if (!displayed) return;
              setEdit((previous) => {
                const original = previous.draft[field] === undefined
                  ? displayed[field]
                  : previous.snapshot![field];
                const next = { ...previous.draft, [field]: value };
                if (value === String(original)) delete next[field];
                return {
                  draft: next,
                  snapshot: {
                    ...(previous.snapshot ?? displayed),
                    [field]: original,
                  },
                };
              });
              setSaved(false);
              setError(undefined);
            }}
          />
        ))}
        {(!isConnected || query.isError || error) && (
          <Notice tone="error" message={error ?? t("Could not load current NyxBot limits. Reconnect or retry.")} />
        )}
        {isConnected && !baseline && query.isPending && <SettingsRow label={t("Loading…")} />}
        {candidate?.error === "range" && <Notice tone="error" message={t("Enter a whole number within the displayed range.")} />}
        {(needsReload || candidate?.error === "conflict") && <Notice tone="error" message={t("Reload current limits to continue.")} />}
        {saved && <Notice tone="success" message={t("NyxBot limits saved.")} />}
        {query.data && (
          <SettingsRow
            label={busy ? t("Saving…") : t("Save limits")}
            tone="action"
            disabled={busy || !isConnected || query.isError || needsReload || !dirty || !!candidate?.error}
            onPress={() => void save()}
          />
        )}
        {(needsReload || candidate?.error === "conflict" || query.isError) && (
          <SettingsRow label={t("Reload limits")} disabled={busy || query.isFetching || !isConnected} onPress={() => void reload()} />
        )}
      </SettingsGroup>
    </SettingsPage>
  );
}
