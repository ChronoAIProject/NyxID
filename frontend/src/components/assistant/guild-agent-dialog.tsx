import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { ErrorBanner } from "@/components/shared/error-banner";
import { DialogHeader, DialogTitle, DialogDescription } from "@/components/ui/dialog";
import { Form, FormControl, FormField, FormItem, FormLabel, FormMessage, useAppForm } from "@/components/ui/form";
import { GroupedDialog, GroupedDialogContent } from "@/components/ui/grouped-dialog";
import { GroupedFormActions, GroupedFormScope, GroupedFormBar } from "@/components/ui/grouped-form";
import { GroupedList, GroupedRow, GroupedDisclosure, GroupedInput, GroupedSelectTrigger } from "@/components/ui/grouped-list";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { useFeature } from "@/hooks/use-feature-flag";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { assistantHttp, assistantJson } from "@/lib/assistant/assistant-http";
import { ApiError } from "@/lib/api-error";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { describeChanges, labelValue } from "@/lib/grouped-form-changes";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";

const tools = z.enum(["off", "read", "read_and_create"]);
const selection = z.object({
  enabled: z.boolean(),
  workspace_id: z.string().nullable(),
  tools,
  status: z.enum(["pending", "active", "disabled", "paused", "blocked", "retrying", "archiving", "archived"]),
});
const draft = z.object({ enabled: z.boolean(), workspace_id: z.string().trim(), tools })
  .refine((v) => !v.enabled || /^wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$/.test(v.workspace_id), {
    path: ["workspace_id"], message: "Enter a valid workspace ID.",
  });
type Draft = z.infer<typeof draft>;

export function GuildAgentDialog({ agent }: { readonly agent: AssistantAgent }) {
  useUiTranslation();
  const available = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const owner = useAuthStore((s) => s.user?.id);
  const [open, setOpen] = useState(false);
  const client = useQueryClient();
  const queryKey = ["guild-sharing", owner, agent.id];
  const endpoint = `/assistant/nyxagent/agents/${encodeURIComponent(agent.id)}/guild`;
  const query = useQuery({
    queryKey, enabled: available && !!owner && open, retry: false,
    queryFn: async () => selection.parse(await assistantJson(endpoint)),
  });
  const save = useMutation({
    mutationFn: (values: Draft) => assistantHttp(endpoint, values.enabled ? {
      method: "PUT",
      body: { workspace_id: values.workspace_id, ...(agent.kind === "specialist" ? { tools: values.tools } : {}) },
    } : { method: "DELETE" }),
    onSuccess: () => client.invalidateQueries({ queryKey }),
  });
  if (!available || !owner) return null;
  const title = translateUi("Workspace sharing");
  return <>
    <GroupedList title={translateUi("Workspaces")}>
      <GroupedDisclosure search={{ id: "guild-sharing", title, breadcrumb: translateUi("Overview") }}
        onClick={() => setOpen(true)}>{title}</GroupedDisclosure>
    </GroupedList>
    <GroupedDialog open={open} onOpenChange={setOpen}>
      <GroupedDialogContent className="max-h-[85vh] overflow-y-auto bg-background">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{translateUi("Only you and your agents can assign work to this agent. You pay for its runs. The workspace keeps work history after you stop sharing.")}</DialogDescription>
        </DialogHeader>
        <GroupedFormScope>
          {query.isPending && <p role="status">{translateUi("Loading sharing settings…")}</p>}
          {query.error && <ErrorBanner message={translateUi("Could not load workspace sharing settings. Try again.")} />}
          {query.data && !query.error && <GuildChoice
            key={JSON.stringify([query.data.enabled, query.data.workspace_id, query.data.tools])}
            agent={agent} choice={query.data} pending={save.isPending} submit={save.mutateAsync} />}
          {save.error && <ErrorBanner message={
            save.error instanceof ApiError && save.error.status === 400
              ? translateUi("Check the workspace ID and your membership before sharing.")
              : save.error instanceof ApiError && save.error.status === 409
                ? translateUi("Could not confirm workspace sharing. Reopen the settings to check the current status.")
                : translateUi("Could not save workspace sharing settings. Try again.")
          } />}
          <GroupedFormBar dialog />
        </GroupedFormScope>
      </GroupedDialogContent>
    </GroupedDialog>
  </>;
}

