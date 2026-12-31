import { restorePanelFocus } from "@/lib/assistant/panel-focus";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Label, FieldHelp } from "@/components/ui/label";
import { describeChanges, changeList } from "@/lib/grouped-form-changes";
import { flushSync } from "react-dom";
import { useCollaborationAvailable } from "@/hooks/use-collaboration-groups";
import { useEffect, useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import {
  GroupedList,
  GroupedRow,
  GroupedInput as Input,
  GroupedSelectTrigger as SelectTrigger,
} from "@/components/ui/grouped-list";
import {
  GroupedDialog,
  GroupedDialogContent,
} from "@/components/ui/grouped-dialog";
import { GroupedDialogActions } from "@/components/ui/grouped-form";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { ASSISTANT_WINDOW, usePagePushBack } from "./nyxbot-agent-forms";
import { ASSISTANT_FIELD } from "./grant-pills";
import { SelectTrigger as FieldSelectTrigger } from "@/components/ui/select";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_SELECT } from "./ui/menu-motion";
import { TunedSwitch } from "./ui/tuned-switch";
import { ChangeReview } from "@/components/ui/change-review";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";
import { useOrgs } from "@/hooks/use-orgs";
import { useWritableOrgs } from "@/hooks/use-writable-orgs";
import { useOrgMembers } from "@/hooks/use-org-members";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import {
  useCreateNyxBotGroup,
  useDeleteNyxBotGroup,
  useUpdateNyxBotGroup,
} from "@/hooks/use-nyxbot-groups";
import { nyxBotOf } from "@/hooks/use-nyxbot-agents";
import { agentHandle, agentTitle } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import {
  ASSISTANT_GROUP_MAX_MEMBERS,
  ASSISTANT_GROUP_NAME_MAX,
  assistantGroupFormSchema,
  type AssistantAgent,
  type AssistantAgentKind,
  type AssistantGroup,
  type AssistantGroupForm,
} from "@/schemas/assistant-nyxagent";

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * New crew and Group settings share the New agent window. The shared save bar
 * paints the page colour; in these windows it takes the window's.
 */
const CREW_WINDOW = cn(ASSISTANT_WINDOW, "[&_[data-grouped-save-bar]]:border-line [&_[data-grouped-save-bar]]:bg-[#F5F6F8] dark:[&_[data-grouped-save-bar]]:bg-panel md:[&_[data-grouped-save-bar]]:px-5");

export const GROUP_ROUTING_COPY =
  "Messages go to the recipients shown in the composer: the agents you " +
  "@mention or pick, else whoever you last addressed, else NyxBot (or the first " +
  "agent). Agents hand work to each other by @mentioning them.";

interface PickerRow {
  readonly id: string;
  /** Display name, else handle. */
  readonly name: string;
  readonly display_name?: string | null;
  readonly kind: AssistantAgentKind;
  readonly description: string;
  readonly destroyed: boolean;
}

/**
 * Live agents to choose from, plus current members that were destroyed. The
 * server refuses destroyed agents in a member list, so those are shown
 * unchecked and leave the group on the next save.
 */
function pickerRows(
  agents: readonly AssistantAgent[],
  group?: AssistantGroup,
): PickerRow[] {
  const live = agents
    .filter((agent) => agent.status !== "destroyed" && agent.can_use !== false
      && !group?.members.some((member) => member.id === agent.id && member.unavailable))
    .sort((a, b) => Number(b.kind === "nyxbot") - Number(a.kind === "nyxbot"))
    .map((agent) => ({
      id: agent.id,
      name: agentTitle(agent),
      display_name: agent.display_name,
      kind: agent.kind,
      description: [
        agentHandle(agent),
        agent.share_role ? `Shared agent${agent.owner_name ? ` · ${agent.owner_name}` : ""}` : agent.kind === "nyxbot" ? "Your personal agent" : agent.description || "Specialist",
      ]
        .filter(Boolean)
        .join(" · "),
      destroyed: false,
    }));
  // Until the agent list has loaded, only the group's own flag says who is gone.
  const known = agents.length > 0;
  const gone = (group?.members ?? [])
    .filter(
      (member) => member.destroyed || member.unavailable || (known && !live.some((row) => row.id === member.id)),
    )
    .map((member) => ({
      id: member.id,
      name: member.name,
      kind: member.kind,
      description: `${member.destroyed ? "Destroyed" : "No longer available"} — removed when you save`,
      destroyed: true,
    }));
  return [...live, ...gone];
}

