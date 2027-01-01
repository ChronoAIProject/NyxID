import { organizationAgentLabel } from "@/lib/assistant/workspace-labels";
import { useEffect, useEffectEvent, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { UseFormReturn } from "react-hook-form";
import { Textarea } from "@/components/ui/textarea";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";
import { DialogFooter, DialogHeader, DialogTitle, DialogDescription } from "@/components/ui/dialog";
import { Form, FormControl, FormField, FormItem, FormLabel, FormMessage, useAppForm } from "@/components/ui/form";
import { GroupedDialog, GroupedDialogContent } from "@/components/ui/grouped-dialog";
import { GroupedFormActions, GroupedFormScope, GroupedFormBar } from "@/components/ui/grouped-form";
import { GroupedList, GroupedRow, GroupedDisclosure, GroupedInput, GroupedSelectTrigger } from "@/components/ui/grouped-list";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useWorkspaceRead, guard, type Session } from "@/hooks/use-assistant-workspaces";
import { WorkspaceStop } from "./workspace-stop";
import { directory, workspace as workspaceSchema, type Membership } from "@/schemas/assistant_workspaces";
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
import { nyxAgentAccessModeSchema as mode, type AssistantAgent } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";

import { assignment, type Sharing } from "@/schemas/workspace-setup";
import { useNyxBotSettings } from "@/hooks/use-nyxbot-agents";
import { ACCESS_MODE_LABEL, assignmentLabels } from "@/lib/assistant/nyxbot-labels";
import { WorkspaceAssignment } from "./workspace-assignment";

const tools = z.enum(["off", "read", "read_and_create"]);
const organization = z.object({
  model_unavailable: z.boolean().optional(),
  channel_model: z.boolean().optional(),
  unavailable_skills: z.array(z.string()).optional(),
  id: z.string(), can_publish: z.boolean(), available: z.boolean(), restricted_chat: z.boolean(), version: z.string(),
});
const share = z.object({
  organization: organization.nullish(), mode: mode.nullish(), requires_confirmation: z.boolean().nullish(),
  enabled: z.boolean(),
  workspace_id: z.string().nullable(),
  tools,
  generation: z.number().int().nonnegative().optional(),
  description: z.string().nullish(),
  access: assignment.default("owner"), can_choose_access: z.boolean().default(false), can_choose_department: z.boolean().default(false),
  can_describe: z.boolean().default(false),
  can_show_details: z.boolean().default(false),
  show_skills: z.boolean().default(false),
  show_model: z.boolean().default(false),
  status: z.enum(["pending", "active", "disabled", "paused", "blocked", "retrying", "archiving", "archived"]),
});
const selection = share.extend({
  shares: z.array(share.extend({ workspace_id: z.string(), generation: z.number().int().positive() })).optional(),
  can_share_multiple: z.boolean().default(false),
});
type Selection = z.infer<typeof selection>;
function forWorkspace(data: Selection, id: string): z.infer<typeof share> {
  if (!data.shares) return data;
  const row = data.shares.find((s) => s.workspace_id === id);
  return {
    ...(row ?? share.parse({ enabled: false, tools: "off", status: "archived", generation: 0, workspace_id: null })),
    organization: data.organization, ...(!row && data.organization && { access: "workspace" as const, mode: "nyxmode" as const }),
    workspace_id: row && row.status !== "archived" ? row.workspace_id : null,
    can_choose_department: data.can_choose_department, can_choose_access: data.can_choose_access, can_describe: data.can_describe, can_show_details: data.can_show_details,
  };
}

const draft = z.object({ mode: mode.optional(), confirmed: z.boolean().optional(), enabled: z.boolean(), workspace_id: z.string().trim(), tools, access: assignment,
  show_skills: z.boolean(), show_model: z.boolean(),
  description: z.string().trim().refine((text) => [...text].length <= 2000),
})
  .refine((v) => !v.enabled || /^wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$/.test(v.workspace_id), {
    path: ["workspace_id"], message: "Enter a valid workspace ID.",
  });
type Draft = z.infer<typeof draft>;

class SharingStopped extends Error {
  readonly stopped: NonNullable<ReturnType<typeof workspaceSchema.parse>["stopped"]>;
  constructor(stopped: SharingStopped["stopped"]) {
    super();
    this.stopped = stopped;
  }
}

type Target = {
  stopped?: ReturnType<typeof workspaceSchema.parse>["stopped"];
  id: string;
  name: string;
  places: Membership[];
  suggestion?: Sharing;
  reconnectGeneration?: number;
  reviewSettings?: boolean;
  refresh?: () => Promise<{ isError: boolean }>;
  close: (saved?: boolean) => void;
};

