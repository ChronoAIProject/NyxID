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
  type TextInputProps,
} from "react-native";
import * as Clipboard from "expo-clipboard";
import { useQuery } from "@tanstack/react-query";
import { SafeAreaProvider, SafeAreaView } from "react-native-safe-area-context";
import {
  ActionButton,
  Field,
  Label,
  Notice,
  Section,
} from "../../components/workspace/WorkspaceUI";
import { WorkspaceSelectionField } from "../../components/workspace/WorkspaceSelectionField";
import { useNativeSheetDismiss } from "../../components/workspace/useNativeSheetDismiss";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { automationsApi } from "../../lib/api/automationsApi";
import { getAuthAccountId } from "../../lib/auth/authAccount";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { useTheme } from "../../theme/ThemeContext";
import { spacing, typeScale } from "../../theme/designTokens";
import type { Automation, AutomationSchedule } from "./automationContracts";
import {
  automationEditorDraft,
  automationEditorSchedule,
  AutomationEditorValidationError,
  createAutomationFromDraft,
  updateAutomationFromDraft,
  type AutomationEditorDraft,
  type AutomationEditorField,
  type AutomationPrefill,
} from "./automationEditorDraft";
import { formatAutomationTime } from "./automationTime";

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
};

function useSchedulePreview(
  draft: AutomationEditorDraft,
  accountId: string | null,
) {
  const serialized = (() => {
    if (draft.source !== "schedule") return "";
    try {
      return JSON.stringify(automationEditorSchedule(draft));
    } catch {
      return "";
    }
  })();
  const [queryInput, setQueryInput] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setQueryInput(serialized), 350);
    return () => clearTimeout(timer);
  }, [serialized]);
  const enabled = !!serialized && queryInput === serialized;
  return useQuery({
    queryKey: [
      "workspace",
      "automation-schedule-preview",
      accountId,
      serialized,
    ],
    enabled: enabled && !!accountId,
    retry: false,
    queryFn: ({ signal }) =>
      automationsApi.preview(JSON.parse(serialized) as AutomationSchedule, {
        signal,
        expectedAccountId: accountId ?? undefined,
      }),
    gcTime: 0,
  });
}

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
}: EditorProps) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const sheet = useNativeSheetDismiss(onDismiss);
  const [openedRow] = useState(row);
  const [initial] = useState(() =>
    automationEditorDraft(defaultTimezone, row, prefill, agentId),
  );
  const [draft, setDraft] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [advanced, setAdvanced] = useState(false);
  const [error, setError] = useState<{
    message: string;
    field?: AutomationEditorField;
  }>();
  const [saved, setSaved] = useState<{ row: Automation; secrets: Secret[] }>();
  const [revealed, setRevealed] = useState<string>();
  const [copied, setCopied] = useState<string>();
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

  const preview = useSchedulePreview(draft, scope.accountId);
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
    setDraft((previous) => ({ ...previous, [field]: value }));
    setError(undefined);
  }

  function dismiss() {
    if (saveFlight.current) return;
    Keyboard.dismiss();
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

  const fieldError = (name: AutomationEditorField) =>
    error?.field === name ? (
      <Notice tone="error" message={t(error.message)} />
    ) : null;
  function input(
    name: AutomationEditorField,
    label: string,
    props: TextInputProps = {},
  ) {
    return (
      <View key={name} style={styles.field}>
        <Field
          label={t(label)}
          value={draft[name]}
          onChangeText={(value) =>
            change(name, value as AutomationEditorDraft[typeof name])
          }
          editable={!busy}
          autoCorrect={false}
          {...props}
        />
        {fieldError(name)}
      </View>
    );
  }
  function select<K extends AutomationEditorField>(
    name: K,
    label: string,
    options: readonly (readonly [AutomationEditorDraft[K], string])[],
    disabled = false,
  ) {
    return (
      <View key={name} style={styles.field}>
        <WorkspaceSelectionField
          label={t(label)}
          options={options.map(([value, label]) => ({
            value,
            label: t(label),
          }))}
          value={[draft[name]]}
          disabled={busy || disabled}
          onChange={([value]) => {
            const selected = options.find(([option]) => option === value);
            if (selected) change(name, selected[0]);
          }}
        />
        {fieldError(name)}
      </View>
    );
  }
  function dateTime(name: "at" | "anchor" | "start" | "end", label: string) {
    return input(name, label, {
      placeholder: "2026-12-08T09:00:00+08:00",
      spellCheck: false,
    });
  }

  const title = t(openedRow ? "Edit automation" : "Create automation");
  const displayTimezone =
    draft.kind === "cron" && preview.isSuccess
      ? draft.timezone.trim()
      : defaultTimezone;
  const channelTitle = t("Chat (posting must be allowed)");
  const securityWarning =
    draft.source === "webhook" && draft.delivery === "assistant"
      ? draft.thread === "home"
        ? "Webhook content in your home thread can influence future actions. Use this only for sources you trust."
        : draft.confirmation === "destructive"
          ? "Webhook content can request changes without confirmation. Use this only for sources you trust."
          : undefined
      : undefined;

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
                <Section
                  footer={t(
                    "Copy these values now. Secrets are shown only once.",
                  )}
                >
                  {saved.secrets.map(({ label, value }) => (
                    <View key={label} style={styles.field}>
                      <Label>{t(label)}</Label>
                      {revealed === label ? (
                        <Label selectable mono>
                          {value}
                        </Label>
                      ) : null}
                      <View style={styles.actions}>
                        <ActionButton
                          compact
                          variant="secondary"
                          label={t(revealed === label ? "Hide" : "Reveal")}
                          onPress={() =>
                            setRevealed(revealed === label ? undefined : label)
                          }
                        />
                        <ActionButton
                          compact
                          variant="secondary"
                          label={t(copied === label ? "Copied" : "Copy")}
                          onPress={() => {
                            if (
                              !sameAccount() ||
                              AppState.currentState !== "active"
                            )
                              return;
                            void Clipboard.setStringAsync(value)
                              .then((success) => {
                                if (success && sameAccount()) setCopied(label);
                              })
                              .catch(() => {
                                if (sameAccount())
                                  setError({
                                    message: "Clipboard unavailable",
                                  });
                              });
                          }}
                        />
                      </View>
                    </View>
                  ))}
                  {error && <Notice tone="error" message={t(error.message)} />}
                </Section>
              ) : (
                <>
                  <Section>
                    {input("label", "Name", { maxLength: 128 })}
                    {!openedRow &&
                      select(
                        "source",
                        "Source",
                        [
                          ["schedule", "Schedule"],
                          ["webhook", "Webhook"],
                        ],
                        !!prefill,
                      )}
                  </Section>
                  {draft.source === "schedule" ? (
                    <Section title={t("Schedule")}>
                      {select("kind", "Schedule type", [
                        ["cron", "Calendar"],
                        ["every", "Every"],
                        ["at", "Once"],
                      ])}
                      {draft.kind === "cron" ? (
                        input("expression", "Cron expression", {
                          placeholder: "0 8 * * 1-5",
                        })
                      ) : draft.kind === "every" ? (
                        <>
                          {input("amount", "Interval amount", {
                            keyboardType: "number-pad",
                          })}
                          {select("unit", "Interval unit", [
                            ["minutes", "Minutes"],
                            ["hours", "Hours"],
                            ["days", "Days"],
                          ])}
                          {dateTime("anchor", "Anchor")}
                        </>
                      ) : (
                        dateTime("at", "Run at")
                      )}
                      {draft.kind === "cron" &&
                        input("timezone", "IANA timezone", {
                          placeholder: "Asia/Shanghai",
                          autoCorrect: false,
                        })}
                      {(draft.kind !== "cron" || advanced) && (
                        <Label muted>
                          {t(
                            "Enter times with a timezone offset, such as +08:00 or Z.",
                          )}
                        </Label>
                      )}
                      <ActionButton
                        compact
                        variant="secondary"
                        label={t("Start, end and run limits")}
                        onPress={() => setAdvanced((value) => !value)}
                        disabled={busy}
                      />
                      {advanced && (
                        <>
                          {dateTime("start", "Start")}
                          {dateTime("end", "End")}
                          {input("maxRuns", "Maximum occurrences", {
                            keyboardType: "number-pad",
                          })}
                          {input(
                            "graceSeconds",
                            "Grace window in seconds (optional)",
                            { keyboardType: "number-pad" },
                          )}
                        </>
                      )}
                      {preview.isFetching ? (
                        <Label muted>{t("Calculating next runs")}</Label>
                      ) : preview.data?.next_runs.length ? (
                        <View style={styles.field}>
                          <Label>{t("Next runs")}</Label>
                          {preview.data.next_runs.map((value) => (
                            <Label key={value} muted>
                              {formatAutomationTime(value, displayTimezone)}
                            </Label>
                          ))}
                        </View>
                      ) : preview.error ? (
                        <Notice
                          tone="error"
                          message={t("Check the schedule times and limits")}
                        />
                      ) : null}
                    </Section>
                  ) : !openedRow ? (
                    <Section title={t("Webhook")}>
                      {select("verification", "Inbound verification", [
                        ["bearer", "Bearer token"],
                        ["query", "Query token"],
                        ["hmac", "HMAC-SHA256"],
                      ])}
                      {draft.verification === "hmac" &&
                        input("signatureHeader", "Signature header")}
                    </Section>
                  ) : null}
                  <Section title={t("Delivery")}>
                    {select("delivery", "Delivery type", [
                      ["assistant", "NyxBot / specialist"],
                      ["notification", "Notification reminder"],
                      ["webhook", "Webhook"],
                      ["agent", "Device agent"],
                    ])}
                    {draft.delivery === "assistant" ? (
                      <>
                        <View style={styles.field}>
                          <WorkspaceSelectionField
                            label={t("Target agent")}
                            value={draft.agentId ? [draft.agentId] : []}
                            onChange={([id]) => {
                              if (id) change("agentId", id);
                            }}
                            options={targetOptions}
                            disabled={busy}
                          />
                          {fieldError("agentId")}
                        </View>
                        {input("instruction", "Instruction", {
                          multiline: true,
                          autoCorrect: true,
                        })}
                        {select("thread", "Thread", [
                          ["default", "Default"],
                          ["home", "Home thread"],
                          ["dedicated", "One thread for this automation"],
                          ["new", "New thread each run"],
                        ])}
                        {draft.source === "webhook" &&
                          select("confirmation", "Confirm webhook actions", [
                            ["changes", "Every changing action (recommended)"],
                            ["destructive", "Only destructive actions"],
                          ])}
                        {select("destination", "Send result to", [
                          ["thread", "Web thread"],
                          ["chat", "Channel chat"],
                          ["notification", "Mobile push"],
                        ])}
                        {useChannel && (
                          <View style={styles.field}>
                            <WorkspaceSelectionField
                              label={channelTitle}
                              value={draft.chat ? [draft.chat] : []}
                              onChange={([id]) => {
                                if (id) change("chat", id);
                              }}
                              options={channelOptions}
                              disabled={busy || chats.isPending}
                            />
                            {chats.isError && (
                              <ActionButton
                                label={t("Retry")}
                                variant="secondary"
                                onPress={() => {
                                  void chats.refetch();
                                }}
                              />
                            )}
                            {fieldError("chat")}
                          </View>
                        )}
                        {securityWarning && (
                          <Notice message={t(securityWarning)} />
                        )}
                      </>
                    ) : draft.delivery === "webhook" ? (
                      input("webhookUrl", "Delivery HTTPS URL", {
                        keyboardType: "url",
                      })
                    ) : draft.delivery === "agent" ? (
                      input("conversation", "Device conversation ID", {
                        spellCheck: false,
                      })
                    ) : null}
                  </Section>
                  <Section>
                    {select("overlap", "If the previous run is still active", [
                      ["skip", "Skip"],
                      ["queue", "Queue one"],
                    ])}
                  </Section>
                </>
              )}
            </ScrollView>
            <View
              style={[
                styles.footer,
                { borderColor: colors.borderSoft, backgroundColor: colors.bg },
              ]}
            >
              {saved ? (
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
  field: { gap: spacing.sm },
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