function AgentPicker({
  rows,
  value,
  onChange,
  footer,
  window: inWindow = false,
}: {
  readonly footer?: React.ReactNode;
  /** In an assistant window the title is a 15 px label above the list (New crew). */
  readonly window?: boolean;
  readonly rows: readonly PickerRow[];
  readonly value: readonly string[];
  readonly onChange: (ids: string[]) => void;
}) {
  useUiTranslation();
  const full = value.length >= ASSISTANT_GROUP_MAX_MEMBERS;
  const [search, setSearch] = useState("");
  const title = translateUi("Agents ({{value1}} of {{value2}})", { value1: value.length, value2: ASSISTANT_GROUP_MAX_MEMBERS });
  const list = (
    <GroupedList
      title={inWindow ? undefined : title}
      footer={footer}
    >
      {rows.length > 8 && (
        <GroupedRow>
          <Input
            aria-label={translateUi("Search agents")}
            placeholder={translateUi("Search agents")}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </GroupedRow>
      )}
      <ul
        aria-label={translateUi("Agents")}
        className="assistant-scrollbar max-h-72 overflow-y-auto"
      >
        {rows
          .filter((row) =>
            `${row.name} ${row.description}`
              .toLowerCase()
              .includes(search.toLowerCase()),
          )
          .map((row) => {
            const id = `group-member-${row.id}`;
            const checked = value.includes(row.id);
            // Destroyed agents can never be (re)added.
            const disabled = row.destroyed || (!checked && full);
            return (
              <li key={row.id}>
                <GroupedRow asChild interactive>
                  <Label
                    htmlFor={id}
                    className={cn(
                      disabled && "cursor-not-allowed text-text-tertiary",
                    )}
                  >
                    <Checkbox
                      id={id}
                      checked={checked}
                      disabled={disabled}
                      onCheckedChange={(next) =>
                        onChange(
                          next === true
                            ? [...value, row.id]
                            : value.filter((member) => member !== row.id),
                        )
                      }
                    />
                    <AgentAvatar agent={row} size="sm" />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-foreground">{row.name}</span>
                      <FieldHelp className="block truncate text-text-tertiary">
                        {row.description}
                      </FieldHelp>
                    </span>
                  </Label>
                </GroupedRow>
              </li>
            );
          })}
      </ul>
    </GroupedList>
  );
  if (!inWindow) return list;
  return (
    <div>
      <span className="mb-2 block type-assistant-row-title text-foreground">{title}</span>
      {list}
    </div>
  );
}

function GroupOwnerPicker({
  value,
  onChange,
  orgOnly = false,
  window: inWindow = false,
}: {
  readonly value?: string;
  readonly onChange: (id: string | undefined) => void;
  /** An organization's crew: no "Personal" choice, and nothing chosen until the person picks. */
  readonly orgOnly?: boolean;
  /** In an assistant window: a 15 px label above the select (New crew). */
  readonly window?: boolean;
}) {
  useUiTranslation();
  const orgs = useOrgs();
  const writable = useWritableOrgs();
  const enabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const note = !enabled && (orgs.data?.length ?? 0) > 0 ? translateUi("Organization groups are not enabled yet.") : undefined;
  if (inWindow) return (
    <div>
      <Label htmlFor="group-owner" data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Ownership")}</Label>
      <Select value={value ?? (orgOnly ? "" : "personal")} onValueChange={(id) => onChange(id === "personal" ? undefined : id)}>
        <FieldSelectTrigger
          id="group-owner"
          aria-describedby={orgOnly && !value ? "group-owner-help" : undefined}
          className="h-11 rounded-[12px] border-line-strong bg-field px-3 py-0 text-foreground focus-visible:border-violet focus-visible:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)]"
        >
          <SelectValue placeholder={translateUi("Choose an organization")} />
        </FieldSelectTrigger>
        <SelectContent className={ASSISTANT_SELECT}>
          {orgOnly ? null : <SelectItem value="personal">{translateUi("Personal")}</SelectItem>}
          {writable.map((org) =>
            <SelectItem key={org.id} value={org.id} disabled={!enabled}>{org.display_name ?? org.slug}</SelectItem>)}
        </SelectContent>
      </Select>
      {orgOnly && !value ? (
        <p id="group-owner-help" className="mt-2 type-secondary text-faint">{translateUi("Choose the organization that owns this crew. Its agents and people show next.")}</p>
      ) : null}
      {note ? <p className="mt-2 type-secondary text-faint">{note}</p> : null}
    </div>
  );
  return (
    <GroupedList
      footer={
        !enabled && (orgs.data?.length ?? 0) > 0
          ? translateUi("Organization groups are not enabled yet.")
          : undefined
      }
    >
      <GroupedRow>
        <Label htmlFor="group-owner" className="flex-1">{translateUi("Ownership")}</Label>
        <Select value={value ?? "personal"} onValueChange={(id) => onChange(id === "personal" ? undefined : id)}>
          <SelectTrigger id="group-owner"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="personal">{translateUi("Personal")}</SelectItem>
            {writable.map((org) =>
              <SelectItem key={org.id} value={org.id} disabled={!enabled}>{org.display_name ?? org.slug}</SelectItem>)}
          </SelectContent>
        </Select>
      </GroupedRow>
    </GroupedList>
  );
}

