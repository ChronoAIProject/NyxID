import type { Dispatch, SetStateAction } from "react";
import { StyleSheet, View, type TextInputProps } from "react-native";
import {
  ActionButton,
  Field,
  Label,
  Notice,
  Section,
} from "../../components/workspace/WorkspaceUI";
import {
  WorkspaceSelectionField,
  type WorkspaceSelectionOption,
} from "../../components/workspace/WorkspaceSelectionField";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { spacing } from "../../theme/designTokens";
import type { Automation } from "./automationContracts";
import type {
  AutomationEditorDraft,
  AutomationEditorField,
  AutomationPrefill,
} from "./automationEditorDraft";
import type { useAutomationSchedulePreview } from "./useAutomationSchedulePreview";
import { formatAutomationTime } from "./automationTime";

type Props = {
  draft: AutomationEditorDraft;
  change: <K extends AutomationEditorField>(
    field: K,
    value: AutomationEditorDraft[K],
  ) => void;
  error?: { message: string; field?: AutomationEditorField };
  busy: boolean;
  openedRow?: Automation;
  prefill?: AutomationPrefill;
  advanced: boolean;
  setAdvanced: Dispatch<SetStateAction<boolean>>;
  defaultTimezone: string;
  preview: ReturnType<typeof useAutomationSchedulePreview>;
  targetOptions: WorkspaceSelectionOption[];
  channelOptions: WorkspaceSelectionOption[];
  chats: {
    isPending: boolean;
    isError: boolean;
    refetch: () => Promise<unknown>;
  };
};

export function AutomationEditorFields({
  draft,
  change,
  error,
  busy,
  openedRow,
  prefill,
  advanced,
  setAdvanced,
  defaultTimezone,
  preview,
  targetOptions,
  channelOptions,
  chats,
}: Props) {
  const { t } = useAppLanguage();
  const useChannel =
    draft.delivery === "assistant" && draft.destination === "chat";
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

  const displayTimezone =
    draft.kind === "cron" && preview.isSuccess
      ? draft.timezone.trim()
      : defaultTimezone;
  const channelTitle = t("Chat (posting must be allowed)");

  return (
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
              {t("Enter times with a timezone offset, such as +08:00 or Z.")}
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
              {input("graceSeconds", "Grace window in seconds (optional)", {
                keyboardType: "number-pad",
              })}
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
            {draft.source === "webhook" && draft.thread === "home" && (
              <Notice
                message={t(
                  "Webhook content in your home thread can influence future actions. Use this only for sources you trust.",
                )}
              />
            )}
            {draft.source === "webhook" &&
              draft.confirmation === "destructive" && (
                <Notice
                  message={t(
                    "Webhook content can request changes without confirmation. Use this only for sources you trust.",
                  )}
                />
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
  );
}

const styles = StyleSheet.create({ field: { gap: spacing.sm } });
