import { useEffect, useRef, useState } from "react";
import {
  Alert,
  AppState,
  Keyboard,
  KeyboardAvoidingView,
  Modal,
  Platform,
  ScrollView,
  StyleSheet,
  View,
} from "react-native";
import * as Clipboard from "expo-clipboard";
import { useQuery } from "@tanstack/react-query";
import { SafeAreaProvider, SafeAreaView } from "react-native-safe-area-context";
import {
  ActionButton,
  Label,
  Notice,
} from "../../components/workspace/WorkspaceUI";
import { useNativeSheetDismiss } from "../../components/workspace/useNativeSheetDismiss";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { automationsApi } from "../../lib/api/automationsApi";
import { getAuthAccountId } from "../../lib/auth/authAccount";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { useTheme } from "../../theme/ThemeContext";
import { spacing, typeScale } from "../../theme/designTokens";
import type { Automation } from "./automationContracts";
import {
  automationEditorDraft,
  AutomationEditorValidationError,
  createAutomationFromDraft,
  updateAutomationFromDraft,
  type AutomationEditorDraft,
  type AutomationEditorField,
  type AutomationPrefill,
} from "./automationEditorDraft";
import { AutomationEditorFields } from "./AutomationEditorFields";
import { AutomationEditorCredentials } from "./AutomationEditorCredentials";
import { useAutomationSchedulePreview } from "./useAutomationSchedulePreview";
import {
  isConfirmedCreateRefusal,
  UNCERTAIN_AUTOMATION_CREATE,
} from "./automationCreateOutcome";

type EditorAgent = {
  id: string;
  name: string;
  display_name?: string | null;
  status?: string;
  can_use?: boolean;
};
type Secret = { label: string; value: string };
type EditorProps = {
  row?: Automation;
  agents: readonly EditorAgent[];
  agentId?: string;
  defaultTimezone: string;
  prefill?: AutomationPrefill;
  watchId?: string;
  onDismiss: () => void;
  onSaved: (automation: Automation) => void;
  onCreateUncertain?: () => void;
};