export function GuildAgentDialog({ agent, target }: { readonly agent: AssistantAgent; readonly target?: Target }) {
  useUiTranslation();
  const sharing = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const organizations = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_ORG_AGENTS);
  const org = agent.owner_kind === "org";
  const available = org ? organizations && (!!target || agent.can_govern === true) : sharing;
  const owner = useAuthStore((s) => s.user?.id);
  const picker = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const [open, setOpen] = useState(!!target);
  const revision = getAssistantIdentityRevision();
  const client = useQueryClient();
  const queryKey = ["guild-sharing", owner, revision, agent.id];
  const endpoint = `/assistant/nyxagent/agents/${encodeURIComponent(agent.id)}/guild`;
  const query = useQuery({
    queryKey, enabled: available && !!owner && open && (!target || picker), retry: false,
    ...((target || org) && { refetchOnMount: "always" as const, gcTime: 0 }),
    queryFn: async ({ signal }) => selection.parse(await assistantJson(endpoint, (target || org) && owner
      ? { signal, authorityGuard: guard({ user: owner, revision }), reportErrors: false } : undefined)),
    // A 202 records consent. Only the local registration worker can confirm publication.
    refetchInterval: ({ state }) => {
      if (state.error || !state.data) return false;
      const statuses = target ? [forWorkspace(state.data, target.id).status]
        : state.data.shares?.map((s) => s.status) ?? [];
      switch (statuses.find((s) => s === "pending" || s === "archiving") ?? statuses.find((s) => s === "retrying")) {
        case "pending": case "archiving": return state.dataUpdateCount < 6 ? 1000 : 5000;
        case "retrying": return 15000;
        default: return false;
      }
    },
  });
  const save = useMutation({
    gcTime: 0, networkMode: "always",
    retry: false,
    mutationFn: async (values: Draft) => {
      const authorityGuard = (picker || org) && owner ? guard({ user: owner, revision }) : undefined;
      if (!query.data) throw new Error("Sharing changed");
      const current = forWorkspace(query.data, values.workspace_id);
      if (!values.enabled && query.data.shares) {
        if (!current.enabled) throw new Error("Sharing changed");
        return assistantHttp(endpoint + "/" + encodeURIComponent(values.workspace_id) + "?generation=" + current.generation,
          { method: "DELETE", authorityGuard });
      }
      if (target && !values.enabled) {
        // DELETE is per agent. Don't withdraw a different workspace's share
        // if the owner changed it elsewhere while the confirmation was open.
        const latest = await query.refetch({ throwOnError: true });
        if (!latest.data?.enabled || latest.data.workspace_id !== values.workspace_id) {
          throw new Error("Sharing changed");
        }
      }
      if (target?.suggestion && (Date.parse(target.suggestion.expires_at) <= Date.now()
          || current.generation !== target.suggestion.generation)) throw new Error("Expired");
      if (target?.reconnectGeneration !== undefined &&
          (!current.enabled || current.generation !== target.reconnectGeneration)) throw new Error("Sharing changed");
      if (picker && values.enabled && !current.enabled && (!target || target.suggestion)) {
        // Enter an open organization workspace as this person before the
        // registration worker verifies their membership independently.
        const destination = await assistantJson("/assistant/nyxagent/workspaces?view=workspace&workspace=" + encodeURIComponent(values.workspace_id),
          { authorityGuard, reportErrors: false });
        const checked = workspaceSchema.safeParse(destination);
        if (checked.success && checked.data.stopped) {
          throw new SharingStopped(checked.data.stopped);
        }
      }
      return assistantHttp(endpoint, values.enabled ? {
        authorityGuard,
        method: "PUT",
        body: {
          ...(target?.suggestion?.reconnect && { reconnect_draft: target.suggestion.id }),
          ...(current.organization && { organization: {
            mode: values.mode, version: current.organization.version,
            confirm_publication: !!values.confirmed, confirm_restricted_chat: !!values.confirmed && current.organization.restricted_chat,
          } }),
          workspace_id: values.workspace_id, ...(agent.kind === "specialist" ? { tools: values.tools } : {}),
          ...(current.can_choose_access && { access: values.access }),
          ...((query.data.shares || current.can_describe || current.can_choose_access || target?.reconnectGeneration !== undefined) && { generation: current.generation }),
          ...(current.can_describe && { description: values.description }),
          ...(query.data?.can_show_details && { show_skills: values.show_skills, show_model: values.show_model }),
        },
      } : { method: "DELETE", authorityGuard });
    },
    onSuccess: () => client.invalidateQueries({ queryKey }),
    onError: (error) => {
      if (target && error instanceof ApiError && error.status === 409) void query.refetch();
    },
  });
  if (!available || !owner) return null;
  if (target) {
    const current = query.data && forWorkspace(query.data, target.id);
    if (query.isError || !current || !query.isFetchedAfterMount || (agent.owner_kind === "org" && (!current.organization || current.organization.id !== agent.owner_id))) return <DialogHeader>
      <DialogTitle tabIndex={-1} ref={focusTitle}>{translateUi("Workspace sharing")}</DialogTitle>
      <DialogDescription role={query.isError ? "alert" : "status"}>{query.isError
        ? translateUi("Could not load workspace sharing settings. Try again.")
        : translateUi("Loading sharing settings…")}</DialogDescription>
      {query.isError && <Button onClick={() => void query.refetch()}>{translateUi("Retry")}</Button>}
    </DialogHeader>;
    const others = query.data?.shares?.filter(s => s.enabled && s.workspace_id !== target.id &&
      ["active", "pending", "paused"].includes(s.status)) ?? [];
    const names = others.flatMap(s => {
      const name = target.places.find(p => p.id === s.workspace_id)?.name.trim();
      return name ? [name] : [];
    });
    const count = others.length - names.length;
    if (count) names.push(count === 1 ? translateUi("1 other workspace") : translateUi("{{count}} other workspaces", { count }));
    if (save.isSuccess) {
      const saved = save.variables;
      const confirmed = saved.enabled
        ? current.enabled && current.workspace_id === target.id && current.status === "active"
          && (target.reconnectGeneration === undefined || current.generation === target.reconnectGeneration + 1)
          && (agent.kind === "nyxbot" || current.tools === saved.tools)
          && (!current.organization || current.mode === saved.mode)
          && current.access === saved.access
          && (!current.can_describe || (current.description ?? "") === saved.description)
          && (!current.can_show_details || (current.show_model === saved.show_model && current.show_skills === saved.show_skills))
        : !current.enabled && !current.workspace_id && current.status === "archived" && saved.workspace_id === target.id;
      if (confirmed) return <RefreshAgents refresh={target.refresh} close={target.close} />;
    }
    const expiredReconnect = target.reconnectGeneration !== undefined &&
      (!current.enabled || target.reconnectGeneration !== current.generation);
    if (!save.isSuccess && (expiredReconnect || (target.suggestion && (!current.can_describe || (target.suggestion.access && !current.can_choose_access) ||
      (target.suggestion.access === "department" && !current.can_choose_department) ||
        current.generation !== target.suggestion.generation || target.suggestion.policy_version !== current.organization?.version)))) {
      return <DialogHeader>
        <DialogTitle>{translateUi("Workspace sharing")}</DialogTitle>
        <DialogDescription role="alert">{target.suggestion
          ? translateUi("This draft is out of date. Ask NyxBot for a new one.")
          : translateUi("The sharing settings changed. Reopen sharing and review the new settings before you save.")}</DialogDescription>
      </DialogHeader>;
    }
    return <WorkspaceConsent key={JSON.stringify([current.organization, current.enabled, current.workspace_id, current.tools, current.generation, current.can_describe, current.can_show_details])}
      target={target} agent={agent} choice={current} pending={save.isPending}
      saved={save.isSuccess} blocked={!!query.data?.shares?.length && current.generation === 0 && !query.data.can_share_multiple}
      others={names}
      submit={save.mutate} error={save.error} resetError={save.reset} />;
  }
  const title = translateUi("Workspace sharing");
  return <>
    <GroupedList title={translateUi("Workspaces")}>
      <GroupedDisclosure search={{ id: "guild-sharing", title, breadcrumb: translateUi("Overview") }}
        onClick={() => setOpen(true)}>{title}</GroupedDisclosure>
    </GroupedList>
    <GroupedDialog open={open} onOpenChange={(next) => {
      if (save.isPending) return;
      setOpen(next);
    }}>
      <GroupedDialogContent className="max-h-[85vh] overflow-y-auto bg-background">
        <DialogHeader>
          <DialogTitle>{title} · {agent.display_name || agent.name}</DialogTitle>
          <DialogDescription>{org
            ? translateUi("Manage sharing in Workspaces. You can stop sharing here even when a workspace is unavailable.")
            : sharingSummary()}</DialogDescription>
        </DialogHeader>
        <GroupedFormScope>
          {query.isPending && <p role="status">{translateUi("Loading sharing settings…")}</p>}
          {query.error && <ErrorBanner message={translateUi("Could not load workspace sharing settings. Try again.")} />}
          {org && query.isFetchedAfterMount && query.data && !query.error &&
            query.data.organization?.id === agent.owner_id && query.data.organization?.can_publish &&
            <OrganizationWithdrawals choice={query.data} agent={agent} pending={save.isPending} stop={save.mutate} />}
          {!org && query.data && !query.error && <ChoiceWithDirectory
            session={picker ? { user: owner, revision } : undefined}
            key={JSON.stringify([query.data.shares ? "workspaces" : [query.data.enabled, query.data.workspace_id, query.data.tools, query.data.generation],
              query.data.can_describe, query.data.can_show_details])}
            agent={agent} choice={query.data} pending={save.isPending} submit={save.mutateAsync} />}
          {save.error instanceof SharingStopped ? <WorkspaceStop stopped={save.error.stopped} /> : save.error && <ErrorBanner message={
            save.error instanceof ApiError && save.error.status === 400
              ? invalidChoice(save.error, false)
              : isRolloutConflict(save.error) ? unavailable()
              : save.error instanceof ApiError && save.error.status === 409
                ? sharingConflict(save.error, translateUi("Could not confirm workspace sharing. Reopen the settings to check the current status."))
                : translateUi("Could not save workspace sharing settings. Try again.")
          } />}
        </GroupedFormScope>
      </GroupedDialogContent>
    </GroupedDialog>
  </>;
}

