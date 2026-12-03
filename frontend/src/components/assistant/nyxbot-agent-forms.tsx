import { NyxBotPricing } from "./nyxbot-pricing";
import { restorePanelFocus } from "@/lib/assistant/panel-focus";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { usePlatformModels } from "@/hooks/use-platform-models";
import { Label } from "@/components/ui/label";
import { useDrawerSearchEntries } from "@/lib/drawer-search";
import { flushSync } from "react-dom";
import { useEffect, useRef, useState } from "react";
import { useOrgs } from "@/hooks/use-orgs";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";
import { zodResolver } from "@hookform/resolvers/zod";
import { Check } from "lucide-react";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
  GroupedFooter,
} from "@/components/ui/grouped-list";
import {
  DialogBody,
  DialogDescription,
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
  GroupedSelectTrigger as SelectTrigger,
  GroupedTextarea,
} from "@/components/ui/grouped-list";
import {
  GroupedField,
  GroupedLabel,
  GroupedDescription,
  GroupedMessage,
} from "@/components/ui/grouped-fields";
import {
  GroupedDialog,
  GroupedDialogContent,
} from "@/components/ui/grouped-dialog";
import { GroupedDialogActions } from "@/components/ui/grouped-form";
import { Switch } from "@/components/ui/switch";
import { MachineGrantPicker } from "./machine-grant-picker";
import { useAgentGrantServices } from "@/hooks/use-agent-grant-services";
import { useCreateNyxBotAgent, useNyxBotAgents, useNyxBotOrgLimits } from "@/hooks/use-nyxbot-agents";
import { useAuthStore } from "@/stores/auth-store";
import { ACCOUNT_PANEL_KEYS } from "@/lib/assistant/account-panel-search";
import { useAccountPanel } from "@/hooks/use-account-panel";
import {
  ASSISTANT_AGENT_DISPLAY_NAME_MAX,
  ASSISTANT_AGENT_PERSONA_MAX,
  assistantAgentCreateSchema,
  type AssistantAgentCreate,
} from "@/schemas/assistant-nyxagent";

export const PERSONA_HINT = "e.g. warm, concise, uses emoji sparingly";

export const TEXTAREA_CLASS =
  "min-h-20 w-full rounded-lg border border-input bg-transparent px-3 py-1.5 text-14 text-foreground placeholder:text-text-tertiary focus-visible:border-input-focus focus-visible:outline-none aria-invalid:border-destructive";

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * Pick the connected services an agent may use, by slug. Slugs already
 * granted but no longer connected stay listed so they can be removed.
 */