/** The parent conditionally mounts one editor with the task it is editing. */
export function AutomationEditor({
  row,
  agents,
  agentId,
  defaultTimezone,
  prefill,
  watchId,
  onDismiss,
  onSaved,
  onCreateUncertain,
}: EditorProps) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const sheet = useNativeSheetDismiss(onDismiss);
  const [openedRow] = useState(row);
  const [initial, setInitial] = useState(() =>
    automationEditorDraft(defaultTimezone, row, prefill, agentId),
  );
  const [draft, setDraft] = useState(initial);
  const timezoneEdited = useRef(false);
  useEffect(() => {
    if (openedRow || timezoneEdited.current) return;
    setInitial((value) => ({ ...value, timezone: defaultTimezone }));
    setDraft((value) => ({ ...value, timezone: defaultTimezone }));
  }, [openedRow, defaultTimezone]);
  const [busy, setBusy] = useState(false);
  const [advanced, setAdvanced] = useState(false);
  const [error, setError] = useState<{
    message: string;
    field?: AutomationEditorField;
  }>();
  const [saved, setSaved] = useState<{ row: Automation; secrets: Secret[] }>();
  const [revealed, setRevealed] = useState<string>();
  const [copied, setCopied] = useState<string>();
  const [createUncertain, setCreateUncertain] = useState(false);
  const revisionChanged =
    !!openedRow && row?.updated_at !== openedRow.updated_at;
  const dirty = JSON.stringify(draft) !== JSON.stringify(initial);
  const scope = useRef({
    accountId: getAuthAccountId(),
    epoch: getAuthEpoch(),
  }).current;
  const mounted = useRef(true);
  const committed = useRef(false);
  const saveFlight = useRef<AbortController | null>(null);
  const latestRevision = useRef(row?.updated_at);
  latestRevision.current = row?.updated_at;

  useEffect(() => {
    mounted.current = true;
    const subscription = AppState.addEventListener("change", (state) => {
      if (state !== "active") {
        setRevealed(undefined);
        setCopied(undefined);
      }
    });
    return () => {
      subscription.remove();
      mounted.current = false;
      saveFlight.current?.abort();
    };
  }, []);

  const preview = useAutomationSchedulePreview(draft, scope.accountId);
  const useChannel =
    draft.delivery === "assistant" && draft.destination === "chat";
  const chats = useQuery({
    queryKey: ["workspace", "automation-channel-destinations", scope.accountId],
    enabled: useChannel,
    retry: false,
    queryFn: ({ signal }) =>
      automationsApi.chats({
        signal,
        expectedAccountId: scope.accountId ?? undefined,
      }),
  });
  const targetOptions = agents
    .filter((agent) => agent.can_use !== false && agent.status !== "destroyed")
    .map((agent) => ({
      value: agent.id,
      label: agent.display_name ?? agent.name,
    }));
  const channelOptions = (chats.data ?? []).map((chat) => ({
    value: chat.id,
    label: chat.bot_label,
    description: chat.title || chat.kind || undefined,
  }));

  function change<K extends AutomationEditorField>(
    field: K,
    value: AutomationEditorDraft[K],
  ) {
    if (saveFlight.current) return;
    if (field === "timezone") timezoneEdited.current = true;
    setDraft((previous) => ({ ...previous, [field]: value }));
    setError(undefined);
  }

  function dismiss() {
    if (saveFlight.current) return;
    Keyboard.dismiss();
    if (createUncertain) {
      sheet.close(() => {
        if (sameAccount()) onCreateUncertain?.();
      });
      return;
    }
    if (saved) {
      sheet.close(() => {
        if (sameAccount()) onSaved(saved.row);
      });
      return;
    }
    if (!dirty) {
      sheet.close();
      return;
    }
    Alert.alert(
      t("Discard changes?"),
      t("Your unsaved changes will be lost."),
      [
        { text: t("Keep editing"), style: "cancel" },
        {
          text: t("Discard"),
          style: "destructive",
          onPress: () => sheet.close(),
        },
      ],
    );
  }

  function sameAccount() {
    return (
      mounted.current &&
      getAuthEpoch() === scope.epoch &&
      getAuthAccountId() === scope.accountId
    );
  }

  async function save() {
    if (
      saveFlight.current ||
      committed.current ||
      revisionChanged ||
      (!dirty && openedRow)
    )
      return;
    if (
      !scope.accountId ||
      !sameAccount() ||
      AppState.currentState !== "active"
    )
      return;
    const controller = new AbortController();
    let createDispatched = false;
    const request = {
      signal: controller.signal,
      expectedAccountId: scope.accountId,
      beforeSend: () => {
        if (
          !sameAccount() ||
          controller.signal.aborted ||
          AppState.currentState !== "active" ||
          latestRevision.current !== openedRow?.updated_at
        ) {
          throw new Error(t("The automation editor is no longer active."));
        }
        if (!openedRow) createDispatched = true;
      },
    };
    saveFlight.current = controller;
    setBusy(true);
    setError(undefined);
    Keyboard.dismiss();
    try {
      const patch = openedRow
        ? updateAutomationFromDraft(draft, initial)
        : undefined;
      const input = openedRow
        ? undefined
        : createAutomationFromDraft(draft, watchId);
      const delivery = patch?.delivery ?? input?.delivery;
      if (
        delivery?.type === "assistant" &&
        !targetOptions.some((entry) => entry.value === delivery.agent_id)
      ) {
        throw new AutomationEditorValidationError(
          "agentId",
          "Choose an agent you can use",
        );
      }
      if (
        delivery?.type === "assistant" &&
        delivery.deliver_to.type === "chat"
      ) {
        const chatId = delivery.deliver_to.chat_id;
        if (!channelOptions.some((entry) => entry.value === chatId)) {
          throw new AutomationEditorValidationError(
            "chat",
            "Choose a chat that allows posts",
          );
        }
      }
      let result: {
        trigger: Automation;
        secret?: string | null;
        delivery_signing_secret?: string | null;
      };
      if (openedRow && patch) {
        if (!Object.keys(patch).length) {
          sheet.close();
          return;
        }
        const current = await automationsApi.detail(openedRow.id, request);
        if (current.updated_at !== openedRow.updated_at) {
          throw new Error("This automation changed. Reopen it before saving.");
        }
        result = await automationsApi.update(openedRow.id, patch, request);
      } else {
        result = await automationsApi.create(input!, request);
      }
      if (!sameAccount()) return;
      committed.current = true;
      const secrets: Secret[] = [];
      if (result.secret && result.trigger.inbound_url) {
        secrets.push({
          label: "Inbound URL",
          value: result.trigger.inbound_url,
        });
      }
      if (result.secret)
        secrets.push({ label: "Inbound secret", value: result.secret });
      if (result.delivery_signing_secret) {
        secrets.push({
          label: "Delivery signing secret",
          value: result.delivery_signing_secret,
        });
      }
      if (secrets.length) setSaved({ row: result.trigger, secrets });
      else
        sheet.close(() => {
          if (sameAccount()) onSaved(result.trigger);
        });
    } catch (cause) {
      if (!sameAccount()) return;
      if (!openedRow && createDispatched && !isConfirmedCreateRefusal(cause)) {
        committed.current = true;
        setCreateUncertain(true);
        return;
      }
      if (cause instanceof AutomationEditorValidationError) {
        setError({ message: cause.message, field: cause.field });
        if (["start", "end", "maxRuns", "graceSeconds"].includes(cause.field))
          setAdvanced(true);
      } else {
        setError({
          message:
            cause instanceof Error && cause.name !== "ZodError"
              ? cause.message
              : "Could not save automation",
        });
      }
    } finally {
      saveFlight.current = null;
      if (mounted.current) setBusy(false);
    }
  }

  const title = t(openedRow ? "Edit automation" : "Create automation");
  function copySecret(value: string, label: string) {
    if (!sameAccount() || AppState.currentState !== "active") return;
    void Clipboard.setStringAsync(value)
      .then((success) => {
        if (success && sameAccount()) setCopied(label);
      })
      .catch(() => {
        if (sameAccount()) setError({ message: "Clipboard unavailable" });
      });
  }

  return (
    <Modal
      {...sheet.modalProps}
      presentationStyle="fullScreen"
      onRequestClose={dismiss}
    >
      <SafeAreaProvider>
        <SafeAreaView style={[styles.fill, { backgroundColor: colors.bg }]}>
          <KeyboardAvoidingView
            behavior={Platform.OS === "ios" ? "padding" : undefined}
            style={styles.fill}
          >
            <View style={styles.header}>
              <Label accessibilityRole="header" style={typeScale.h2}>
                {saved ? t("Webhook credentials") : title}
              </Label>
            </View>
            <ScrollView
              keyboardDismissMode="on-drag"
              keyboardShouldPersistTaps="handled"
              contentContainerStyle={styles.content}
            >
              {saved ? (
                <AutomationEditorCredentials
                  saved={saved}
                  revealed={revealed}
                  copied={copied}
                  error={error}
                  onReveal={setRevealed}
                  onCopy={copySecret}
                />
              ) : (
                <AutomationEditorFields
                  draft={draft}
                  change={change}
                  error={error}
                  busy={busy || createUncertain}
                  openedRow={openedRow}
                  prefill={prefill}
                  advanced={advanced}
                  setAdvanced={setAdvanced}
                  defaultTimezone={defaultTimezone}
                  preview={preview}
                  targetOptions={targetOptions}
                  channelOptions={channelOptions}
                  chats={chats}
                />
              )}
            </ScrollView>
            <View
              style={[
                styles.footer,
                { borderColor: colors.borderSoft, backgroundColor: colors.bg },
              ]}
            >
              {createUncertain ? (
                <>
                  <Notice message={t(UNCERTAIN_AUTOMATION_CREATE)} />
                  <ActionButton
                    label={t("Review automations")}
                    onPress={dismiss}
                  />
                </>
              ) : saved ? (
                <ActionButton label={t("Done")} onPress={dismiss} />
              ) : (
                <>
                  {revisionChanged && (
                    <Notice
                      tone="error"
                      message={t(
                        "This automation changed. Reopen it before saving.",
                      )}
                    />
                  )}
                  {error && <Notice tone="error" message={t(error.message)} />}
                  <View style={styles.actions}>
                    <ActionButton
                      variant="secondary"
                      label={t("Cancel")}
                      onPress={dismiss}
                      disabled={busy}
                    />
                    <ActionButton
                      label={t(
                        openedRow ? "Save changes" : "Create automation",
                      )}
                      onPress={() => {
                        void save();
                      }}
                      disabled={revisionChanged || (!!openedRow && !dirty)}
                      loading={busy}
                    />
                  </View>
                </>
              )}
            </View>
          </KeyboardAvoidingView>
        </SafeAreaView>
      </SafeAreaProvider>
    </Modal>
  );
}

const styles = StyleSheet.create({
  fill: { flex: 1 },
  header: {
    paddingHorizontal: spacing.xxl,
    paddingVertical: spacing.lg,
  },
  content: {
    paddingHorizontal: spacing.xxl,
    paddingBottom: spacing.xxl,
    gap: spacing.lg,
  },
  footer: {
    borderTopWidth: StyleSheet.hairlineWidth,
    paddingHorizontal: spacing.xxl,
    paddingVertical: spacing.md,
    gap: spacing.sm,
  },
  actions: {
    flexDirection: "row",
    flexWrap: "wrap",
    justifyContent: "flex-end",
    gap: spacing.sm,
  },
});
