import { useEffect, useRef, useState } from "react";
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

export function OrganizationAgentsSection({ section }: { readonly section?: string }) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const query = useNyxBotOrgLimits(enabled);
  const container = useRef<HTMLDivElement>(null);
  const focused = useRef(false);
  const visible = enabled && Boolean(query.data?.organizations.length);
  useEffect(() => {
    if (section !== "tasks/organizations") {
      focused.current = false;
      return;
    }
    if (!visible || focused.current) return;
    const heading = container.current?.querySelector("h3");
    if (!heading) return;
    // Cached data can render before the dialog's initial autofocus finishes.
    const frame = requestAnimationFrame(() => {
      focused.current = true;
      heading.tabIndex = -1;
      heading.classList.add("outline-none");
      heading.scrollIntoView?.({ block: "start" });
      heading.focus({ preventScroll: true });
    });
    return () => cancelAnimationFrame(frame);
  }, [section, visible]);
  if (!enabled) return null;
  if (query.isPending) return (
    <GroupedList title={translateUi("Organization agents")}>
      <GroupedRow role="status" title={translateUi("Loading organization limits...")} />
    </GroupedList>
  );
  if (query.error) return (
    <ErrorBanner
      message={translateUi("Could not load organization limits.")}
      onRetry={() => void query.refetch()}
    />
  );
  if (!query.data?.organizations.length) return null;
  return (
    <div ref={container}>
      <GroupedList
        title={translateUi("Organization agents")}
        footer={translateUi("Organization specialists follow their organization's limit. Turns and group hand-offs use the usual billing rules, so higher limits can spend credits faster.")}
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
          noValidate
          onSubmit={form.handleSubmit(save)}
          aria-label={translateUi("Specialist limit for {{name}}", { name: org.name })}
        >
          <FormField control={form.control} name="max_live_subagents" render={({ field }) => (
            <FormItem className="contents">
              <div className="min-w-0 flex-1">
                <FormLabel>{org.name}</FormLabel>
                <FormDescription>
                  {translateUi("Live specialists: {{live}} of {{limit}}", { live: org.live_specialists, limit: org.max_live_subagents })}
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
              </div>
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
              { key: "max_live_subagents", label: "Live specialists" },
            ])}
          />
        </form>
      </GroupedRow>
    </Form>
  );
}