export function ServiceGrantPicker({
  value,
  onChange,
  disabled,
  footer,
  org,
}: {
  readonly org?: string;
  readonly value: readonly string[];
  readonly onChange: (slugs: string[]) => void;
  readonly disabled?: boolean;
  readonly footer?: React.ReactNode;
}) {
  useUiTranslation();
  const keys = useAgentGrantServices(org);
  const models = usePlatformModels();
  const [search, setSearch] = useState("");
  const inventory = (keys.data ?? []).map((service) => ({
    slug: org ? service.id : service.slug,
    label: service.label,
    unavailable: service.executable ? undefined : "credential or node unavailable",
  }));
  inventory.push(...(models.data?.pages.flatMap((page) => page.models.map((model) => ({
    slug: model.id, label: model.display_name, unavailable: undefined,
  }))) ?? []));
  const services = [
    ...new Map(inventory.map((service) => [service.slug, service])).values(),
  ];
  const known = new Set(services.map((service) => service.slug));
  const rows = [
    ...services,
    ...value.filter((slug) => !known.has(slug)).map((slug) => ({ slug, label: slug, unavailable: undefined })),
  ];
  useDrawerSearchEntries(keys.isPending ? [] : rows.map((service) => ({
    id: `service-${service.slug}`, title: service.label, breadcrumb: `${translateUi("Access")} › ${translateUi("Services")} › ${service.slug}`,
    keywords: `${service.slug} ${value.includes(service.slug) ? "Granted" : "Available"}`,
    reveal: () => setSearch(""),
  })));
  function toggle(slug: string, checked: boolean) {
    onChange(checked ? [...value, slug] : value.filter((item) => item !== slug));
  }
  if (keys.isPending) {
    return (
      <GroupedList title={translateUi("Services")} footer={footer}>
        <GroupedRow title={translateUi("Loading your services...")} />
      </GroupedList>
    );
  }
  if (!rows.length) {
    return (
      <GroupedList title={translateUi("Services")} footer={
        <>
          {footer}
          <p>{translateUi("You have no connected services yet. Connect a service first, then grant it here; the agent uses only what you grant.")}</p>
        </>
      }>
        <GroupedRow title={translateUi("No connected services")} />
      </GroupedList>
    );
  }
  return (
    <GroupedList
      title={translateUi("Services")}
      footer={
        <>
          {footer}
          <NyxBotPricing />
          {models.hasNextPage && <Button type="button" variant="ghost" disabled={models.isFetchingNextPage} onClick={() => void models.fetchNextPage()}>{translateUi("More platform models")}</Button>}
          {keys.error ? (
            <span role="alert" className="text-destructive">{translateUi("Could not refresh services. Your selections are kept.")}</span>
          ) : null}
        </>
      }
    >
      {rows.length > 8 ? (
        <GroupedRow>
          <GroupedInput
            aria-label={translateUi("Search services")}
            placeholder={translateUi("Search services")}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </GroupedRow>
      ) : null}
      <div
        role="group"
        aria-label={translateUi("Services")}
        className={
          rows.length > 12
            ? "assistant-scrollbar max-h-80 overflow-y-auto"
            : undefined
        }
      >
        {rows
          .filter((service) =>
            `${service.label} ${service.slug}`
              .toLowerCase()
              .includes(search.toLowerCase()),
          )
          .map((service) => (
            <GroupedRow data-drawer-search-target={`service-${service.slug}`} key={service.slug} asChild interactive>
              <button
                type="button"
                role="checkbox"
                aria-checked={value.includes(service.slug)}
                disabled={disabled}
                onClick={() =>
                  toggle(service.slug, !value.includes(service.slug))
                }
              >
                <span className="min-w-0 flex-1 break-words text-foreground">
                  {service.label}
                  <span className="mt-0.5 block font-mono type-secondary text-text-tertiary">
                    {service.slug}
                  </span>
                  {service.unavailable ? (
                    <span className="mt-0.5 block type-secondary text-warning">{translateUi("Currently not executable (")}{service.unavailable}).
                    </span>
                  ) : null}
                </span>
                <Check
                  aria-hidden
                  className={
                    value.includes(service.slug)
                      ? "size-[1.125em] shrink-0 text-current"
                      : "invisible size-[1.125em] shrink-0"
                  }
                />
              </button>
            </GroupedRow>
          ))}
        {search &&
        !rows.some((service) =>
          `${service.label} ${service.slug}`
            .toLowerCase()
            .includes(search.toLowerCase()),
        ) ? (
          <GroupedRow title={translateUi("No matching services")} />
        ) : null}
      </div>
    </GroupedList>
  );
}

/** Organizations the person may create agents for. */
function useWritableOrgs() {
  const orgs = useOrgs();
  return (orgs.data ?? []).filter((org) =>
    ["admin", "member", "owner"].includes(org.your_role),
  );
}

