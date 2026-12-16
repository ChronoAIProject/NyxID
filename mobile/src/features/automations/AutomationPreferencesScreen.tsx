import { useEffect, useRef, useState } from "react";
import { Linking } from "react-native";
import { useIsFocused } from "@react-navigation/native";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { SheetScreenProps } from "../../app/navigationTypes";
import { useWorkspaceBack } from "../../app/WorkspaceHeader";
import {
  SettingsGroup,
  SettingsPage,
  SettingsRow,
  SettingsTextField,
  useSettingsHeaderAction,
} from "../../components/settings/SettingsList";
import { SkeletonRows } from "../../components/Skeleton";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { localizedError } from "../../i18n/localizedError";
import {
  automationBudgetLimits,
  createAutomationPreferencesApi,
  type AutomationBudgetField,
  type AutomationPreferencesPatch,
} from "../../lib/api/automationPreferencesTransport";
import { resolveErrorMessage } from "../../lib/api/errorMessages";
import { requestJson } from "../../lib/api/http";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { getFrontendUrl } from "../../lib/env";
import { automationTimezoneSchema } from "./automationContracts";
import { deviceTimezone } from "./automationTime";
import { AUTOMATION_SETTINGS } from "./AutomationUI";

const preferencesApi = createAutomationPreferencesApi(requestJson);

type BudgetDraft = Partial<Record<AutomationBudgetField, string>>;
const budgetFields = Object.keys(
  automationBudgetLimits,
) as AutomationBudgetField[];

export function AutomationPreferencesScreen({
  navigation,
}: SheetScreenProps<"AutomationPreferences">) {
  const epoch = getAuthEpoch();
  return (
    <AutomationPreferencesForm
      key={epoch}
      navigation={navigation}
      epoch={epoch}
    />
  );
}