function OrganizationWithdrawals({ choice, agent, pending, stop }: {
  choice: Selection; agent: AssistantAgent; pending: boolean; stop: (values: Draft) => void;
}) {
  const [confirmation, confirm] = useState<string>();
  const rows = choice.shares?.filter(row => row.status !== "archived") ?? [];
  if (!rows.length) return <p>{translateUi("No workspaces yet")}</p>;
  return rows.map(row => {
    const id = row.workspace_id;
    const key = JSON.stringify([id, row.generation]);
    const confirming = confirmation === key;
    return <div key={key} className="space-y-2 break-words border-t border-line py-3">
      <p>{id} · {sharingStatus(row.status)}</p>
      {row.enabled && <>
        {confirming && <>
          <p>{translateUi("Stop sharing {{agent}} with {{workspace}}?", { agent: agent.display_name || agent.name, workspace: id })}</p>
          <p>{translateUi("The agent will stop taking work there. The workspace keeps its work history.")}</p>
          <Button disabled={pending} variant="ghost" onClick={() => confirm(undefined)}>{translateUi("Cancel")}</Button>
        </>}
        <Button disabled={pending} variant={confirming ? "destructive" : "outline"} onClick={() => {
          if (!confirming) return confirm(key);
          confirm(undefined);
          stop({ enabled: false, workspace_id: id, access: "owner", tools: "off", description: "", show_model: false, show_skills: false });
        }}>{translateUi("Stop sharing")}</Button>
      </>}
    </div>;
  });
}