export function GroupParticipantPicker({
  org,
  value,
  onChange,
}: {
  readonly org: string;
  readonly value: readonly string[];
  readonly onChange: (ids: string[]) => void;
}) {
  useUiTranslation();
  const members = useOrgMembers(org);
  const eligible = (members.data ?? []).filter((member) => !member.revoked_at && ["admin", "member"].includes(member.role));
  const [search, setSearch] = useState("");
  return (
    <GroupedList
      title={translateUi("Participants ({{value1}} of 16)", { value1: value.length })}
      footer={
        <>
          {members.isError && (
            <p role="alert" className="text-destructive">{translateUi("Could not load organization members.")}</p>
          )}
          <p>{translateUi("Only selected Admins and Members can read and participate. The creator is included when creating a group.")}</p>
        </>
      }
    >
      {eligible.length > 8 && (
        <GroupedRow>
          <Input
            aria-label={translateUi("Search participants")}
            placeholder={translateUi("Search participants")}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </GroupedRow>
      )}
      <ul
        aria-label={translateUi("Participants")}
        className="assistant-scrollbar max-h-64 overflow-y-auto"
      >
        {eligible
          .filter((member) =>
            (member.display_name ?? "Member")
              .toLowerCase()
              .includes(search.toLowerCase()),
          )
          .map((member) => (
            <li key={member.user_id}>
              <GroupedRow asChild interactive>
                <Label>
                  <Checkbox checked={value.includes(member.user_id)} disabled={value.length >= 16 && !value.includes(member.user_id)}
                    onCheckedChange={(checked) => onChange(checked ? [...value, member.user_id] : value.filter((id) => id !== member.user_id))} />
                  {member.display_name ?? translateUi("Member")}
                </Label>
              </GroupedRow>
            </li>
          ))}
      </ul>
    </GroupedList>
  );
}

function GroupFields({
  form,
  rows,
  memberFooter,
}: {
  readonly form: ReturnType<typeof useAppForm<AssistantGroupForm>>;
  readonly rows: readonly PickerRow[];
  readonly memberFooter?: React.ReactNode;
}) {
  useUiTranslation();
  return (
    <>
      <FormField
        control={form.control}
        name="name"
        render={({ field }) => (
          <FormItem className="space-y-0">
            <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Name")}</FormLabel>
            <FormControl>
              <input
                className={ASSISTANT_FIELD}
                placeholder={translateUi("Launch crew")}
                autoComplete="off"
                maxLength={ASSISTANT_GROUP_NAME_MAX}
                {...field}
              />
            </FormControl>
            <FormMessage className="mt-1.5" />
          </FormItem>
        )}
      />
      <FormField
        control={form.control}
        name="member_agent_ids"
        render={({ field }) => (
          <FormItem className="space-y-0">
            <AgentPicker
              window
              rows={rows}
              value={field.value}
              onChange={field.onChange}
              footer={
                <>
                  <span className="block">{translateUi(GROUP_ROUTING_COPY)}</span>
                  {memberFooter}
                  <FormMessage className="text-13" />
                </>
              }
            />
          </FormItem>
        )}
      />
    </>
  );
}

