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
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useWorkspaceRead, guard, type Session } from "@/hooks/use-assistant-workspaces";
import { directory, type Membership } from "@/schemas/assistant_workspaces";
import { NativeSelect } from "@/components/ui/native-select";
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

type Target = { id: string; name: string; close: () => void };

export function GuildAgentDialog({ agent, target }: { readonly agent: AssistantAgent; readonly target?: Target }) {
  useUiTranslation();
  const available = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const owner = useAuthStore((s) => s.user?.id);
  const picker = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const [open, setOpen] = useState(!!target);
  const revision = getAssistantIdentityRevision();
  const client = useQueryClient();
  const queryKey = ["guild-sharing", owner, revision, agent.id];
  const endpoint = `/assistant/nyxagent/agents/${encodeURIComponent(agent.id)}/guild`;
  const query = useQuery({
    queryKey, enabled: available && !!owner && open, retry: false,
    queryFn: async () => selection.parse(await assistantJson(endpoint)),
  });
  const save = useMutation({
    mutationFn: async (values: Draft) => {
      const authorityGuard = picker && owner ? guard({ user: owner, revision }) : undefined;
      if (picker && values.enabled && !query.data?.enabled && !target) {
        // Enter an open organization workspace as this person before the
        // registration worker verifies their membership independently.
        await assistantJson("/assistant/nyxagent/workspaces?view=workspace&workspace=" + encodeURIComponent(values.workspace_id),
          { authorityGuard, reportErrors: false });
      }
      return assistantHttp(endpoint, values.enabled ? {
        authorityGuard,
        method: "PUT",
        body: { workspace_id: values.workspace_id, ...(agent.kind === "specialist" ? { tools: values.tools } : {}) },
      } : { method: "DELETE", authorityGuard });
    },
    onSuccess: () => client.invalidateQueries({ queryKey }),
  });
  if (!available || !owner) return null;
  const title = translateUi("Workspace sharing");
  return <>
    {!target && <GroupedList title={translateUi("Workspaces")}>
      <GroupedDisclosure search={{ id: "guild-sharing", title, breadcrumb: translateUi("Overview") }}
        onClick={() => setOpen(true)}>{title}</GroupedDisclosure>
    </GroupedList>}
    <GroupedDialog open={open} onOpenChange={(next) => {
      if (save.isPending) return;
      setOpen(next);
      if (!next) target?.close();
    }}>
      <GroupedDialogContent className="max-h-[85vh] overflow-y-auto bg-background">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{translateUi("Only you and your agents can assign work to this agent. You pay for its runs. The workspace keeps work history after you stop sharing.")}</DialogDescription>
        </DialogHeader>
        <GroupedFormScope>
          {query.isPending && <p role="status">{translateUi("Loading sharing settings…")}</p>}
          {query.error && <ErrorBanner message={translateUi("Could not load workspace sharing settings. Try again.")} />}
          {query.data && !query.error && <ChoiceWithDirectory
            session={picker ? { user: owner, revision } : undefined} target={target}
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

type ChoiceProps = {
  readonly agent: AssistantAgent;
  readonly choice: z.infer<typeof selection>;
  readonly pending: boolean;
  readonly submit: (values: Draft) => Promise<Response>;
};

function ChoiceWithDirectory({ session, target, ...props }: ChoiceProps & { session?: Session; target?: Target }) {
  if (!session) return <GuildChoice {...props} />;
  if (target) return <GuildChoice {...props} places={[target]} fixed />;
  return <DirectoryChoice {...props} session={session} />;
}

function DirectoryChoice({ session, ...props }: ChoiceProps & { session: Session }) {
  const query = useWorkspaceRead({ ...session, view: "mine" }, directory);
  return <>
    {query.isPending && <p role="status">{translateUi("Loading…")}</p>}
    {query.isError && <ErrorBanner message={translateUi("Workspaces cannot be reached right now")} />}
    <GuildChoice {...props} places={query.data?.workspaces.filter((p) => p.state === "active" && p.role !== "viewer")
      .map((p) => ({ id: p.id, name: placeLabel(p, query.data.organizations) })) ?? []} />
  </>;
}

function placeLabel(place: Membership, names: Record<string,string>) {
  const owner = place.owner.type === "person" ? translateUi("Personal")
    : (place.owner.id && names[place.owner.id]) || translateUi("Organization");
  return `${place.name} · ${owner}`;
}

function GuildChoice({ agent, choice, pending, submit, places, fixed }: ChoiceProps & {
  places?: {id: string; name: string}[]; fixed?: boolean;
}) {
  useUiTranslation();
  const form = useAppForm<Draft>({
    mode: "onChange", resolver: zodResolver(draft),
    defaultValues: { enabled: choice.enabled, workspace_id: choice.workspace_id ?? (fixed ? places?.[0]?.id : "") ?? "", tools: choice.tools },
  });
  const active = form.watch("enabled");
  const selected = form.watch("workspace_id");
  const missing = !!places && !places.some((p) => p.id === selected);
  const different = fixed && choice.workspace_id && choice.workspace_id !== places?.[0]?.id;
  const saving = form.handleSubmit(async (values) => {
    if (values.enabled && missing) return;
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
      {different && <p role="status">{translateUi("This agent is shared elsewhere. Stop sharing there before choosing another workspace.")}</p>}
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
              <FormLabel>{places ? translateUi("Workspace") : translateUi("Workspace ID")}</FormLabel>
              <FormControl>{places ? <NativeSelect {...field} disabled={fixed || choice.enabled || pending}>
                {!choice.enabled && <option value="">{translateUi("Choose a workspace")}</option>}
                {missing && choice.enabled && <option value={selected}>{translateUi("Current workspace")}</option>}
                {places.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </NativeSelect> : <GroupedInput autoComplete="off" readOnly={choice.enabled} {...field} />}</FormControl>
              {places?.length === 0 && !choice.enabled && <p className="type-secondary">{translateUi("Join a workspace as a member to share your agent.")}</p>}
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
        pending={pending} disabled={!form.formState.isValid || (active && missing)} save={saving} discard={() => form.reset()}
        changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [
          { key: "enabled", label: translateUi("Share with a workspace") },
          { key: "workspace_id", label: translateUi("Workspace"), format: (id) => places?.find((p) => p.id === id)?.name ?? String(id ?? "") },
          { key: "tools", label: translateUi("Workspace tools"), format: labelValue(labels, labels.off) },
        ])} />
    </form>
  </Form>;
}