type ChoiceProps = {
  readonly agent: AssistantAgent;
  readonly choice: z.infer<typeof share>;
  readonly pending: boolean;
  readonly submit: (values: Draft) => Promise<Response>;
};

type SharesProps = ChoiceProps & { choice: Selection; session?: Session };
function ChoiceWithDirectory({ session, ...props }: SharesProps & { session?: Session }) {
  if (!session) return <ShareList {...props} />;
  return <DirectoryChoice {...props} session={session} />;
}

function DirectoryChoice({ session, ...props }: SharesProps & { session: Session }) {
  const query = useWorkspaceRead({ ...session, view: "mine" }, directory);
  return <>
    {query.isPending && <p role="status">{translateUi("Loading…")}</p>}
    {query.isError && <ErrorBanner message={translateUi("Workspaces cannot be reached right now")} />}
    <ShareList {...props} session={session} places={query.data?.workspaces
      .map((p) => ({ id: p.id, entered: p.entered, name: placeLabel(p, query.data.organizations), allowed: p.state === "active" && p.role !== "viewer" })) ?? []} />
  </>;
}

function placeLabel(place: Membership, names: Record<string,string>) {
  const owner = place.owner.type === "person" ? translateUi("Personal")
    : (place.owner.id && names[place.owner.id]) || translateUi("Organization");
  return `${place.name} · ${owner}`;
}

function unavailable() {
  return translateUi("Sharing this agent with another workspace is temporarily unavailable. Try again later.");
}

function ShareList({ choice, places, ...props }: SharesProps & {
  places?: { id: string; name: string; allowed: boolean; entered: boolean }[];
}) {
  const [editing, setEditing] = useState<string | null>(null);
  const allowed = places?.filter((p) => p.allowed);
  if (!choice.shares?.length) return <GuildChoice {...props} choice={choice} places={allowed} />;
  const rows = choice.shares.filter((s) => s.status !== "archived");
  const adding = editing === "" || !rows.length;
  const available = allowed?.filter((p) => !rows.some((s) => s.workspace_id === p.id));
  const selected = places?.find((p) => p.id === editing);
  const row = rows.find((s) => s.workspace_id === editing);
  if (adding || row) {
    const current = forWorkspace(choice, row?.workspace_id ?? "");
    return <>
      {!!rows.length && <Button variant="ghost" disabled={props.pending} onClick={() => setEditing(null)}>
        {translateUi("All workspaces")}
      </Button>}
      <GuildChoice {...props} key={JSON.stringify([editing, current.generation, current.enabled])}
        choice={current} places={adding ? available : selected ? [selected] : places && []}
        submit={async (values) => {
          const response = await props.submit(values);
          setEditing(null);
          return response;
        }}
        blocked={adding ? rows.map((s) => s.workspace_id) : selected && !selected.allowed ? [selected.id] : []}
        existingOnly={adding && !choice.can_share_multiple ? choice.shares.map((s) => s.workspace_id) : undefined} />
    </>;
  }
  return <>
    <GroupedList>
      {rows.map((row) => <GroupedDisclosure key={row.workspace_id} onClick={() => setEditing(row.workspace_id)}>
        <span className="min-w-0 break-words">
          <span className="block">{places?.find((p) => p.id === row.workspace_id)?.name || translateUi("Workspace name unavailable")}</span>
          <span className="block type-secondary text-text-secondary">{sharingStatus(row.status)}</span>
        </span>
      </GroupedDisclosure>)}
    </GroupedList>
    {choice.can_share_multiple || choice.shares.some((s) => s.status === "archived")
      ? <Button variant="outline" onClick={() => setEditing("")}>{translateUi("Share with another workspace")}</Button>
      : <p className="type-secondary text-text-secondary">{unavailable()}</p>}
  </>;
}

