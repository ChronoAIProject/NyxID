import { useEffect, useMemo, useState, type ReactNode } from "react";
import { z } from "zod";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  Form,
  FormControl,
  FormField,
  FormLabel,
  useAppForm,
  FormDescription as RowDescription,
} from "@/components/ui/form";
import { GroupedField as FormItem } from "@/components/ui/grouped-fields";
import { GroupedFormActions } from "@/components/ui/grouped-form";
import { ErrorBanner } from "@/components/shared/error-banner";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { Switch } from "@/components/ui/switch";
import { useNotificationsEnabled } from "@/hooks/use-assistant-notifications";
import { useNyxBotSettings, useUpdateNyxBotSettings } from "@/hooks/use-nyxbot-agents";
import { describeChanges } from "@/lib/grouped-form-changes";
import { NOTIFICATION_PUSH_ROWS } from "@/lib/assistant/notification-presentation";
import {
  DEFAULT_NOTIFICATION_PUSH,
  notificationPushFormSchema,
  type NotificationPushPreferences,
} from "@/schemas/assistant-notifications";

const preferencesSchema = notificationPushFormSchema.extend({ workspace_ask_chat: z.boolean() });
type Preferences = z.infer<typeof preferencesSchema>;

const onOff = (value: unknown) => (value ? translateUi("On") : translateUi("Off"));

function errorMessage(error: unknown): string {
  return error instanceof Error && error.message
    ? translateUi(error.message)
    : translateUi("Could not save notification preferences. Try again.");
}

/** NyxBot settings › Notifications: which kinds also reach the phone as push. */
export function NotificationPreferences() {
  useUiTranslation();
  const enabled = useNotificationsEnabled();
  const settings = useNyxBotSettings(enabled);
  const workspaces = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  if (!enabled) return null;
  const loadError = settings.error ? <ErrorBanner
    message={translateUi("Could not load settings. {{value1}}", { value1: settings.error.message })}
    onRetry={() => void settings.refetch()}
  /> : undefined;
  return settings.data ? (
    <NotificationPreferencesForm loadError={loadError}
      push={settings.data.notifications?.push ?? DEFAULT_NOTIFICATION_PUSH}
      chat={workspaces && guild ? settings.data.workspace_ask_chat : undefined}
    />
  ) : <GroupedList footer={loadError}>
    {settings.isPending && <GroupedRow role="status" title={translateUi("Loading settings...")} />}
  </GroupedList>;
}

function NotificationPreferencesForm({
  push,
  chat,
  loadError,
}: {
  readonly loadError?: ReactNode;
  readonly push: NotificationPushPreferences;
  readonly chat?: boolean;
}) {
  useUiTranslation();
  const update = useUpdateNyxBotSettings();
  const defaults = useMemo(() => ({ ...push, workspace_ask_chat: chat ?? true }), [push, chat]);
  const form = useAppForm<Preferences>({
    resolver: zodResolver(preferencesSchema),
    defaultValues: defaults,
  });
  const [error, setError] = useState<string>();
  const { reset } = form;
  useEffect(() => { reset(defaults, { keepDirtyValues: true }); }, [defaults, reset]);

  async function save({ workspace_ask_chat, ...values }: Preferences) {
    setError(undefined);
    try {
      const pushChanged = NOTIFICATION_PUSH_ROWS.some(({ name }) => values[name] !== push[name]);
      const saved = await update.mutateAsync({
        ...(pushChanged ? { notifications: { push: values } } : {}),
        ...(chat !== undefined && chat !== workspace_ask_chat ? { workspace_ask_chat } : {}),
      });
      form.reset({ ...(saved.notifications?.push ?? values), workspace_ask_chat: saved.workspace_ask_chat ?? workspace_ask_chat });
    } catch (cause) {
      setError(errorMessage(cause));
    }
  }

  return (
    <Form {...form}>
      <form
        aria-label={translateUi("Notification preferences")}
        noValidate
        onSubmit={form.handleSubmit(save)}
        className="space-y-6"
      >
        <GroupedList
          footer={
            <>
              <p>
                {translateUi("Every kind appears in the Notifications bell. Push reaches the NyxID app on your phone; it is off until you turn a kind on here.")}
              </p>
              <p>
                {translateUi("Chat delivery of an automation's result is chosen per automation, not here.")}
              </p>
              {loadError}
              {error ? (
                <p role="alert" className="text-destructive">
                  {error}
                </p>
              ) : null}
            </>
          }
        >
          {NOTIFICATION_PUSH_ROWS.map(({ name, label, description }) => (
            <FormField
              key={name}
              control={form.control}
              name={name}
              render={({ field }) => (
                <FormItem inline>
                  <div className="min-w-0 flex-1">
                    <FormLabel>{translateUi(label)}</FormLabel>
                    <RowDescription className="type-secondary text-text-tertiary">
                      {translateUi(description)}
                    </RowDescription>
                  </div>
                  <FormControl>
                    <Switch
                      aria-label={translateUi("Push for {{kind}}", { kind: translateUi(label).toLowerCase() })}
                      checked={field.value}
                      onCheckedChange={field.onChange}
                    />
                  </FormControl>
                </FormItem>
              )}
            />
          ))}
        </GroupedList>
        {chat !== undefined && (
          <GroupedList>
            <FormField
              control={form.control}
              name="workspace_ask_chat"
              render={({ field }) => (
                <FormItem inline>
                  <div className="min-w-0 flex-1">
                    <FormLabel>{translateUi("Workspace requests in chat")}</FormLabel>
                    <RowDescription className="type-secondary text-text-tertiary">
                      {translateUi("Send a private reminder when a workspace request has waited a minute. Each workspace sends at most one reminder every ten minutes.")}
                    </RowDescription>
                  </div>
                  <FormControl>
                    <Switch checked={field.value} onCheckedChange={field.onChange} />
                  </FormControl>
                </FormItem>
              )}
            />
          </GroupedList>
        )}
        <GroupedFormActions
          changes={() =>
            describeChanges(
              form.formState.defaultValues,
              form.getValues(),
              [
                ...NOTIFICATION_PUSH_ROWS.map((row) => ({
                  key: row.name,
                  label: translateUi("Push: {{kind}}", { kind: translateUi(row.label) }),
                  format: onOff,
                })),
                { key: "workspace_ask_chat", label: translateUi("Workspace requests in chat"), format: onOff },
              ],
            )
          }
          label={translateUi("Notification preferences")}
          dirty={form.formState.isDirty}
          pending={update.isPending}
          save={form.handleSubmit(save)}
          discard={() => {
            form.reset();
            setError(undefined);
          }}
          saveLabel={translateUi("Save notifications")}
        />
      </form>
    </Form>
  );
}