/** Start a group chat: a name and its agents, NyxBot preselected in a personal one. */
export function NewGroupDialog({
  owner = "personal",
  agents,
  onClose,
  returnFocus,
  onCreated,
}: {
  /** "org" makes an organization's crew only: the sole eligible organization, or the one the person picks. */
  readonly owner?: "personal" | "org";
  readonly agents: readonly AssistantAgent[];
  readonly onClose: () => void;
  readonly returnFocus?: HTMLElement | null;
  readonly onCreated: (group: AssistantGroup) => void;
}) {
  useUiTranslation();
  const create = useCreateNyxBotGroup();
  const created = useRef(false);
  const collaborationAvailable = useCollaborationAvailable();
  const userId = useAuthStore((state) => state.user?.id);
  const orgOnly = owner === "org";
  const orgEnabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const writable = useWritableOrgs();
  const soleOrg = orgOnly && orgEnabled && writable.length === 1 ? writable[0]!.id : undefined;
  const nyxbotId = orgOnly ? undefined : nyxBotOf(agents)?.id;
  const form = useAppForm<AssistantGroupForm>({
    mode: "onChange",
    resolver: zodResolver(assistantGroupFormSchema),
    defaultValues: { name: "", member_agent_ids: nyxbotId ? [nyxbotId] : [] },
  });
  const [error, setError] = useState<string>();
  const org = form.watch("org") ?? soleOrg;
  const ownerMissing = orgOnly && !org;
  const collaboration = form.watch("collaboration");
  const people = form.watch("participant_user_ids") ?? (org && userId ? [userId] : []);
  usePagePushBack();
  // Agents may still be loading when the dialog opens; preselect NyxBot once known.
  useEffect(() => {
    if (org || collaboration || !nyxbotId || form.getValues("member_agent_ids").length) return;
    // The field's new starting value: not a change to discard, and the form is checked again.
    form.resetField("member_agent_ids", { defaultValue: [nyxbotId] });
  }, [form, nyxbotId, org, collaboration]);

  async function submit(values: AssistantGroupForm) {
    // An organization's crew never falls back to a personal one.
    if (ownerMissing) return;
    setError(undefined);
    try {
      const group = await create.mutateAsync(org ? { ...values, org, participant_user_ids: people } : values);
      flushSync(() => form.reset(values));
      created.current = true;
      onCreated(group);
    } catch (cause) {
      setError(errorMessage(cause, translateUi("Could not create the group. Try again.")));
    }
  }

  return (
    <GroupedDialog
      open
      onOpenChange={(open) => {
        if (!open && !create.isPending) onClose();
      }}
    >
      <GroupedDialogContent
        onCloseAutoFocus={event => {
          if (created.current) {
            event.preventDefault();
          } else if (returnFocus) {
            event.preventDefault();
            restorePanelFocus(returnFocus);
          }
        }}
        scrollMode="body"
        className={CREW_WINDOW}
      >
        {/* The New agent window's frame and field language (DESIGN.md "New crew window"). */}
        <div className="shrink-0 pr-10 pb-1.5 md:px-5 md:pt-5 md:pr-14">
          <DialogPrimitive.Title className="type-assistant-dialog-title text-foreground">
            {translateUi("New crew")}
          </DialogPrimitive.Title>
          <DialogPrimitive.Description className="mt-1.5 type-body text-muted-foreground">
            {translateUi("Chat with up to ")}{ASSISTANT_GROUP_MAX_MEMBERS}{translateUi(" of your agents at once. ")}
          </DialogPrimitive.Description>
        </div>
        <Form {...form}>
          <form noValidate onSubmit={event => void form.handleSubmit(submit)(event)}>
            <DialogBody className="space-y-5 pt-4 pb-[18px] md:px-5">
              <FormField
                control={form.control}
                name="name"
                render={({ field }) => (
                  <FormItem className="space-y-0">
                    <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Name")}</FormLabel>
                    <FormControl>
                      <input
                        className={ASSISTANT_FIELD}
                        placeholder={translateUi("Launch crew")}
                        autoComplete="off"
                        maxLength={ASSISTANT_GROUP_NAME_MAX}
                        {...field}
                      />
                    </FormControl>
                    <FormMessage className="mt-1.5" />
                  </FormItem>
                )}
              />
              <GroupOwnerPicker window orgOnly={orgOnly} value={org} onChange={(id) => {
                form.setValue("org", id);
                form.setValue("collaboration", undefined);
                form.setValue("member_agent_ids", id ? [] : nyxbotId ? [nyxbotId] : []);
                form.setValue("participant_user_ids", id && userId ? [userId] : undefined);
              }} />
              {!orgOnly && !org && collaborationAvailable.data ? (
                <div className="flex items-center gap-3.5 rounded-[14px] bg-overlay px-3.5 py-3">
                  <div className="min-w-0 flex-1">
                    <p id="new-crew-people" className="type-assistant-row-title text-foreground">{translateUi("Invite other people")}</p>
                    {collaboration ? (
                      <p id="new-crew-people-help" className="type-secondary text-muted-foreground">
                        {translateUi("Up to 16 people can join by invitation after creation. Everyone can read the full retained group history. Personal NyxBot cannot join.")}
                      </p>
                    ) : null}
                  </div>
                  <TunedSwitch
                    aria-labelledby="new-crew-people"
                    aria-describedby={collaboration ? "new-crew-people-help" : undefined}
                    checked={Boolean(collaboration)}
                    onCheckedChange={(checked) => {
                      form.setValue("collaboration", checked === true);
                      form.setValue("member_agent_ids", []);
                    }}
                  />
                </div>
              ) : null}
              {ownerMissing ? null : <FormField
                control={form.control}
                name="member_agent_ids"
                render={({ field }) => (
                  <FormItem className="space-y-0">
                    <AgentPicker
                      window
                      rows={pickerRows(agents.filter((agent) => org
                        ? agent.owner_kind === "org" && agent.owner_id === org
                        : !collaboration || agent.kind === "specialist"))}
                      value={field.value}
                      onChange={field.onChange}
                      footer={
                        <>
                          <span className="block">{translateUi(GROUP_ROUTING_COPY)}</span>
                          <FormMessage className="text-13" />
                        </>
                      }
                    />
                  </FormItem>
                )}
              />}
              {org ? (
                <GroupParticipantPicker org={org} value={people} onChange={(ids) => form.setValue("participant_user_ids", ids)} />
              ) : null}
              {error ? (
                <div role="alert" className="rounded-xl bg-stop-soft px-3.5 py-3 text-stop">
                  <p className="type-secondary-strong">{translateUi("Crew could not be created")}</p>
                  <p className="type-secondary">{translateUi(error)}</p>
                </div>
              ) : null}
            </DialogBody>
            <GroupedDialogActions
              intent="create"
              label={translateUi("new crew")}
              dirty={form.formState.isDirty}
              pending={create.isPending}
              disabled={!form.formState.isValid || ownerMissing}
              save={() => form.handleSubmit(submit)()}
              discard={() => {
                form.reset();
                setError(undefined);
              }}
              saveLabel={translateUi("Create crew")}
            />
          </form>
        </Form>
      </GroupedDialogContent>
    </GroupedDialog>
  );
}