function GuildChoice({ agent, choice, pending, submit, places, blocked, existingOnly, session }: ChoiceProps & {
  session?: Session;
  blocked?: string[]; existingOnly?: string[];
  places?: {id: string; name: string; entered: boolean}[];
}) {
  useUiTranslation();
  const form = useAppForm<Draft>({
    mode: "onChange", resolver: zodResolver(draft),
    defaultValues: { access: choice.access, description: choice.description ?? "", show_skills: choice.show_skills, show_model: choice.show_model,
      enabled: choice.enabled, workspace_id: choice.workspace_id ?? "", tools: choice.tools },
  });
  const active = form.watch("enabled");
  const selected = form.watch("workspace_id");
  // Opening an unentered workspace creates membership. Wait for the
  // explicit save in that case, just as for a private sharing draft.
  const entered = places?.some(p => p.id === selected && p.entered);
  const info = useWorkspaceRead({ user: session?.user ?? "", revision: session?.revision ?? 0,
    workspace: selected, view: "workspace" }, workspaceSchema, { enabled: !!session && !!entered });
  const stopped = entered && info.data?.stopped;
  const unavailableHere = !!selected && !!existingOnly && !existingOnly.includes(selected.trim());
  const missing = !!stopped || unavailableHere || blocked?.includes(selected.trim()) || (!!places && !places.some((p) => p.id === selected));
  const saving = form.handleSubmit(async (values) => {
    if (values.enabled && missing) return;
    try { await submit(values); } catch { /* Keep the draft and show the mutation error. */ }
  });
  const labels = toolLabels();
  const assignment = assignmentLabels(!!choice.organization);
  const destination = choice.workspace_id && (places?.find((p) => p.id === choice.workspace_id)?.name || translateUi("Workspace name unavailable"));
  return <Form {...form}>
    <form className="space-y-3" onSubmit={saving} noValidate>
      <GroupedList footer={<span role="status">{sharingStatus(choice.status)}</span>}>
        <GroupedRow asChild>
          <Label className="flex items-center justify-between gap-3">
            {destination ? translateUi("{{agent}} in {{workspace}}", { agent: agent.display_name || agent.name, workspace: destination })
              : translateUi("Share with a workspace")}
            <Switch checked={active} disabled={pending || (!choice.enabled && !!choice.workspace_id)}
              onCheckedChange={(value) => form.setValue("enabled", value, { shouldDirty: true, shouldValidate: true })} />
          </Label>
        </GroupedRow>
        {active && <FormField control={form.control} name="workspace_id" render={({ field, fieldState }) => (
          <GroupedRow asChild className="grouped-field">
            <FormItem>
              <FormLabel>{places || choice.enabled ? translateUi("Workspace") : translateUi("Workspace ID")}</FormLabel>
              <FormControl>{places ? <NativeSelect {...field} disabled={choice.enabled || pending}>
                {!choice.enabled && <option value="">{translateUi("Choose a workspace")}</option>}
                {missing && !stopped && choice.enabled && <option value={selected}>{translateUi("Workspace name unavailable")}</option>}
                {places.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
              </NativeSelect> : choice.enabled
                ? <GroupedInput readOnly value={translateUi("Workspace name unavailable")} />
                : <GroupedInput autoComplete="off" {...field} />}</FormControl>
              {places?.length === 0 && !choice.enabled && <p className="type-secondary">{translateUi("Join a workspace as a member to share your agent.")}</p>}
              {unavailableHere && <p role="status" className="type-secondary">{unavailable()}</p>}
              {fieldState.error && <FormMessage role="alert">{translateUi("Enter a valid workspace ID.")}</FormMessage>}
            </FormItem>
          </GroupedRow>
        )} />}
        {stopped && <WorkspaceStop stopped={stopped} />}
        {active && !stopped && agent.kind === "specialist" && <GroupedRow>
          <span className="flex-1">{translateUi("Workspace tools")}</span>
          <Select value={form.watch("tools")} onValueChange={(value) => form.setValue("tools", tools.parse(value), { shouldDirty: true })}>
            <GroupedSelectTrigger aria-label={translateUi("Workspace tools")}><SelectValue /></GroupedSelectTrigger>
            <SelectContent>{tools.options.map((value) => <SelectItem key={value} value={value}>{labels[value]}</SelectItem>)}</SelectContent>
          </Select>
        </GroupedRow>}
      </GroupedList>
      {active && !stopped && <div className="space-y-3 type-secondary text-text-secondary">
        <Disclosure nyxbot={agent.kind === "nyxbot"} form={form} choice={choice} pending={pending} />
        <PermissionMode agent={agent} />
      </div>}
      <GroupedFormActions label={destination || translateUi("Workspace sharing")} dirty={form.formState.isDirty}
        pending={pending} disabled={!form.formState.isValid || (active && missing)} save={saving} discard={() => form.reset()}
        changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [
          { key: "enabled", label: translateUi("Share with a workspace") },
          { key: "workspace_id", label: translateUi("Workspace"), format: (id) => places?.find((p) => p.id === id)?.name || (id ? translateUi("Workspace name unavailable") : "") },
          { key: "access", label: translateUi("Who can assign work"), format: labelValue(assignment, assignment.owner) },
          { key: "show_skills", label: translateUi("Show skill names") },
          { key: "show_model", label: translateUi("Show the model on the agent and its runs") },
          { key: "description", label: translateUi("Workspace description") },
          { key: "tools", label: translateUi("Workspace tools"), format: labelValue(labels, labels.off) },
        ])} />
    </form>
    <GroupedFormBar dialog />
  </Form>;
}

function PermissionMode({ agent }: { agent: AssistantAgent }) {
  const { t } = useUiTranslation();
  const settings = useNyxBotSettings(agent.access_mode_override == null);
  const mode = agent.access_mode_override ?? settings.data?.access_mode;
  if (!mode) return <p role="status">{settings.isPending ? t("Loading…") : t("Couldn’t load the permission mode.")}</p>;
  const detail = mode === "nyxmode" ? t("It asks before sensitive or destructive actions.")
    : mode === "ask_every_time" ? t("It asks before making changes.")
    : t("It acts within its permissions. Some services still require approval.");
  return <p>{t("Permission mode: {{mode}}.", { mode: ACCESS_MODE_LABEL[mode] })} {detail}</p>;
}