function AutomationPreferencesForm({
  navigation,
  epoch,
}: {
  navigation: SheetScreenProps<"AutomationPreferences">["navigation"];
  epoch: number;
}) {
  const { t } = useAppLanguage();
  const { isConnected } = useNetworkStatus();
  const focused = useIsFocused();
  const client = useQueryClient();
  const queryKey = ["account", "automation-preferences", epoch] as const;
  const ensureAccount = () => {
    if (getAuthEpoch() !== epoch) {
      throw localizedError("Session expired. Please sign in again.");
    }
  };
  const preferences = useQuery({
    queryKey,
    queryFn: ({ signal }) => preferencesApi.get(ensureAccount, signal),
    enabled: focused && isConnected,
    retry: false,
  });
  const saved = preferences.data;
  const [timezone, setTimezone] = useState<string>();
  const [budgets, setBudgets] = useState<BudgetDraft>({});
  const [validationError, setValidationError] = useState<string>();
  const [browserError, setBrowserError] = useState(false);
  const [leaveAfterSave, setLeaveAfterSave] = useState(false);
  const saving = useRef(false);
  const labels: Record<AutomationBudgetField, string> = {
    schedule_minimum_minutes: t("Minimum interval (minutes)"),
    trigger_runs_per_hour: t("Runs per hour"),
    trigger_runs_per_day: t("Runs per day"),
  };
  const save = useMutation({
    mutationFn: (patch: AutomationPreferencesPatch) =>
      preferencesApi.update(patch, ensureAccount),
    onSuccess: async (result) => {
      const settingsQueryKey = [...AUTOMATION_SETTINGS, epoch];
      await Promise.all([
        client.cancelQueries({ queryKey, exact: true }),
        client.cancelQueries({ queryKey: settingsQueryKey, exact: true }),
      ]);
      if (getAuthEpoch() !== epoch) return;
      client.setQueryData(queryKey, result);
      client.setQueryData(settingsQueryKey, {
        timezone: result.timezone,
      });
      setTimezone(undefined);
      setBudgets({});
      setLeaveAfterSave(true);
    },
    onSettled: () => {
      saving.current = false;
    },
  });
  const timezoneChanged =
    timezone !== undefined && timezone.trim() !== (saved?.timezone ?? "");
  const changedBudgets = budgetFields.filter(
    (field) =>
      budgets[field] !== undefined &&
      budgets[field]?.trim() !== String(saved?.[field]),
  );
  const canSave =
    !!saved &&
    focused &&
    isConnected &&
    !preferences.isError &&
    !save.isPending &&
    (timezoneChanged || changedBudgets.length > 0);
  const dirty = timezoneChanged || changedBudgets.length > 0;
  useWorkspaceBack({
    active: false,
    defaultRole: "back",
    onBack: navigation.goBack,
    disabled: save.isPending,
    discardOnClose: dirty
      ? {
          title: t("Discard changes?"),
          message: t("Your unsaved changes will be lost."),
        }
      : undefined,
  });
  useEffect(() => {
    if (!leaveAfterSave || save.isPending || dirty || getAuthEpoch() !== epoch)
      return;
    setLeaveAfterSave(false);
    if (navigation.isFocused()) navigation.goBack();
  }, [leaveAfterSave, save.isPending, dirty, epoch, navigation]);

  function submit() {
    if (!canSave || saving.current) return;
    setValidationError(undefined);
    const patch: AutomationPreferencesPatch = {};
    if (timezoneChanged) {
      const parsed = automationTimezoneSchema.safeParse(timezone);
      if (!parsed.success) {
        setValidationError(t("Enter an IANA timezone"));
        return;
      }
      patch.timezone = parsed.data;
    }
    for (const field of changedBudgets) {
      const value = budgets[field]?.trim() ?? "";
      const parsed = Number(value);
      const { min, max } = automationBudgetLimits[field];
      if (!/^\d+$/.test(value) || parsed < min || parsed > max) {
        setValidationError(
          t("{{field}} must be a whole number from {{min}} to {{max}}.", {
            field: labels[field],
            min,
            max,
          }),
        );
        return;
      }
      patch[field] = parsed;
    }
    saving.current = true;
    save.mutate(patch);
  }

  async function openStudio() {
    setBrowserError(false);
    try {
      await Linking.openURL(new URL("/triggers", getFrontendUrl()).href);
    } catch {
      setBrowserError(true);
    }
  }

  useSettingsHeaderAction(navigation, {
    enabled: canSave,
    busy: save.isPending,
    onPress: submit,
  });

  return (
    <SettingsPage>
      {!isConnected && (
        <Notice message={t("You're offline. Connect to save changes.")} />
      )}
      {preferences.isError && (
        <>
          <Notice
            tone="error"
            message={resolveErrorMessage(preferences.error)}
          />
          <SettingsGroup inset={false}>
            <SettingsRow
              tone="action"
              label={t("Retry")}
              disabled={!isConnected}
              onPress={() => void preferences.refetch()}
            />
          </SettingsGroup>
        </>
      )}
      {preferences.isPending && preferences.isFetching && <SkeletonRows />}
      {validationError && <Notice tone="error" message={validationError} />}
      {save.error && (
        <Notice tone="error" message={resolveErrorMessage(save.error)} />
      )}
      {saved && (
        <>
          <SettingsGroup
            title={t("Automation timezone")}
            inset={false}
            footer={t(
              "Use an IANA timezone, such as Asia/Shanghai. Tasks with their own timezone keep it.",
            )}
          >
            <SettingsTextField
              accessibilityLabel={t("Automation timezone")}
              autoCapitalize="none"
              autoCorrect={false}
              editable={!save.isPending}
              maxLength={100}
              placeholder={deviceTimezone()}
              value={timezone ?? saved.timezone ?? ""}
              onChangeText={setTimezone}
            />
          </SettingsGroup>
          {budgetFields.map((field) => (
            <SettingsGroup key={field} title={labels[field]} inset={false}>
              <SettingsTextField
                accessibilityLabel={labels[field]}
                editable={!save.isPending}
                keyboardType="number-pad"
                value={budgets[field] ?? String(saved[field])}
                onChangeText={(value) =>
                  setBudgets((current) => ({ ...current, [field]: value }))
                }
              />
            </SettingsGroup>
          ))}
        </>
      )}
      <SettingsGroup
        title={t("Webhooks")}
        inset={false}
        footer={t("Manage webhook secrets in Studio.")}
      >
        <SettingsRow
          label={t("Open Triggers in Studio")}
          onPress={() => void openStudio()}
        />
      </SettingsGroup>
      {browserError && (
        <Notice tone="error" message={t("Could not open Studio.")} />
      )}
    </SettingsPage>
  );
}