function AgentOwnerPicker({
  value,
  onChange,
}: {
  readonly value?: string;
  readonly onChange: (id: string | undefined) => void;
}) {
  useUiTranslation();
  const writable = useWritableOrgs();
  return (
    <GroupedList
      footer={
        value
          ? translateUi("Admins and Members maintain this agent. Each member has private chats; memory is shared.")
          : undefined
      }
    >
      <GroupedRow>
        <Label className="flex-1" htmlFor="agent-owner">{translateUi("Ownership")}</Label>
        <Select
          value={value ?? "personal"}
          onValueChange={(id) => onChange(id === "personal" ? undefined : id)}
        >
          <SelectTrigger id="agent-owner">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="personal">{translateUi("Personal")}</SelectItem>
            {writable.map((org) => (
              <SelectItem key={org.id} value={org.id}>
                {org.display_name ?? org.slug}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </GroupedRow>
    </GroupedList>
  );
}

function ChangeLimitAction({organization,onOpen}: {readonly organization:boolean;readonly onOpen:()=>void}) {
  const panel = useAccountPanel();
  return <Button type="button" variant="link" className="h-auto px-0 py-1" onClick={(event) => {
    onOpen();
    void panel.open("nyxbot", {panelTab:organization ? "tasks/organizations" : "tasks"}, event.currentTarget);
  }}>{translateUi("Change limit")}</Button>;
}

/** Create a specialist: its name, role and starting grants. */
export function NewAgentDialog({
  owner = "personal",
  onClose,
  returnFocus,
  onCreated,
}: {
  /** "org" starts on the first organization the person can create agents for. */
  readonly owner?: "personal" | "org";
  readonly onClose: () => void;
  readonly returnFocus?: HTMLElement | null;
  readonly onCreated: (created: {
    id: string;
    home_conversation_id: string;
  }) => void;
}) {
  useUiTranslation();
  const create = useCreateNyxBotAgent();
  const actorId = useAuthStore((state) => state.user?.id);
  const created = useRef(false);
  const orgAgentsEnabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const form = useAppForm<AssistantAgentCreate>({
    mode: "onChange",
    resolver: zodResolver(assistantAgentCreateSchema),
    defaultValues: {
      name: "",
      display_name: "",
      description: "",
      persona: "",
      services: [],
      account_read: false,
    },
  });
  const [error, setError] = useState<string>();
  const [limitSettingsVisited, setLimitSettingsVisited] = useState(false);
  const org = form.watch("org");
  const agents = useNyxBotAgents(true, { refetchOnMount: "always" });
  const orgLimits = useNyxBotOrgLimits(orgAgentsEnabled);
  const selectedLimit = orgLimits.data?.organizations.find((entry) => entry.org_id === org);
  const personalLive = agents.data?.agents.filter((agent) => agent.kind === "specialist" && !agent.destroyed_at && !agent.share_role && agent.owner_kind !== "org" && (!agent.owner_id || agent.owner_id === actorId)).length;
  const live = org ? selectedLimit?.live_specialists : personalLive;
  const limit = org ? selectedLimit?.max_live_subagents : agents.data?.limits.max_live_subagents;
  const atLimit = live !== undefined && limit !== undefined && live >= limit;

  const firstOrg = useWritableOrgs()[0]?.id;
  // Organizations may still be loading when the dialog opens; preselect once known.
  useEffect(() => {
    if (owner !== "org" || !orgAgentsEnabled || !firstOrg || form.getValues("org")) return;
    form.setValue("org", firstOrg, { shouldDirty: false, shouldTouch: false });
  }, [firstOrg, form, orgAgentsEnabled, owner]);

  async function submit(values: AssistantAgentCreate) {
    if (atLimit) return;
    setError(undefined);
    try {
      const agent = await create.mutateAsync(values);
      flushSync(() => form.reset(values));
      created.current = true;
      onCreated(agent);
    } catch (cause) {
      setError(errorMessage(cause, translateUi("Could not create the agent. Try again.")));
    }
  }

  return (
    <GroupedDialog
      open
      retainedSearchKeys={ACCOUNT_PANEL_KEYS}
      onOpenChange={(open) => {
        if (!open && !create.isPending) onClose();
      }}
    >
      <GroupedDialogContent
        data-retains-account-panels=""
        onCloseAutoFocus={event => {
          if (created.current) {
            event.preventDefault();
          } else if (returnFocus) {
            event.preventDefault();
            restorePanelFocus(returnFocus);
          }
        }}
        scrollMode="body"
        className="md:max-w-lg"
      >
        <DialogHeader className="shrink-0 pr-6">
          <DialogTitle>{translateUi("New agent")}</DialogTitle>
          <DialogDescription>{translateUi("A specialist keeps its own memory and threads and uses only the services you grant here. When you talk to it directly it handles the work itself and tells you what it is missing; you add grants in its details.")}</DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form noValidate onSubmit={event => void form.handleSubmit(submit)(event)}>
            <DialogBody className="space-y-6 pb-4">
              {orgAgentsEnabled ? (
                <AgentOwnerPicker
                  value={org}
                  onChange={(id) => {
                    form.setValue("org", id);
                    form.setValue("services", []);
                    form.setValue("machines", []);
                    form.setValue("logins", []);
                    form.setValue("account_read", false);
                  }}
                />
              ) : (
                <GroupedList title={translateUi("Ownership")}>
                  <GroupedRow title={translateUi("Personal")} />
                  <GroupedFooter>{translateUi("Organization agents are not enabled yet.")}</GroupedFooter>
                </GroupedList>
              )}
              {live !== undefined && limit !== undefined && <GroupedList>
                <GroupedRow title={translateUi("Live specialists: {{live}} of {{limit}}", {live,limit})} />
                {(atLimit || limitSettingsVisited) && <GroupedFooter>
                  <div className="space-y-1">
                    {atLimit && <p role="alert" className="text-warning">{translateUi("The live-specialist limit has been reached. Reuse or destroy a specialist, or raise the limit.")}</p>}
                    {org && !selectedLimit?.can_edit
                      ? atLimit && <p>{translateUi("Ask an organization admin to raise it.")}</p>
                      : <ChangeLimitAction organization={Boolean(org)} onOpen={() => setLimitSettingsVisited(true)} />}
                  </div>
                </GroupedFooter>}
              </GroupedList>}
              <GroupedList title={translateUi("Profile")}>
                <FormField
                  control={form.control}
                  name="name"
                  render={({ field }) => (
                    <GroupedField>
                      <GroupedLabel>{translateUi("Name")}</GroupedLabel>
                      <FormControl>
                        <GroupedInput
                          placeholder={translateUi("researcher")}
                          autoComplete="off"
                          maxLength={32}
                          {...field}
                          onChange={(event) => field.onChange(event.target.value.toLowerCase())
                          }
                        />
                      </FormControl>
                      <GroupedDescription className="text-13">{translateUi("The @handle: lowercase letters, digits and hyphens.")}</GroupedDescription>
                      <GroupedMessage />
                    </GroupedField>
                  )}
                />
                <FormField
                  control={form.control}
                  name="display_name"
                  render={({ field }) => (
                    <GroupedField>
                      <GroupedLabel>{translateUi("Display name")}{" "}
                        <span className="text-text-tertiary">{translateUi("(optional)")}</span>
                      </GroupedLabel>
                      <FormControl>
                        <GroupedInput
                          placeholder={translateUi("Luna")}
                          autoComplete="off"
                          maxLength={ASSISTANT_AGENT_DISPLAY_NAME_MAX}
                          {...field}
                        />
                      </FormControl>
                      <GroupedDescription className="text-13">{translateUi("Shown instead of the @handle.")}</GroupedDescription>
                      <GroupedMessage />
                    </GroupedField>
                  )}
                />
                <FormField
                  control={form.control}
                  name="description"
                  render={({ field }) => (
                    <GroupedField>
                      <GroupedLabel>{translateUi("Role")}</GroupedLabel>
                      <FormControl>
                        <GroupedTextarea
                          maxLength={2048}
                          placeholder={translateUi("Tracks open GitHub issues and reports the urgent ones.")}
                          {...field}
                        />
                      </FormControl>
                      <GroupedMessage />
                    </GroupedField>
                  )}
                />
                <FormField
                  control={form.control}
                  name="persona"
                  render={({ field }) => (
                    <GroupedField>
                      <GroupedLabel>{translateUi("Persona")}{" "}
                        <span className="text-text-tertiary">{translateUi("(optional)")}</span>
                      </GroupedLabel>
                      <FormControl>
                        <GroupedTextarea
                          maxLength={ASSISTANT_AGENT_PERSONA_MAX}
                          placeholder={PERSONA_HINT}
                          {...field}
                        />
                      </FormControl>
                      <GroupedDescription className="text-13">{translateUi("Personality and tone only; it never changes what the agent may do.")}</GroupedDescription>
                      <GroupedMessage />
                    </GroupedField>
                  )}
                />
              </GroupedList>
              <FormField
                control={form.control}
                name="services"
                render={({ field }) => (
                  <FormItem>
                    <ServiceGrantPicker
                      footer={<FormMessage className="text-13" />}
                      org={org}
                      value={field.value}
                      onChange={field.onChange}
                    />
                  </FormItem>
                )}
              />
              {(
                ["machines", ...(org ? [] : ["logins"])] as (
                  | "machines"
                  | "logins"
                )[]
              ).map((kind) => (
                <FormField
                  key={kind}
                  control={form.control}
                  name={kind}
                  render={({ field }) => (
                    <FormItem>
                      <MachineGrantPicker
                        org={org}
                        kind={kind}
                        value={field.value ?? []}
                        onChange={field.onChange}
                        disabled={create.isPending}
                        footer={<FormMessage className="text-13" />}
                      />
                    </FormItem>
                  )}
                />
              ))}
              {!org ? (
                <FormField
                  control={form.control}
                  name="account_read"
                  render={({ field }) => (
                    <GroupedList title={translateUi("Account access")}>
                      <GroupedField inline>
                        <div className="min-w-0 flex-1">
                          <FormLabel>{translateUi("Read my account")}</FormLabel>
                          <GroupedDescription>{translateUi("Lets it look up your keys, services and nodes. It can never change or delete them.")}</GroupedDescription>
                        </div>
                        <FormControl>
                          <Switch checked={field.value} onCheckedChange={field.onChange} />
                        </FormControl>
                      </GroupedField>
                    </GroupedList>
                  )}
                />
              ) : null}
              {error ? (
                <GroupedList
                  footer={
                    <p role="alert" className="text-destructive">
                      {translateUi(error)}
                    </p>
                  }
                >
                  <GroupedRow title={translateUi("Agent could not be created")} />
                </GroupedList>
              ) : null}
            </DialogBody>
            <GroupedDialogActions
              intent="create"
              label={translateUi("new agent")}
              dirty={form.formState.isDirty}
              pending={create.isPending}
              disabled={!form.formState.isValid || atLimit}
              save={() => form.handleSubmit(submit)()}
              discard={() => {
                form.reset();
                setError(undefined);
              }}
              saveLabel={translateUi("Create agent")}
            />
          </form>
        </Form>
      </GroupedDialogContent>
    </GroupedDialog>
  );
}