function Disclosure({ form, choice, pending, nyxbot }: {
  nyxbot: boolean;
  form: UseFormReturn<Draft>; choice: ChoiceProps["choice"]; pending: boolean;
}) {
  const { t } = useUiTranslation();
  return <section className="space-y-2">
    {choice.can_choose_access ? <WorkspaceAssignment department={choice.can_choose_department} organization={!!choice.organization} narrow={!!choice.organization && !choice.organization.can_publish && choice.access === "owner"} nyxbot={nyxbot} value={form.watch("access")} disabled={pending}
      choose={value => form.setValue("access", value, { shouldDirty: true, shouldValidate: true })} />
      : <p>{t("You and your agents can give it work. You pay for its runs.")}</p>}
    <h3 className="type-secondary-emphasis text-foreground">{t("What members see")}</h3>
    <p>{t("People in this workspace see the agent’s name, description and who owns it. They can’t see your chats or its notes.")}</p>
    {choice.can_describe && <Label className="block space-y-1 text-foreground">
      <span>{t("Workspace description")}</span>
      <Textarea rows={2} className="min-h-16 resize-y" autoComplete="off" disabled={pending}
        aria-invalid={!!form.formState.errors.description} {...form.register("description")} />
    </Label>}
    {form.formState.errors.description && <p role="alert" className="text-destructive">{t("Use at most 2,000 characters.")}</p>}
    {!choice.organization && <p>{t("The default description is “Personal NyxID agent”.")}</p>}
    {choice.can_show_details && <>
      {(["show_skills", "show_model"] as const).map(key => <Label key={key} className="flex items-center justify-between gap-3 text-foreground">
        {key === "show_skills" ? t("Show skill names") : t("Show the model on the agent and its runs")}
        <Switch checked={form.watch(key)} disabled={pending || (!!choice.organization && !choice.organization.can_publish && !choice[key])}
          onCheckedChange={value => form.setValue(key, value, { shouldDirty: true, shouldValidate: true })} />
      </Label>)}
      <p>{t("Only enabled skill names are shared. Automatic choices show “Default model”. Past runs can keep a model name already shared.")}</p>
    </>}
  </section>;
}

function sharingSummary() {
  return translateUi("The workspace keeps work history after you stop sharing.");
}

function sharingStatus(status: ChoiceProps["choice"]["status"]) {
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
  return statuses[status];
}

function toolLabels() {
  return {
    off: translateUi("Receive work only"),
    read: translateUi("Read work and agents"),
    read_and_create: translateUi("Read and create work"),
  };
}

// Refresh the live board before returning focus. Retrying this read must
// never repeat the owner’s consent or withdrawal.
function RefreshAgents({ refresh, close }: Pick<Target, "refresh" | "close">) {
  const [failed, setFailed] = useState(false);
  const finish = useEffectEvent(close);
  useEffect(() => {
    if (failed) return;
    let active = true;
    if (!refresh) {
      finish(true);
      return;
    }
    void refresh().then((result) => {
      if (!active) return;
      if (result.isError) setFailed(true);
      else finish(true);
    });
    return () => { active = false; };
  }, [refresh, failed]);
  return <DialogHeader>
    <DialogTitle tabIndex={-1} ref={focusTitle}>{translateUi("Workspace sharing")}</DialogTitle>
    <DialogDescription role={failed ? "alert" : "status"}>{failed
      ? translateUi("Sharing settings saved. Couldn’t refresh the agent list.")
      : translateUi("Updating workspace sharing…")}</DialogDescription>
    {failed && <Button onClick={() => setFailed(false)}>{translateUi("Retry")}</Button>}
  </DialogHeader>;
}

