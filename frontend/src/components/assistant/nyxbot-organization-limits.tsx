import { useEffect, useState } from "react";
import { Pencil } from "lucide-react";
import { zodResolver } from "@hookform/resolvers/zod";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useNyxBotOrgLimits, useUpdateNyxBotOrgLimit } from "@/hooks/use-nyxbot-agents";
import { nyxBotOrgLimitFormSchema, type NyxBotOrgLimit } from "@/schemas/assistant-nyxagent";
import { GroupedList, GroupedRow, GroupedInput } from "@/components/ui/grouped-list";
import { GroupedMessage } from "@/components/ui/grouped-fields";
import {
  Form, FormControl, FormField, FormItem, FormLabel, useAppForm, FormDescription,
} from "@/components/ui/form";
import { GroupedFormActions } from "@/components/ui/grouped-form";
import { describeChanges } from "@/lib/grouped-form-changes";
import { ErrorBanner } from "@/components/shared/error-banner";
import { FieldHelp, Label } from "@/components/ui/label";
import { Button } from "@/components/ui/button";

export function OrganizationAgentsSection({ detail = false }: { readonly detail?: boolean }) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const query = useNyxBotOrgLimits(enabled);
  if (!enabled) return null;
  if (query.isPending) return (
    <GroupedList title={detail ? undefined : translateUi("Organization agents")}>
      <GroupedRow role="status" title={translateUi("Loading organization limits...")} />
    </GroupedList>
  );
  if (query.error) return (
    <ErrorBanner
      message={translateUi("Could not load organization limits.")}
      onRetry={() => void query.refetch()}
    />
  );
  if (!query.data?.organizations.length) return detail ? (
    <GroupedList><GroupedRow role="status" title={translateUi("No organizations available")} /></GroupedList>
  ) : null;
  return (
    <div>
      <GroupedList
        title={detail ? undefined : translateUi("Organization agents")}
        footer={<>
          <p>{translateUi("Platform maximum: {{limit}} live specialists per organization.", { limit: query.data.max_live_subagents_limit })}</p>
          <p>{translateUi("Organization specialists follow their organization's limit. Turns and group hand-offs use the usual billing rules, so higher limits can spend credits faster.")}</p>
        </>}
      >
        {query.data.organizations.map((org) => org.can_edit ? (
          <OrganizationLimitForm key={org.org_id} org={org} ceiling={query.data.max_live_subagents_limit} />
        ) : (
          <GroupedRow key={org.org_id}>
            <div className="min-w-0 flex-1">
              <Label asChild><p>{org.name}</p></Label>
              <FieldHelp as="p">
                {translateUi("Live specialists: {{live}} of {{limit}}", { live: org.live_specialists, limit: org.max_live_subagents })}
              </FieldHelp>
              <FieldHelp as="p">{translateUi("Only organization admins can change this.")}</FieldHelp>
            </div>
            <span className="min-h-input w-20 py-1 text-right type-input">{org.max_live_subagents}</span>
          </GroupedRow>
        ))}
      </GroupedList>
    </div>
  );
}

function OrganizationLimitForm({ org, ceiling }: { readonly org: NyxBotOrgLimit; readonly ceiling: number }) {
  const update = useUpdateNyxBotOrgLimit();
  const [error, setError] = useState<string>();
  const form = useAppForm<{ max_live_subagents: number }>({
    resolver: zodResolver(nyxBotOrgLimitFormSchema(ceiling)),
    defaultValues: { max_live_subagents: org.max_live_subagents },
  });
  const value = form.watch("max_live_subagents");
  const { reset } = form;
  const dirty = form.formState.isDirty;
  useEffect(() => {
    if (!dirty) reset({ max_live_subagents: org.max_live_subagents });
  }, [dirty, org.max_live_subagents, reset]);
  async function save(values: { max_live_subagents: number }) {
    setError(undefined);
    try {
      const saved = await update.mutateAsync({ orgId: org.org_id, ...values });
      form.reset({ max_live_subagents: saved.max_live_subagents });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : translateUi("Could not save settings. Try again."));
    }
  }
  return (
    <Form {...form}>
      <GroupedRow asChild>
        <form
          className="block space-y-2"
          noValidate
          onSubmit={form.handleSubmit(save)}
          aria-label={translateUi("Specialist limit for {{name}}", { name: org.name })}
        >
          <FormField control={form.control} name="max_live_subagents" render={({ field }) => (
            <FormItem className="space-y-2">
              <div>
                <Label asChild><p>{org.name}</p></Label>
                <FieldHelp as="p">
                  {translateUi("Live specialists: {{live}} of {{limit}}", { live: org.live_specialists, limit: org.max_live_subagents })}
                </FieldHelp>
              </div>
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <FormLabel className="min-w-0 flex-1 basis-40">
                  <span className="sr-only">{org.name}: </span>
                  {translateUi("Maximum live specialists")}
                </FormLabel>
                <div className="ml-auto flex items-center gap-1">
                  <FormControl>
                    <GroupedInput
                      className="w-20 text-right"
                      type="number"
                      inputMode="numeric"
                      min={0}
                      max={ceiling}
                      step={1}
                      {...field}
                      value={Number.isNaN(field.value) ? "" : field.value}
                      onChange={(event) => field.onChange(event.target.valueAsNumber)}
                    />
                  </FormControl>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    aria-label={translateUi("Edit specialist limit for {{name}}", { name: org.name })}
                    onClick={() => form.setFocus("max_live_subagents")}
                  >
                    <Pencil aria-hidden="true" />{translateUi("Edit")}
                  </Button>
                </div>
              </div>
              <FormDescription>
                {translateUi("Enter a limit from 0 to {{limit}}, then save your changes.", { limit: ceiling })}
              </FormDescription>
              {Number.isFinite(value) && (value === 0 || value < org.live_specialists) && (
                <p role="status" className="type-secondary text-warning">
                  {value === 0
                    ? org.live_specialists > 0
                      ? translateUi("0 stops new specialists. Existing ones are kept.")
                      : translateUi("0 stops new specialists.")
                    : translateUi("Lower than the number already live ({{live}}). Existing specialists are kept; new ones can be created only after enough are destroyed.", { live: org.live_specialists })}
                </p>
              )}
              <GroupedMessage />
              {error && <p role="alert" className="type-secondary text-destructive">{translateUi(error)}</p>}
            </FormItem>
          )} />
          <GroupedFormActions
            label={org.name}
            dirty={form.formState.isDirty}
            pending={update.isPending}
            save={form.handleSubmit(save)}
            discard={() => { form.reset(); setError(undefined); }}
            changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [
              { key: "max_live_subagents", label: translateUi("Maximum live specialists") },
            ])}
          />
        </form>
      </GroupedRow>
    </Form>
  );
}
