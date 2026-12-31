import { NyxBotPricing } from "./nyxbot-pricing";
import { restorePanelFocus } from "@/lib/assistant/panel-focus";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { usePlatformModels } from "@/hooks/use-platform-models";
import { Label } from "@/components/ui/label";
import { useDrawerSearchEntries } from "@/lib/drawer-search";
import { flushSync } from "react-dom";
import { useEffect, useId, useRef, useState } from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { useWritableOrgs } from "@/hooks/use-writable-orgs";
import { Link } from "@tanstack/react-router";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { zodResolver } from "@hookform/resolvers/zod";
import { Bot, Check, ChevronRight, KeyRound } from "lucide-react";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
  GroupedFooter,
} from "@/components/ui/grouped-list";
import { DialogBody, DialogClose } from "@/components/ui/dialog";
import {
  Form,
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import {
  GroupedDecisionDraft,
  GroupedDialog,
  GroupedDialogContent,
} from "@/components/ui/grouped-dialog";
import { AssistantButton } from "@/components/assistant/ui/button";
import { TunedSwitch } from "@/components/assistant/ui/tuned-switch";
import { ASSISTANT_FIELD, GrantPills } from "./grant-pills";
import { useMachineGrantRows } from "./machine-grant-picker";
import { useAgentGrantServices } from "@/hooks/use-agent-grant-services";
import { agentInitials } from "@/lib/assistant/nyxbot-avatar";
import { cn } from "@/lib/utils";
import {
  nyxBotOf, useChangeNyxAgentModel, useCreateNyxBotAgent, useNyxAgentModels,
  useNyxBotAgents, useNyxBotOrgLimits, useUpdateNyxBotAgent,
} from "@/hooks/use-nyxbot-agents";
import { ModelSelect, modelOptions } from "./nyxbot-access-controls";
import { reasoningOptions } from "./reasoning-options";
import { ReasoningSelect } from "./reasoning-select";
import { OwnModels } from "./own-models";
import { useAuthStore } from "@/stores/auth-store";
import { ACCOUNT_PANEL_KEYS } from "@/lib/assistant/account-panel-search";
import { useAccountPanel } from "@/hooks/use-account-panel";
import {
  ASSISTANT_AGENT_DISPLAY_NAME_MAX,
  ASSISTANT_AGENT_PERSONA_MAX,
  assistantAgentCreateSchema,
  type AssistantAgentCreate,
} from "@/schemas/assistant-nyxagent";
import { ASSISTANT_SELECT } from "./ui/menu-motion";

export const PERSONA_HINT = "e.g. warm, concise, uses emoji sparingly";

export const TEXTAREA_CLASS =
  "min-h-20 w-full rounded-lg border border-input bg-transparent px-3 py-1.5 text-14 text-foreground placeholder:text-text-tertiary focus-visible:border-input-focus focus-visible:outline-none aria-invalid:border-destructive";

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

interface ServiceGrantRow {
  readonly slug: string;
  readonly label: string;
  readonly unavailable: string | undefined;
  /** Catalog slug for the brand glyph; platform models have none. */
  readonly catalogSlug?: string;
  readonly iconUrl?: string;
}

/**
 * The services and platform models a specialist may be granted, by slug.
 * Slugs already granted but no longer connected stay listed so they can be
 * removed.
 */
export function useServiceGrantRows(value: readonly string[], org?: string) {
  const keys = useAgentGrantServices(org);
  const models = usePlatformModels();
  const inventory: ServiceGrantRow[] = (keys.data ?? []).map((service) => ({
    slug: org ? service.id : service.slug,
    label: service.label,
    unavailable: service.executable ? undefined : "credential or node unavailable",
    catalogSlug: service.catalog_slug ?? service.slug,
    iconUrl: service.icon_url,
  }));
  inventory.push(...(models.data?.pages.flatMap((page) => page.models.map((model) => ({
    slug: model.id, label: model.display_name, unavailable: undefined,
  }))) ?? []));
  const services = [
    ...new Map(inventory.map((service) => [service.slug, service])).values(),
  ];
  const known = new Set(services.map((service) => service.slug));
  const rows: ServiceGrantRow[] = [
    ...services,
    ...value.filter((slug) => !known.has(slug)).map((slug) => ({ slug, label: slug, unavailable: undefined })),
  ];
  return { keys, models, rows };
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
  const { keys, models, rows } = useServiceGrantRows(value, org);
  const [search, setSearch] = useState("");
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

/**
 * The @handle a name turns into: lowercase letters, digits and hyphens,
 * starting with a letter or digit, at most 32 characters ("Luna Bot" ->
 * "luna-bot"). Accents are dropped; a name with no usable letters gives "".
 */
export function handleFromName(name: string): string {
  return name
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+/, "")
    .slice(0, 32)
    .replace(/-+$/, "");
}

/**
 * The element to return focus to when the window closes. A menu item that
 * opened it is gone by then, so its menu's trigger stands in for it.
 */
function captureOpener(): HTMLElement | null {
  const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const menu = active?.closest<HTMLElement>('[role="menu"]');
  if (!menu?.id) return active;
  const trigger = Array.from(document.querySelectorAll<HTMLElement>("[aria-controls]")).find(
    (element) => element.getAttribute("aria-controls") === menu.id,
  );
  return trigger ?? active;
}

/**
 * The face beside Name. A specialist's face is drawn from its id, which the
 * server assigns on create, so the preview shows the name's initials instead
 * of a face that would change once the agent exists.
 */
function NameFace({ name }: { readonly name: string }) {
  const trimmed = name.trim();
  return (
    <span
      aria-hidden
      className="flex size-14 shrink-0 select-none items-center justify-center rounded-full bg-violet type-avatar-initials-header text-white"
    >
      {trimmed ? agentInitials(trimmed) : <Bot className="size-6" />}
    </span>
  );
}

function ServiceGrantPills({
  org,
  modelGrant,
  value,
  onChange,
  disabled,
  footer,
}: {
  readonly org?: string;
  readonly modelGrant?: { id: string; label: string };
  readonly value: readonly string[];
  readonly onChange: (slugs: string[]) => void;
  readonly disabled?: boolean;
  readonly footer?: React.ReactNode;
}) {
  useUiTranslation();
  const { keys, models, rows } = useServiceGrantRows(value, org);
  const required = modelGrant && (keys.data?.find((app) => app.id === modelGrant.id)?.slug ?? modelGrant.id);
  const selected = required && !value.includes(required) ? [...value, required] : value;
  const choices: ServiceGrantRow[] = required && modelGrant && !rows.some((row) => row.slug === required)
    ? [...rows, { slug: required, label: modelGrant.label, unavailable: undefined }] : rows;
  return (
    <GrantPills
      label={translateUi("Apps it can use")}
      rows={choices.map((row) => ({
        id: row.slug,
        required: row.slug === required,
        label: row.label,
        iconSlug: row.catalogSlug,
        iconUrl: row.iconUrl,
        unavailable: row.unavailable,
      }))}
      value={selected}
      onChange={(next) => onChange(next.filter((id) => id !== required || value.includes(id)))}
      disabled={disabled}
      pending={keys.isPending}
      pendingText={translateUi("Loading your apps...")}
      emptyText={translateUi("You have no connected apps yet. Connect an app first, then pick it here; the agent uses only the apps you pick.")}
      failed={Boolean(keys.error)}
      searchLabel={translateUi("Search apps")}
      moreLabel={translateUi("More apps")}
      footer={
        <>
          <NyxBotPricing />
          {models.hasNextPage ? (
            <AssistantButton
              variant="text"
              className="-ml-[9px] mt-1.5"
              disabled={models.isFetchingNextPage}
              onClick={() => void models.fetchNextPage()}
            >
              {translateUi("More platform models")}
            </AssistantButton>
          ) : null}
          {keys.error ? (
            <p role="alert" className="mt-2 type-secondary text-stop">
              {translateUi("Could not refresh apps. Your selections are kept.")}
            </p>
          ) : null}
          {footer}
        </>
      }
    />
  );
}

function MachineGrantPills({
  kind,
  org,
  value,
  onChange,
  disabled,
  footer,
}: {
  readonly kind: "machines" | "logins";
  readonly org?: string;
  readonly value: readonly string[];
  readonly onChange: (ids: string[]) => void;
  readonly disabled?: boolean;
  readonly footer?: React.ReactNode;
}) {
  useUiTranslation();
  const { rows, availableRows, inventory, error, pending } = useMachineGrantRows(kind, value, org);
  const machines = kind === "machines";
  return (
    <GrantPills
      label={machines ? translateUi("Machines it can use") : translateUi("Saved logins it can use")}
      rows={rows}
      value={value}
      onChange={onChange}
      disabled={disabled}
      pending={pending}
      pendingText={machines ? translateUi("Loading your machines...") : translateUi("Loading your saved logins...")}
      failed={Boolean(error)}
      emptyText={
        machines
          ? translateUi("None available. Pair a machine first, then grant it here.")
          : translateUi("None available. Save a login first, then grant it here.")
      }
      searchLabel={machines ? translateUi("Search machines") : translateUi("Search saved logins")}
      moreLabel={machines ? translateUi("More machines") : translateUi("More saved logins")}
      footer={
        <>
          {error ? (
            <div className="mt-2 space-y-2">
              <p role="alert" className="type-secondary text-stop">
                {translateUi(machines ? "Machines could not be loaded. Your selections are kept." : "Saved logins could not be loaded. Your selections are kept.")}
              </p>
              <AssistantButton variant="text" disabled={inventory.isFetching} onClick={() => void inventory.refetch()}>
                {translateUi("Retry")}
              </AssistantButton>
            </div>
          ) : null}
          {!pending && !error && !availableRows.length ? (
            <AssistantButton asChild variant="text" className="-ml-[9px] mt-1.5">
              {machines ? <Link to="/assistant/machines/new">{translateUi("Pair a machine")}</Link> : <Link to="/assistant/machines" search={{ tab: "logins" }}>{translateUi("Manage saved logins")}</Link>}
            </AssistantButton>
          ) : null}
          {footer}
        </>
      }
    />
  );
}

const SEGMENT =
  "assistant-ui h-[30px] cursor-pointer rounded-full px-3.5 transition-[background-color,color,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep motion-reduce:active:scale-100";

/** "Who it works for": Just me or one of the person's organizations. */
function AgentOwnerChoice({
  value,
  onChange,
}: {
  readonly value?: string;
  readonly onChange: (org: string | undefined) => void;
}) {
  useUiTranslation();
  const writable = useWritableOrgs();
  const labelId = useId();
  if (!writable.length) return null;
  return (
    <div>
      <span id={labelId} className="mb-2 block type-assistant-row-title text-foreground">
        {translateUi("Who it works for")}
      </span>
      <div
        role="group"
        aria-labelledby={labelId}
        className="inline-flex gap-0.5 rounded-full border border-line p-[3px]"
      >
        {(
          [
            [translateUi("Just me"), !value, () => onChange(undefined)],
            [translateUi("My organization"), Boolean(value), () => onChange(value ?? writable[0]!.id)],
          ] as const
        ).map(([text, pressed, choose]) => (
          <button
            key={text}
            type="button"
            aria-pressed={pressed}
            onClick={() => {
              if (!pressed) choose();
            }}
            className={cn(
              SEGMENT,
              pressed
                ? "bg-tint type-secondary-emphasis text-tint-foreground"
                : "type-secondary text-muted-foreground hover:bg-overlay hover:text-foreground",
            )}
          >
            {text}
          </button>
        ))}
      </div>
      {value ? (
        <div className="mt-3">
          <Label htmlFor="agent-owner" data-label-size="assistant" className="mb-2 block text-foreground">
            {translateUi("Organization")}
          </Label>
          <Select value={value} onValueChange={onChange}>
            <SelectTrigger
              id="agent-owner"
              className="h-11 rounded-[12px] border-line-strong bg-field px-3 py-0 text-foreground focus-visible:border-violet focus-visible:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)]"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent className={ASSISTANT_SELECT}>
              {writable.map((org) => (
                <SelectItem key={org.id} value={org.id}>
                  {org.display_name ?? org.slug}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ) : null}
      {value ? (
        <p className="mt-1.5 type-secondary text-faint">
          {translateUi("Admins and Members maintain this agent. Each member has private chats; memory is shared.")}
        </p>
      ) : null}
    </div>
  );
}

/*
 * The mockup's "dim to focus" backdrop for this window only: a 38 % dark tint
 * with no blur. The shared dialog overlay takes no class, so the tint reaches
 * it from the window itself (the overlay is the element portalled straight
 * before it). The page push-back is `usePagePushBack` below.
 */
const NEW_AGENT_SCRIM =
  "[[data-state]:has(+&)]:bg-[rgba(14,14,16,0.38)] [[data-state]:has(+&)]:backdrop-blur-none";

/**
 * The frame every assistant window shares (New agent, New crew): 540 px,
 * 18 px corners, the light page grey by day and the panel colour by night,
 * the dim-to-focus scrim and a small close button.
 */
export const ASSISTANT_WINDOW = cn(
          NEW_AGENT_SCRIM,
          "bg-[#F5F6F8] dark:bg-panel md:max-w-[540px] md:rounded-[18px] md:border-line md:p-0 md:shadow-[0_40px_80px_-30px_rgba(0,0,0,0.5)]",
          "[&>div]:gap-0",
          "[&>[data-icon-button]]:right-4 [&>[data-icon-button]]:size-7 [&>[data-icon-button]]:min-h-0 [&>[data-icon-button]]:min-w-0 [&>[data-icon-button]]:rounded-lg [&>[data-icon-button]]:text-muted-foreground [&>[data-icon-button]]:opacity-100 [&>[data-icon-button]]:transition-colors [&>[data-icon-button]]:focus-visible:outline-2 [&>[data-icon-button]]:focus-visible:outline-violet-deep [&>[data-icon-button]:hover]:bg-overlay [&>[data-icon-button]:hover]:text-foreground md:[&>[data-icon-button]]:top-5! md:[&>[data-icon-button]]:right-5",
);

/**
 * While the window is open the page behind eases back to 98.6 % (app.css,
 * `html[data-page-push]`). An attribute on <html> costs nothing per change,
 * where a `body:has()` rule would make the browser re-check the whole page on
 * every update. On close it eases back, then the attribute goes.
 */
export function usePagePushBack(active = true) {
  useEffect(() => {
    if (!active) return;
    const root = document.documentElement;
    root.dataset.pagePush = "open";
    return () => {
      root.dataset.pagePush = "closed";
      window.setTimeout(() => {
        if (root.dataset.pagePush === "closed") delete root.dataset.pagePush;
      }, 250);
    };
  }, [active]);
}

function ChangeLimitAction({organization,onOpen}: {readonly organization:boolean;readonly onOpen:()=>void}) {
  const panel = useAccountPanel();
  return <Button type="button" variant="link" className="h-auto px-0 py-1" onClick={(event) => {
    onOpen();
    void panel.open("nyxbot", {panelTab:organization ? "tasks/organizations" : "tasks"}, event.currentTarget);
  }}>{translateUi("Change limit")}</Button>;
}

/**
 * Create a specialist ("Calm form", DESIGN.md "New agent window"). The visible Name is the display name;
 * the @handle the API needs follows it until edited under More options.
 */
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
  const update = useUpdateNyxBotAgent();
  const changeHome = useChangeNyxAgentModel();
  const ownKeys = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  const [ownOpen, setOwnOpen] = useState(false);
  const [picked, setPicked] = useState<string>();
  const [effort, setEffort] = useState<string | null>();
  const [unfinished, setUnfinished] = useState<{
    agent: Awaited<ReturnType<typeof create.mutateAsync>>;
    model: string;
    effort?: string | null;
  }>();
  const pending = create.isPending || update.isPending || changeHome.isPending;
  const actorId = useAuthStore((state) => state.user?.id);
  const created = useRef(false);
  const orgAgentsEnabled = useFeature(FEATURE_FLAG.ORG_AGENTS);
  const form = useAppForm<AssistantAgentCreate>({
    mode: "onChange",
    resolver: zodResolver(assistantAgentCreateSchema),
    defaultValues: {
      org: undefined,
      name: "",
      display_name: "",
      description: "",
      persona: "",
      services: [],
      // Every field needs a default, or an untouched form counts as changed.
      machines: [],
      logins: [],
      account_read: false,
    },
  });
  const [error, setError] = useState<string>();
  const [handleEdited, setHandleEdited] = useState(false);
  const [moreOpen, setMoreOpen] = useState(false);
  usePagePushBack();
  const [opener] = useState(captureOpener);
  const nameInput = useRef<HTMLInputElement | null>(null);
  const ids = { access: useId(), accessHelp: useId(), more: useId() };
  const org = form.watch("org");
  const displayName = form.watch("display_name") ?? "";
  const handle = form.watch("name");
  const [limitSettingsVisited, setLimitSettingsVisited] = useState(false);
  const agents = useNyxBotAgents(true, { refetchOnMount: "always" });
  const models = useNyxAgentModels(ownKeys && !org);
  const providers = ownKeys && !org ? models.ownProviders : undefined;
  const parent = nyxBotOf(agents.data?.agents);
  const inherited = parent?.model;
  const model = picked ?? inherited ?? models.data?.find((row) => row.id === "auto")?.id ?? "nyxagent/chat";
  const connection = providers?.flatMap((provider) => provider.connections)
    .find((row) => row.models.some((choice) => choice.id === model));
  const personal = model.startsWith("nyxid/own-");
  const selected = modelOptions(models.data, model).find((row) => row.id === model);
  const reasoning = reasoningOptions(selected, effort === undefined ? parent?.reasoning_effort : effort);
  function pickModel(next: string) {
    setPicked(next);
    if (effort && !models.data?.find(row => row.id === next)?.supported_reasoning_efforts?.includes(effort)) {
      setEffort(undefined);
    }
  }
  const requiredGrant = providers && selected?.available && model.startsWith("nyxid/") && (!personal || connection)
    ? { id: connection?.id ?? model, label: connection?.label ?? selected.label } : undefined;
  const unavailable = Boolean(((picked || effort !== undefined) && !providers) || (providers && (
    agents.isPending || (personal && !connection) || !selected?.available
  )));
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
    // Where the form starts, not a change to review or discard.
    form.reset({ ...form.formState.defaultValues, org: firstOrg } as AssistantAgentCreate, { keepDirtyValues: true });
  }, [firstOrg, form, orgAgentsEnabled, owner]);

  function setOwner(next: string | undefined) {
    setPicked(undefined);
    setEffort(undefined);
    setOwnOpen(false);
    // Grants belong to an owner, so a new owner starts with none.
    form.setValue("org", next);
    form.setValue("services", []);
    form.setValue("machines", []);
    form.setValue("logins", []);
    form.setValue("account_read", false);
  }

  async function submit(values: AssistantAgentCreate) {
    if (pending || (!unfinished && (atLimit || unavailable))) return;
    setError(undefined);
    const display = values.display_name?.trim() ?? "";
    try {
      const result = unfinished?.agent ?? await create.mutateAsync({
        ...values,
        machines: values.machines?.length ? values.machines : undefined,
        logins: values.logins?.length ? values.logins : undefined,
        services: requiredGrant ? [...new Set([
          ...values.services.filter((slug) => slug !== connection?.label),
          requiredGrant.id,
        ])] : values.services,
        // A name that is already its handle needs no separate display name.
        display_name: display === values.name ? "" : display,
      });
      // Creation snapshots the parent preference into both the agent and its home.
      const selection = unfinished?.model ?? (providers && (picked || effort !== undefined) ? model : undefined);
      if (selection) {
        const chosen = unfinished ? unfinished.effort : effort;
        setUnfinished({ agent: result, model: selection, effort: chosen });
        await update.mutateAsync({ id: result.id, model: selection,
          ...(chosen !== undefined && { reasoning_effort: chosen }) });
        await changeHome.mutateAsync({ conversationId: result.home_conversation_id, model: selection, reasoningEffort: chosen });
      }
      created.current = true;
      flushSync(() => form.reset(values));
      onCreated(result);
    } catch (cause) {
      setError(errorMessage(cause, translateUi("Could not create the agent. Try again.")));
    }
  }

  const trimmedName = displayName.trim();
  const note = handle && !form.formState.errors.name
    ? translateUi("@{{handle}} · how you mention it in a chat", { handle })
    : trimmedName
      ? translateUi("Give it a handle under More options.")
      : translateUi("Its @handle comes from the name.");

  return (
    <GroupedDialog
      open
      retainedSearchKeys={ACCOUNT_PANEL_KEYS}
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <GroupedDialogContent
        data-retains-account-panels=""
        scrollMode="body"
        onOpenAutoFocus={(event) => {
          event.preventDefault();
          nameInput.current?.focus();
        }}
        onCloseAutoFocus={(event) => {
          // After creating, the new agent's chat takes focus instead.
          if (created.current) { event.preventDefault(); return; }
          event.preventDefault();
          restorePanelFocus(returnFocus ?? opener);
        }}
        className={ASSISTANT_WINDOW}
      >
        <div className="shrink-0 pr-10 pb-1.5 md:px-5 md:pt-5 md:pr-14">
          <DialogPrimitive.Title className="type-assistant-dialog-title text-foreground">
            {translateUi("New agent")}
          </DialogPrimitive.Title>
          <DialogPrimitive.Description className="mt-1.5 type-body text-muted-foreground">
            {translateUi("A helper with its own job. It only uses the apps you pick here.")}
          </DialogPrimitive.Description>
        </div>
        <Form {...form}>
          <form noValidate onSubmit={(event) => void form.handleSubmit(submit)(event)}>
            <GroupedDecisionDraft
              dirty={!unfinished && (form.formState.isDirty || picked !== undefined || effort !== undefined)}
              pending={pending}
              discard={() => {
                form.reset();
                setPicked(undefined);
                setEffort(undefined);
                setError(undefined);
                setHandleEdited(false);
              }}
            />
            {unfinished ? (
              <DialogBody className="space-y-3 md:px-5">
                {error && <p role="alert">{translateUi("Agent created. Could not save its model.")}</p>}
                <AssistantButton type="submit" isLoading={pending} disabled={pending}>
                  {translateUi("Retry")}
                </AssistantButton>
              </DialogBody>
            ) : <>
            <DialogBody className="space-y-5 pt-4 pb-[18px] md:px-5">
              {live !== undefined && limit !== undefined && <GroupedList>
                <GroupedRow title={translateUi("Live specialists: {{live}} of {{limit}}", { live, limit })} />
                {(atLimit || limitSettingsVisited) && <GroupedFooter>
                  <div className="space-y-1">
                    {atLimit && <p role="alert" className="text-warning">{translateUi("The live-specialist limit has been reached. Reuse or destroy a specialist, or raise the limit.")}</p>}
                    {org && !selectedLimit?.can_edit
                      ? atLimit && <p>{translateUi("Ask an organization admin to raise it.")}</p>
                      : <ChangeLimitAction organization={Boolean(org)} onOpen={() => setLimitSettingsVisited(true)} />}
                  </div>
                </GroupedFooter>}
              </GroupedList>}
              <div className="flex items-center gap-3.5">
                <NameFace name={displayName} />
                <FormField
                  control={form.control}
                  name="display_name"
                  render={({ field }) => (
                    <FormItem className="min-w-0 flex-1 space-y-0">
                      <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Name")}</FormLabel>
                      <FormControl>
                        <input
                          className={ASSISTANT_FIELD}
                          placeholder={translateUi("e.g. Luna")}
                          autoComplete="off"
                          maxLength={ASSISTANT_AGENT_DISPLAY_NAME_MAX}
                          {...field}
                          value={field.value ?? ""}
                          ref={(element) => {
                            field.ref(element);
                            nameInput.current = element;
                          }}
                          onChange={(event) => {
                            field.onChange(event.target.value);
                            if (!handleEdited) {
                              const nextHandle = handleFromName(event.target.value);
                              form.setValue("name", nextHandle);
                              if (event.target.value.trim() && !nextHandle) setMoreOpen(true);
                            }
                          }}
                        />
                      </FormControl>
                      <FormDescription className="mt-1.5 truncate text-faint">{note}</FormDescription>
                      <FormMessage className="mt-1" />
                    </FormItem>
                  )}
                />
              </div>
              <FormField
                control={form.control}
                name="description"
                render={({ field }) => (
                  <FormItem className="space-y-0">
                    <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("What should it do?")}</FormLabel>
                    <FormControl>
                      <textarea
                        className={cn(ASSISTANT_FIELD, "min-h-[72px] resize-y")}
                        maxLength={2048}
                        placeholder={translateUi("e.g. Keep an eye on our GitHub issues and tell me about the urgent ones.")}
                        {...field}
                      />
                    </FormControl>
                    <FormMessage className="mt-1" />
                  </FormItem>
                )}
              />
              {providers && (
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="type-assistant-row-title text-foreground">{translateUi("Model")}</span>
                    <AssistantButton type="button" variant="text" disabled={pending} onClick={() => setOwnOpen(true)}>
                      <KeyRound aria-hidden className="size-4" />{translateUi("Connect your key")}
                    </AssistantButton>
                  </div>
                  <ModelSelect value={model} label={translateUi("Model")} onChange={pickModel} disabled={pending} className="w-full" />
                  <OwnModels providers={providers} open={ownOpen} onClose={() => setOwnOpen(false)} onPick={pickModel} />
                  {reasoning && <>
                    <span className="type-assistant-row-title text-foreground">{translateUi("Reasoning")}</span>
                    <ReasoningSelect reasoning={reasoning} disabled={pending} onChange={setEffort} />
                  </>}
                  {unavailable ? <p role="alert" className="text-13 text-stop">{translateUi("Model unavailable")}</p>
                    : requiredGrant && <p className="text-13 text-faint">
                      {translateUi("This agent gets access to {{name}} for its model.", { name: requiredGrant.label })}
                    </p>}
                </div>
              )}
              <FormField
                control={form.control}
                name="services"
                render={({ field }) => (
                  <FormItem className="space-y-0">
                    <ServiceGrantPills
                      org={org}
                      modelGrant={requiredGrant}
                      value={field.value}
                      onChange={field.onChange}
                      disabled={create.isPending}
                      footer={<FormMessage className="mt-1" />}
                    />
                  </FormItem>
                )}
              />
              {orgAgentsEnabled ? (
                <AgentOwnerChoice value={org} onChange={setOwner} />
              ) : (
                <div>
                  <span className="mb-2 block type-assistant-row-title text-foreground">{translateUi("Who it works for")}</span>
                  <p className="type-secondary text-muted-foreground">
                    {translateUi("Just me.")} {translateUi("Organization agents are not enabled yet.")}
                  </p>
                </div>
              )}
              {!org ? (
                <FormField
                  control={form.control}
                  name="account_read"
                  render={({ field }) => (
                    <div className="flex items-center gap-3.5 rounded-[14px] bg-overlay px-3.5 py-3">
                      <div className="min-w-0 flex-1">
                        <p id={ids.access} className="type-assistant-row-title text-foreground">
                          {translateUi("Let it read my account")}
                        </p>
                        <p id={ids.accessHelp} className="type-secondary text-muted-foreground">
                          {translateUi("It can look up your keys, connected apps and machines. It can never change or delete them.")}
                        </p>
                      </div>
                      <TunedSwitch
                        aria-labelledby={ids.access}
                        aria-describedby={ids.accessHelp}
                        checked={field.value}
                        onCheckedChange={field.onChange}
                        disabled={create.isPending}
                      />
                    </div>
                  )}
                />
              ) : null}
              <div>
                <button
                  type="button"
                  aria-expanded={moreOpen}
                  aria-controls={ids.more}
                  onClick={() => setMoreOpen((open) => !open)}
                  className="assistant-ui -ml-1 inline-flex cursor-pointer items-center gap-1.5 rounded-md px-1 py-1 type-row-title text-muted-foreground transition-colors duration-150 hover:text-foreground focus-visible:outline-2 focus-visible:outline-violet-deep"
                >
                  <ChevronRight
                    aria-hidden
                    className={cn(
                      "size-3.5 transition-transform duration-200 ease-out-strong motion-reduce:transition-none",
                      moreOpen && "rotate-90",
                    )}
                  />
                  {translateUi("More options")}
                </button>
                <div id={ids.more} hidden={!moreOpen} className="mt-3 space-y-5">
                  <FormField
                    control={form.control}
                    name="name"
                    render={({ field }) => (
                      <FormItem className="space-y-0">
                        <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("Handle")}</FormLabel>
                        <FormControl>
                          <input
                            className={ASSISTANT_FIELD}
                            placeholder={translateUi("luna")}
                            autoComplete="off"
                            maxLength={32}
                            {...field}
                            onChange={(event) => {
                              setHandleEdited(true);
                              field.onChange(event.target.value.toLowerCase());
                            }}
                          />
                        </FormControl>
                        <FormDescription className="mt-1.5 text-faint">
                          {translateUi("The @handle: lowercase letters, digits and hyphens.")}
                        </FormDescription>
                        <FormMessage className="mt-1" />
                      </FormItem>
                    )}
                  />
                  <FormField
                    control={form.control}
                    name="persona"
                    render={({ field }) => (
                      <FormItem className="space-y-0">
                        <FormLabel data-label-size="assistant" className="mb-2 block text-foreground">{translateUi("How it talks (optional)")}</FormLabel>
                        <FormControl>
                          <textarea
                            className={cn(ASSISTANT_FIELD, "min-h-[72px] resize-y")}
                            maxLength={ASSISTANT_AGENT_PERSONA_MAX}
                            placeholder={PERSONA_HINT}
                            {...field}
                            value={field.value ?? ""}
                          />
                        </FormControl>
                        <FormDescription className="mt-1.5 text-faint">
                          {translateUi("Tone only. It never changes what the agent may do.")}
                        </FormDescription>
                        <FormMessage className="mt-1" />
                      </FormItem>
                    )}
                  />
                  {(
                    ["machines", ...(org ? [] : ["logins"])] as ("machines" | "logins")[]
                  ).map((kind) => (
                    <FormField
                      key={kind}
                      control={form.control}
                      name={kind}
                      render={({ field }) => (
                        <FormItem className="space-y-0">
                          <MachineGrantPills
                            kind={kind}
                            org={org}
                            value={field.value ?? []}
                            onChange={field.onChange}
                            disabled={create.isPending}
                            footer={<FormMessage className="mt-1" />}
                          />
                        </FormItem>
                      )}
                    />
                  ))}
                </div>
              </div>
              {error ? (
                <div role="alert" className="rounded-xl bg-stop-soft px-3.5 py-3 text-stop">
                  <p className="type-secondary-strong">{translateUi("Agent could not be created")}</p>
                  <p className="type-secondary">{translateUi(error)}</p>
                </div>
              ) : null}
            </DialogBody>
            <div className="-mx-5 flex shrink-0 items-center justify-end gap-2 border-t border-line px-5 pt-3 pb-4 md:mx-0">
              <DialogClose asChild>
                <AssistantButton variant="text" disabled={create.isPending}>
                  {translateUi("Cancel")}
                </AssistantButton>
              </DialogClose>
              <AssistantButton
                type="submit"
                isLoading={create.isPending}
                disabled={!form.formState.isValid || pending || atLimit || unavailable}
                className="max-w-[60%]"
              >
                <span className="min-w-0 truncate">
                  {trimmedName || handle
                    ? translateUi("Create {{name}}", { name: trimmedName || handle })
                    : translateUi("Create agent")}
                </span>
              </AssistantButton>
            </div>
            </>}
          </form>
        </Form>
      </GroupedDialogContent>
    </GroupedDialog>
  );
}