function WorkspaceConsent({ target, agent, choice, pending, submit, error, resetError, others, blocked, saved }: Omit<ChoiceProps, "submit"> & {
  others: string[];
  blocked: boolean;
  saved: boolean;
  submit: (values: Draft) => void;
  target: Target;
  error: Error | null;
  resetError: () => void;
}) {
  const { t } = useUiTranslation();
  const [confirming, setConfirming] = useState(false);
  const name = choice.organization ? organizationAgentLabel(agent.display_name || agent.name, agent.owner_name ?? undefined) : agent.display_name || agent.name;
  const other = choice.workspace_id && choice.workspace_id !== target.id ? choice.workspace_id : null;
  const workspace = other ? target.places.find((p) => p.id === other)?.name || t("Workspace name unavailable") : target.name;
  const stopping = !choice.enabled && (choice.workspace_id !== null || choice.status !== "archived");
  const creating = !choice.enabled && !stopping;
  const policy = choice.organization;
  const needsAdmin = policy && !policy.can_publish && (creating || choice.requires_confirmation || target.reconnectGeneration !== undefined);
  const specialist = agent.kind === "specialist";
  const form = useAppForm<Draft>({
    resolver: zodResolver(draft),
    defaultValues: { enabled: true, workspace_id: target.id, access: target.suggestion?.access ?? choice.access, tools: target.suggestion?.tools ?? (creating ? "off" : choice.tools),
      ...(policy && { mode: target.suggestion?.mode ?? choice.mode ?? "nyxmode", confirmed: false }),
      show_skills: target.suggestion?.show_skills ?? choice.show_skills,
      show_model: target.suggestion?.show_model ?? choice.show_model,
      description: target.suggestion?.description ?? choice.description ?? "" },
  });
  const title = target.stopped && !confirming ? t("{{agent}} in {{workspace}}", { agent: name, workspace })
    : confirming ? t("Stop sharing {{agent}} with {{workspace}}?", { agent: name, workspace })
    : creating ? t("Share {{agent}} with {{workspace}}", { agent: name, workspace })
    : t("{{agent}} in {{workspace}}", { agent: name, workspace });
  const reconnect = target.reconnectGeneration !== undefined;
  const editable = (!policy || (policy.available && !needsAdmin)) && !target.stopped && !blocked && !stopping && !other && !confirming;
  const broadens = policy && (reconnect || creating || choice.requires_confirmation ||
    (["owner", "department", "workspace"].indexOf(form.watch("access")) > ["owner", "department", "workspace"].indexOf(choice.access)) ||
    tools.options.indexOf(form.watch("tools")) > tools.options.indexOf(choice.tools) ||
    mode.options.indexOf(form.watch("mode") ?? "nyxmode") < mode.options.indexOf(choice.mode ?? "nyxmode") ||
    (form.watch("show_model") && !choice.show_model) || (form.watch("show_skills") && !choice.show_skills) ||
    (!!form.watch("description").trim() && form.watch("description").trim() !== choice.description));
  const canSave = editable && !pending && (!broadens || (policy?.can_publish && form.watch("confirmed"))) &&
    ((reconnect && !saved) || creating || choice.requires_confirmation || (policy && form.watch("mode") !== choice.mode) || form.watch("access") !== choice.access || form.watch("tools") !== choice.tools ||
    form.watch("description").trim() !== (choice.description ?? "") ||
    form.watch("show_model") !== choice.show_model || form.watch("show_skills") !== choice.show_skills);
  const save = form.handleSubmit((values) => {
    if (canSave) submit(values);
  });
  const stop = () => {
    if (pending || !choice.enabled || !choice.workspace_id) return;
    if (!confirming) {
      resetError();
      setConfirming(true);
      return;
    }
    submit({ enabled: false, access: "owner", workspace_id: choice.workspace_id, tools: "off", description: "", show_skills: false, show_model: false });
  };
  const labels = toolLabels();
  return <>
    <DialogHeader>
      <DialogTitle className="pr-8" tabIndex={-1} key={title} ref={focusTitle}>{title}</DialogTitle>
      <DialogDescription role={stopping ? "status" : undefined}>{confirming
        ? t("The agent will stop taking work there. The workspace keeps its work history.")
        : other && !stopping
          ? t("Stop sharing with this workspace before sharing with {{workspace}}.", { workspace: target.name })
          : target.stopped && creating ? t("This agent isn’t shared with this workspace.")
          : target.stopped && !stopping ? t("You can still stop sharing an agent.")
          : stopping ? sharingStatus(choice.status)
          : sharingSummary()}</DialogDescription>
    </DialogHeader>
    <form onSubmit={(event) => void save(event)} className="space-y-4">
      <WorkspaceStop stopped={target.stopped} />
      {policy && !confirming && <div className="space-y-2 type-secondary">
        <p>{t("{{organization}} pays for this agent’s work.", { organization: agent.owner_name || t("Organization") })}</p>
        {policy.restricted_chat && <p>{t("Direct chat is restricted. Sharing can let more people give this agent work in this workspace.")}</p>}
        {!!policy.unavailable_skills?.length && <p className="[overflow-wrap:anywhere]">
          {t("Skills unavailable in workspaces")} · {policy.unavailable_skills.join(", ")}
        </p>}
        {policy.channel_model ? <p role="status">{t("This agent uses the model for messaging channels, which isn't available in Workspaces. Choose another model.")}</p>
          : policy.model_unavailable ? <p role="status">{t("This agent can’t use its model in Workspaces. Choose an available model or grant the required connection before sharing.")}</p>
          : !policy.available ? <p role="status">{t("Organization sharing is unavailable. You can still stop sharing.")}</p>
          : needsAdmin || (!policy.can_publish && broadens) ? <p role="status">{t("An organization administrator must approve this change.")}</p>
          : choice.requires_confirmation && <p role="status">{t("Sharing is paused. Review the settings and confirm again.")}</p>}
      </div>}
      {blocked && <p role="status">{unavailable()}</p>}
      {!!others.length && !confirming && <p className="type-secondary break-words text-text-secondary">
        {t("Also shared with {{workspaces}}.", { workspaces: others.join(", ") })}
      </p>}
      {!confirming && !creating && !pending && !stopping && <p role="status" className="type-body">
        {reconnect && !saved ? target.suggestion?.reconnect
          ? t("After you reconnect, NyxBot will continue your request in this chat.")
          : t("This agent is no longer connected to this workspace.") : sharingStatus(choice.status)}
      </p>}
      {editable && <>
        {specialist && <Label className="block space-y-2">
          <span>{t("Workspace tools")}</span>
          <NativeSelect {...form.register("tools")} disabled={pending}>
            {tools.options.map((value, index) => <option key={value} disabled={!!policy && !policy.can_publish && index > tools.options.indexOf(choice.tools)} value={value}>{labels[value]}</option>)}
          </NativeSelect>
        </Label>}
        <div className="space-y-3 type-secondary text-text-secondary">
          <Disclosure nyxbot={agent.kind === "nyxbot"} form={form} choice={choice} pending={pending} />
          {policy ? <>
            <Label className="block space-y-1 text-foreground">{t("Permission mode")}
              <NativeSelect {...form.register("mode")} disabled={pending}>
                {mode.options.map((value, index) => <option key={value} value={value}
                  disabled={!policy.can_publish && index < mode.options.indexOf(choice.mode ?? "nyxmode")}>{ACCESS_MODE_LABEL[value]}</option>)}
              </NativeSelect>
            </Label>
            <p>{form.watch("mode") === "autopilot" ? t("Full access lets the agent act on incoming workspace requests without asking first. Some services still require approval.")
              : form.watch("mode") === "nyxmode" ? t("It asks before sensitive or destructive actions.") : t("It asks before making changes.")}</p>
            {broadens && policy.can_publish && <Label className="flex items-start gap-2 text-foreground">
              <input type="checkbox" disabled={pending} {...form.register("confirmed")} />
              {policy.restricted_chat ? t("I approve sharing with this audience beyond direct chat access.")
                : t("I approve sharing this agent with these permissions.")}
            </Label>}
          </> : <PermissionMode agent={agent} />}
        </div>
      </>}
      {pending && <p role="status" className="type-secondary">{t("Updating workspace sharing…")}</p>}
      {error instanceof SharingStopped ? <WorkspaceStop stopped={error.stopped} /> : error && <p role="alert" className="type-secondary text-destructive">{shareError(error)}</p>}
      <DialogFooter>
        {confirming ? <Button type="button" variant="ghost" disabled={pending}
          onClick={() => { resetError(); setConfirming(false); }}>{t("Cancel")}</Button>
          : creating && <Button type="button" variant="ghost" disabled={pending} onClick={() => target.close()}>{t("Cancel")}</Button>}
        {choice.enabled && !target.suggestion && <Button type="button" variant={confirming ? "destructive" : "outline"}
          disabled={pending} isLoading={confirming && pending} onClick={stop}>{t("Stop sharing")}</Button>}
        {editable && (creating || reconnect || specialist || choice.can_choose_access || choice.can_describe) &&
          <Button type="submit" variant="primary" isLoading={pending} disabled={!canSave}>
            {target.suggestion?.reconnect ? t("Reconnect and continue") : target.reviewSettings ? t("Save") : reconnect ? t("Reconnect") : creating ? t("Share") : t("Save")}
          </Button>}
        {stopping && <Button type="button" variant="ghost" onClick={() => target.close()}>{t("Close")}</Button>}
      </DialogFooter>
    </form>
  </>;
}