function GuildChoice({ agent, choice, pending, submit }: {
  readonly agent: AssistantAgent;
  readonly choice: z.infer<typeof selection>;
  readonly pending: boolean;
  readonly submit: (values: Draft) => Promise<Response>;
}) {
  useUiTranslation();
  const form = useAppForm<Draft>({
    mode: "onChange", resolver: zodResolver(draft),
    defaultValues: { enabled: choice.enabled, workspace_id: choice.workspace_id ?? "", tools: choice.tools },
  });
  const active = form.watch("enabled");
  const saving = form.handleSubmit(async (values) => {
    try { await submit(values); } catch { /* Keep the draft and show the mutation error. */ }
  });
  const statuses = {
    archived: translateUi("Sharing is off."),
    archiving: translateUi("Sharing is off. The workspace is archiving the agent."),
    active: translateUi("Shared with the workspace."),
    disabled: translateUi("This agent is disabled in the workspace."),
    paused: translateUi("Workspace sharing is paused."),
    blocked: translateUi("The workspace or membership is unavailable."),
    pending: translateUi("Updating workspace sharing…"),
    retrying: translateUi("The workspace hasn’t confirmed the change. NyxID will retry."),
  };
  const labels = {
    off: translateUi("Receive work only"),
    read: translateUi("Read work and agents"),
    read_and_create: translateUi("Read and create work"),
  };
  return <Form {...form}>
    <form className="space-y-3" onSubmit={saving} noValidate>
      <GroupedList footer={<span role="status">{statuses[choice.status]}</span>}>
        <GroupedRow asChild>
          <Label className="flex items-center justify-between gap-3">
            {translateUi("Share with a workspace")}
            <Switch checked={active} disabled={pending || (!choice.enabled && !!choice.workspace_id)}
              onCheckedChange={(value) => form.setValue("enabled", value, { shouldDirty: true, shouldValidate: true })} />
          </Label>
        </GroupedRow>
        {active && <FormField control={form.control} name="workspace_id" render={({ field, fieldState }) => (
          <GroupedRow asChild className="grouped-field">
            <FormItem>
              <FormLabel>{translateUi("Workspace ID")}</FormLabel>
              <FormControl><GroupedInput autoComplete="off" readOnly={choice.enabled} {...field} /></FormControl>
              {fieldState.error && <FormMessage role="alert">{translateUi("Enter a valid workspace ID.")}</FormMessage>}
            </FormItem>
          </GroupedRow>
        )} />}
        {active && agent.kind === "specialist" && <GroupedRow>
          <span className="flex-1">{translateUi("Workspace tools")}</span>
          <Select value={form.watch("tools")} onValueChange={(value) => form.setValue("tools", tools.parse(value), { shouldDirty: true })}>
            <GroupedSelectTrigger aria-label={translateUi("Workspace tools")}><SelectValue /></GroupedSelectTrigger>
            <SelectContent>{tools.options.map((value) => <SelectItem key={value} value={value}>{labels[value]}</SelectItem>)}</SelectContent>
          </Select>
        </GroupedRow>}
      </GroupedList>
      {active && <div className="space-y-3 type-secondary text-text-secondary">
        <p>{translateUi("Workspace members can see {{name}}, its agent ID, your membership and the description “Personal NyxID agent”. Name changes sync to the workspace. A private memory reference gives no access to your chats or notes.", { name: agent.name })}</p>
        <p>{translateUi("Sharing NyxBot, or giving a shared specialist read and create access, lets it create child work without a card only for an agent you own, under the item it currently holds, within depth, count and budget limits. Ask every time still requires a card. A workspace run that needs a card fails and shows you why. All other changes keep their confirmation rules.")}</p>
      </div>}
      <GroupedFormActions label={translateUi("Workspace sharing")} dirty={form.formState.isDirty}
        pending={pending} disabled={!form.formState.isValid} save={saving} discard={() => form.reset()}
        changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [
          { key: "enabled", label: translateUi("Share with a workspace") },
          { key: "workspace_id", label: translateUi("Workspace ID") },
          { key: "tools", label: translateUi("Workspace tools"), format: labelValue(labels, labels.off) },
        ])} />
    </form>
  </Form>;
}
