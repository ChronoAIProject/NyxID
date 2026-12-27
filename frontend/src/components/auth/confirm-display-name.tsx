import { zodResolver } from "@hookform/resolvers/zod";
import { AssistantButton } from "@/components/assistant/ui/button";
import { ASSISTANT_FIELD } from "@/components/assistant/grant-pills";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { useUpdateDisplayName } from "@/hooks/use-update-display-name";
import { LanguageSelect } from "@/components/ui/language-select";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { nyxBotGreeting } from "@/lib/assistant/welcome";
import { confirmDisplayNameSchema } from "@/schemas/auth";
import { useAuthStore } from "@/stores/auth-store";

interface ConfirmDisplayNameProps {
  readonly userId: string;
  readonly initialName: string;
  readonly onContinue: () => void;
}

export function ConfirmDisplayName({
  userId,
  initialName,
  onContinue,
}: ConfirmDisplayNameProps) {
  const { t } = useUiTranslation();
  const currentName = useAuthStore((state) => state.user?.display_name?.trim());
  const greeting = nyxBotGreeting(currentName);
  const updateName = useUpdateDisplayName(userId);
  const form = useAppForm({
    resolver: zodResolver(confirmDisplayNameSchema),
    defaultValues: { display_name: initialName },
  });
  const saving = form.formState.isSubmitting;

  const save = form.handleSubmit(async (values) => {
    try {
      await updateName.mutateAsync(values);
    } catch {
      form.setError("root", { type: "server" });
      return;
    }
    onContinue();
  });

  return (
    <div>
      <LanguageSelect className="mb-3 ml-auto" />
      <h1 className="type-assistant-dialog-title">{t("Choose your NyxID display name")}</h1>
      <p className="mt-2 type-assistant-intro text-muted-foreground [overflow-wrap:anywhere]">
        {currentName
          ? t("This step is optional. If you skip it, you’ll keep the name {{name}} and see “{{greeting}}”.", { name: currentName, greeting })
          : t("This step is optional. If you skip it, you’ll see “{{greeting}}”.", { greeting })}{" "}
        {t("You can change this later in Settings.")}
      </p>
      <Form {...form}>
        <form className="mt-[var(--signin-head,28px)] flex flex-col gap-[var(--signin-gap,16px)]" onSubmit={save}>
          <FormField
            control={form.control}
            name="display_name"
            render={({ field }) => (
              <FormItem>
                <FormLabel data-label-size="assistant" className="text-foreground">{t("Display name")}</FormLabel>
                <FormControl>
                  <input className={ASSISTANT_FIELD} {...field} autoComplete="nickname" readOnly={saving} />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
          {form.formState.errors.root && (
            <p role="alert" className="type-validation-error text-stop">
              {t("Failed to update profile")}
            </p>
          )}
          <div className="grid gap-2">
            <AssistantButton type="submit" className="w-full" isLoading={saving}>
              {t("Save and continue")}
            </AssistantButton>
            <AssistantButton
              variant="quiet"
              size="default"
              className="w-full"
              disabled={saving}
              onClick={onContinue}
            >
              {t("Skip")}
            </AssistantButton>
          </div>
        </form>
      </Form>
    </div>
  );
}