function focusTitle(node: HTMLHeadingElement | null) {
  node?.focus();
}

function invalidChoice(error: ApiError, fromWorkspace: boolean) {
  if (error.errorResponse.message.endsWith("Invalid workspace description")) {
    return translateUi("Use plain text and remove any passwords or keys from the workspace description.");
  }
  return fromWorkspace ? translateUi("Ask a workspace administrator to check your access and the agent permissions.")
    : translateUi("Check the workspace ID and your membership before sharing.");
}

function isRolloutConflict(error: Error) {
  return error instanceof ApiError && error.status === 409 &&
    error.errorResponse.message.endsWith("Sharing this agent with another workspace is temporarily unavailable. Try again later.");
}

function sharingConflict(error: ApiError, fallback: string) {
  const message = error.errorResponse.message;
  if (message.endsWith("The sharing settings changed. Reopen sharing and review the new settings before you save.")) {
    return translateUi("The sharing settings changed. Reopen sharing and review the new settings before you save.");
  }
  if (message.endsWith("This agent is shared with several workspaces. Choose a workspace and press Stop sharing.")) {
    return translateUi("This agent is shared with several workspaces. Choose a workspace and press Stop sharing.");
  }
  if (message.endsWith("The agent’s sharing permissions changed. Reopen sharing and review the permissions before you save.")) {
    return translateUi("The agent’s sharing permissions changed. Reopen sharing and review the permissions before you save.");
  }
  if (message.endsWith("The workspace connection changed. Reopen Agents in this workspace and check the agent before sharing again.")) {
    return translateUi("The workspace connection changed. Reopen Agents in this workspace and check the agent before sharing again.");
  }
  if (message.endsWith("NyxID couldn’t check workspace access. Reopen sharing and try again.")) {
    return translateUi("NyxID couldn’t check workspace access. Reopen sharing and try again.");
  }
  if (message.endsWith("Sharing is still updating. Wait for it to finish, then reopen sharing.")) {
    return translateUi("Sharing is still updating. Wait for it to finish, then reopen sharing.");
  }
  if (message.endsWith("This sharing option is temporarily unavailable. Reopen sharing after the update.")) {
    return translateUi("This sharing option is temporarily unavailable. Reopen sharing after the update.");
  }
  if (message.endsWith("The agent changed since the review. Ask NyxBot for a new sharing review.")) {
    return translateUi("The agent changed since the review. Ask NyxBot for a new sharing review.");
  }
  return fallback;
}

function shareError(error: Error) {
  if (error instanceof ApiError) {
    if (error.status === 400) return invalidChoice(error, true);
    if (isRolloutConflict(error)) return unavailable();
    if (error.status === 409) return sharingConflict(error, translateUi("Could not confirm workspace sharing. Check the current status and try again."));
    if (error.status === 404) return translateUi("Agent sharing is unavailable in this workspace.");
    if (error.status === 403) return translateUi("You don’t have access to this workspace or action.");
  }
  return translateUi("Could not save workspace sharing settings. Try again.");
}