/** Rename a group, change its agents, or delete it. */
export function GroupSettingsDialog({
  group,
  agents,
  open,
  onOpenChange,
  onDeleted,
}: {
  readonly group: AssistantGroup;
  readonly agents: readonly AssistantAgent[];
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onDeleted: () => void;
}) {
  useUiTranslation();
  const update = useUpdateNyxBotGroup();
  const org = group.owner?.type === "org" ? group.owner.id : undefined;
  const canManage = !org || group.your_role === "creator" || group.your_role === "admin";
  const remove = useDeleteNyxBotGroup();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [error, setError] = useState<string>();
  const liveAgentIds = new Set(
    agents.filter((agent) => agent.status !== "destroyed" && agent.can_use !== false).map((agent) => agent.id),
  );
  const alive = (member: AssistantGroup["members"][number]) =>
    !member.destroyed && !member.unavailable && (!agents.length || liveAgentIds.has(member.id));
  // Members that are gone leave on the next save (the server refuses them).
  const goneMembers = group.members.some((member) => !alive(member));
  const form = useAppForm<AssistantGroupForm>({
    mode: "onChange",
    resolver: zodResolver(assistantGroupFormSchema),
    defaultValues: {
      name: group.name,
      participant_user_ids: group.participants?.map((person) => person.id),
      lead_agent_id: org ? group.lead_agent_id : undefined,
      member_agent_ids: group.members.filter(alive).map((member) => member.id),
    },
  });
  const members = form.watch("member_agent_ids");
  const busy = update.isPending || remove.isPending;
  usePagePushBack(open);
  const changes = () => describeChanges({ ...form.formState.defaultValues, member_agent_ids: group.members.map((member) => member.id) }, form.getValues(), [
    { key: "name", label: "Name" },
    { key: "member_agent_ids", label: "Agents", list: (value) => changeList(value).map((id) => { const agent = agents.find((agent) => agent.id === id); return agent ? agentTitle(agent) : group.members.find((member) => member.id === id)?.name || "Unavailable agent"; }) },
    { key: "participant_user_ids", label: "People", list: (value) => changeList(value).map((id) => { const person = group.participants?.find((person) => person.id === id); return person?.display_name || person?.handle || id; }) },
    { key: "lead_agent_id", label: "Lead agent", format: (value) => agents.find((agent) => agent.id === value)?.name || String(value || "None") },
  ]);

  async function save(values: AssistantGroupForm) {
    setError(undefined);
    const dirty = form.formState.dirtyFields;
    try {
      await update.mutateAsync({
        id: group.id,
        ...(dirty.name ? { name: values.name } : {}),
        ...(org && dirty.participant_user_ids ? { participant_user_ids: values.participant_user_ids } : {}),
        ...(org && dirty.lead_agent_id ? { lead_agent_id: values.lead_agent_id } : {}),
        ...(dirty.member_agent_ids || goneMembers
          ? { member_agent_ids: values.member_agent_ids }
          : {}),
      });
      form.reset(values);
      onOpenChange(false);
      return true;
    } catch (cause) {
      setError(errorMessage(cause, translateUi("Could not save the group. Try again.")));
      return false;
    }
  }

  const submitSettings = form.handleSubmit(save);
  async function saveSettings() {
    await submitSettings();
  }

  async function leaveGroup() {
    try {
      await update.mutateAsync({ id: group.id, leave: true });
      onDeleted();
    } catch (cause) { setError(errorMessage(cause, translateUi("Could not leave the group."))); }
  }

  async function deleteGroup() {
    setError(undefined);
    try {
      await remove.mutateAsync(group.id);
      setConfirmDelete(false);
      onDeleted();
    } catch (cause) {
      setError(errorMessage(cause, translateUi("Could not delete the group. Try again.")));
    }
  }

  return (
    <>
      <GroupedDialog
        open={open}
        onOpenChange={(next) => {
          if (!busy) onOpenChange(next);
        }}
      >
        <GroupedDialogContent scrollMode="body" className={CREW_WINDOW}>
          <div className="shrink-0 pr-10 pb-1.5 md:px-5 md:pt-5 md:pr-14">
            <DialogPrimitive.Title className="type-assistant-dialog-title text-foreground">
              {translateUi("Group settings")}
            </DialogPrimitive.Title>
            <DialogPrimitive.Description className="mt-1.5 type-body text-muted-foreground">
              {translateUi("Rename it, change its agents, or delete it.")}
            </DialogPrimitive.Description>
          </div>
          <Form {...form}>
            <form
              aria-label={translateUi("Group settings")}
              noValidate
              onSubmit={submitSettings}
            >
              <DialogBody className="space-y-5 pt-4 pb-[18px] md:px-5">
                {org ? (
                  <GroupedList
                    title={translateUi("Ownership")}
                    footer={
                      canManage
                        ? translateUi("You can manage this group.")
                        : translateUi("Only the creator and participating Admins manage this group.")
                    }
                  >
                    <GroupedRow title={group.owner?.name} />
                  </GroupedList>
                ) : null}
                <fieldset disabled={!canManage} className="min-w-0 space-y-5">
                  <GroupFields
                    form={form}
                    rows={pickerRows(agents.filter((agent) => org ? agent.owner_id === org : true), group)}
                    memberFooter={!org ? (
                      <p>{translateUi("Removing an agent stops its crew work and deletes its private crew thread. Re-adding starts a new thread. Published crew messages stay.")}</p>
                    ) : undefined}
                  />
                  {org ? (
                    <>
                      <GroupParticipantPicker org={org} value={form.watch("participant_user_ids") ?? []} onChange={(ids) => form.setValue("participant_user_ids", ids)} />
                      <div>
                        <Label htmlFor="group-lead" data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Lead agent")}</Label>
                        <Select value={form.watch("lead_agent_id")} onValueChange={(id) => form.setValue("lead_agent_id", id)}>
                          <FieldSelectTrigger id="group-lead" className="h-11 rounded-[12px] border-line-strong bg-field px-3 py-0 text-foreground focus-visible:border-violet focus-visible:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)]"><SelectValue /></FieldSelectTrigger>
                          <SelectContent>{agents.filter((agent) => members.includes(agent.id)).map((agent) => <SelectItem key={agent.id} value={agent.id}>{agentTitle(agent)}</SelectItem>)}</SelectContent>
                        </Select>
                      </div>
                    </>
                  ) : null}
                </fieldset>
                {goneMembers && !form.formState.isDirty && canManage && (
                  <GroupedList
                    title={translateUi("Unavailable agents")}
                    footer={translateUi("Unavailable agents will be removed on the next save.")}
                  >
                    <ChangeReview entries={[{ label: "group settings", dirty: true, changes, save: saveSettings, discard: () => {} }]} disabled={busy || !members.length} save={async () => {
                      const saved = await submitSettings();
                      return saved ? ["group settings"] : [];
                    }}>{(review) => <GroupedRow asChild interactive>
                      <button
                        type="button"
                        disabled={busy || !members.length}
                        onClick={review}
                      >{translateUi("Remove unavailable agents")}</button>
                    </GroupedRow>}</ChangeReview>
                  </GroupedList>
                )}
                <section aria-labelledby="group-actions-label">
                  <h3 id="group-actions-label" className="mb-2 type-assistant-row-title text-foreground">{translateUi("Group actions")}</h3>
                  <div className="flex flex-wrap gap-2">
                    {org && (
                      <AssistantButton type="button" variant="deny" disabled={busy} onClick={() => void leaveGroup()}>
                        {translateUi("Leave group")}
                      </AssistantButton>
                    )}
                    {canManage && (
                      <AssistantButton
                        type="button"
                        variant="deny"
                        disabled={busy}
                        onClick={() => {
                          setError(undefined);
                          setConfirmDelete(true);
                        }}
                      >{translateUi("Delete")}</AssistantButton>
                    )}
                  </div>
                  {org && (
                    <p className="mt-2 type-secondary text-faint">{translateUi("The creator or a participating Admin must remain. Leaving as the last participant deletes the group. Wait for your running turns to finish before leaving or being removed.")}</p>
                  )}
                  {canManage && (
                    <p className="mt-2 type-secondary text-faint">{translateUi("Delete removes the group and its messages. Your agents and their own threads stay.")}</p>
                  )}
                </section>
                {error ? (
                  <div role="alert" className="rounded-xl bg-stop-soft px-3.5 py-3 text-stop">
                    <p className="type-secondary-strong">{translateUi("Group could not be saved")}</p>
                    <p className="type-secondary">{translateUi(error)}</p>
                  </div>
                ) : null}
              </DialogBody>
              <GroupedDialogActions
                changes={changes}
                label={translateUi("group settings")}
                dirty={form.formState.isDirty}
                pending={busy}
                disabled={!canManage || !form.formState.isValid}
                save={saveSettings}
                discard={() => {
                  form.reset();
                  setError(undefined);
                }}
                saveLabel={translateUi("Save")}
              />
            </form>
          </Form>
        </GroupedDialogContent>
      </GroupedDialog>
      <Dialog
        open={open && confirmDelete}
        onOpenChange={(next) => {
          if (!next && !remove.isPending) setConfirmDelete(false);
        }}
      >
        <DialogContent className="md:max-w-md">
          <DialogHeader>
            <DialogTitle>{translateUi("Delete ")}{group.name}?</DialogTitle>
            <DialogDescription>{translateUi("The group and its messages are deleted. This cannot be undone.")}</DialogDescription>
          </DialogHeader>
          {error ? (
            <p role="alert" className="text-14 text-destructive">
              {translateUi(error)}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              variant="ghost"
              disabled={remove.isPending}
              onClick={() => setConfirmDelete(false)}
            >{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              isLoading={remove.isPending}
              onClick={() => void deleteGroup()}
            >{translateUi("Delete group")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
