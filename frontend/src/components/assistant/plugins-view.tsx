import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Check, ChevronRight, Plus, RefreshCw, Search, SlidersHorizontal, Sparkles } from "lucide-react";
import { toast } from "sonner";
import { Link } from "@tanstack/react-router";
import { Skeleton } from "@/components/ui/skeleton";
import { AssistantLinkModal } from "./assistant-link-modals";
import { ManageConnectionModal } from "./manage-connection-modal";
import { PLUGIN_ICON_TILE, PluginSidePanel } from "./plugin-side-panel";
import { AgentAvatar } from "./nyxbot-agent-avatar";
import { AssistantButton } from "./ui/button";
import { AssistantTab, AssistantTabList, AssistantTabPanel, AssistantTabs } from "./ui/tab-switcher";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_PAGE_WIDTH, ASSISTANT_QUIET_BOX, ASSISTANT_ROW_PRESS } from "./ui/surfaces";
import { ServiceIcon } from "@/components/service-icon";
import { BrandIcon } from "./brand-icon";
import { useCreateAssistantConnectLink } from "@/hooks/use-connect-links";
import { useCatalog, useKeys } from "@/hooks/use-keys";
import {
  useAgentSkills,
  useAttachLatestSkill,
  useSetAgentSkills,
  useSkillSearch,
} from "@/hooks/use-agent-skills";
import { useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { agentTitle } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import {
  connectorInitial,
  deriveConnectorItems,
  matchesPluginQuery,
  type ConnectorCardItem,
} from "@/lib/assistant/plugins";

/** Skills an agent can hold at once. */
const SKILL_LIMIT = 16;

/** The store grid: as many 220 px columns as fit, four across at 1000 px. */
const PLUGIN_GRID = "grid grid-cols-[repeat(auto-fill,minmax(min(100%,220px),1fr))] gap-3";

/** One app or skill in the grid: a box with the content stacked and the action at the foot. */
const PLUGIN_CARD = cn(ASSISTANT_BOX, "flex min-w-0 flex-col gap-2.5 rounded-2xl p-4");

/** A 30 px icon tile for the connected-app pills and the provider rows. */
const SMALL_ICON_TILE =
  "flex size-[30px] shrink-0 items-center justify-center rounded-[9px] border border-line bg-box type-secondary-strong text-muted-foreground";

/** A skill's initials on a lilac tile. */
const SKILL_TILE =
  "flex size-10 shrink-0 items-center justify-center rounded-[11px] bg-lilac-soft type-body-strong text-violet-deep";

const FOCUS_RING = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep";

/** A section with a Host Grotesk heading and an optional faint count beside it. */
function Section({
  title,
  count,
  label,
  children,
}: {
  readonly title: ReactNode;
  readonly count?: ReactNode;
  /** The region's accessible name when it should include the count. */
  readonly label?: string;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  const id = useId();
  return (
    <section aria-labelledby={label ? undefined : id} aria-label={label}>
      <div className="mb-2.5 flex items-center gap-2">
        <h2 id={id} className="type-assistant-section text-foreground">
          {title}
        </h2>
        {/* Counts sit beside the heading in the text font, never inside it. */}
        {count !== undefined ? (
          <span className="type-meta tabular-nums text-faint">{count}</span>
        ) : null}
      </div>
      {children}
    </section>
  );
}

/** A dashed box for "nothing here" and "no matches". */
function EmptyNote({ title, children }: { readonly title?: string; readonly children: ReactNode }) {
  useUiTranslation();
  // The same dashed box as every other assistant empty state.
  return (
    <div className={ASSISTANT_QUIET_BOX}>
      {title ? <p className="type-secondary-emphasis text-foreground">{title}</p> : null}
      <p className="type-secondary text-muted-foreground">{children}</p>
    </div>
  );
}

function ConnectorIcon({ item, size }: { readonly item: ConnectorCardItem; readonly size: "xs" | "md" }) {
  if (item.iconSlug || item.iconUrl) return <BrandIcon slug={item.iconSlug} iconUrl={item.iconUrl} size={size} />;
  return <>{item.initial}</>;
}

type StatusTone = "done" | "ask" | "stop" | "faint";

const STATUS_TONE: Readonly<Record<StatusTone, { text: string; dot: string }>> = {
  done: { text: "text-done", dot: "bg-done" },
  ask: { text: "text-ask", dot: "bg-ask-dot" },
  stop: { text: "text-stop", dot: "bg-stop" },
  faint: { text: "text-faint", dot: "bg-faint" },
};

/** "Connected", "Disabled" or the credential check, with its colour, for a connected app. */
function connectedStatus(item: ConnectorCardItem): { label: string; tone: StatusTone } {
  const count = item.manageKeyIds?.length ?? 0;
  const base = item.disabled ? "Disabled" : item.verificationLabel ?? "Connected";
  const label = count > 1
    ? translateUi("{{value1}} · {{count}} connections", { value1: translateUi(base), count })
    : translateUi(base);
  if (item.disabled) return { label, tone: "faint" };
  if (!item.verificationLabel) return { label, tone: "done" };
  const variant = item.verificationVariant;
  const tone: StatusTone = variant === "success" ? "done" : variant === "warning" ? "ask" : variant === "destructive" ? "stop" : "faint";
  return { label, tone };
}

function StatusLabel({ id, label, tone }: { readonly id?: string; readonly label: string; readonly tone: StatusTone }) {
  return (
    <span id={id} className={cn("inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap type-secondary-emphasis", STATUS_TONE[tone].text)}>
      <span aria-hidden className={cn("size-[7px] shrink-0 rounded-full", STATUS_TONE[tone].dot)} />
      {label}
    </span>
  );
}

/** A connected app as a pill. The pill opens its side panel; "Connect your own" sits beside it. */
function ConnectedPill({
  item,
  isModel,
  onManage,
  onConnect,
  busy,
}: {
  readonly item: ConnectorCardItem;
  readonly isModel: boolean;
  readonly onManage: (id: string) => void;
  readonly onConnect: (slug: string, personal: boolean) => void;
  readonly busy: boolean;
}) {
  useUiTranslation();
  const statusId = useId();
  const status = connectedStatus(item);
  return (
    <div data-plugin-card="" className="flex max-w-full min-w-0 items-center gap-1">
      <button
        type="button"
        aria-label={translateUi("Manage {{value1}}", { value1: item.name })}
        aria-describedby={statusId}
        title={item.name}
        onClick={() => onManage(item.id)}
        className={cn(
          "assistant-ui inline-flex h-10 max-w-full min-w-0 cursor-pointer items-center gap-2 rounded-full border border-line bg-box pr-3.5 pl-1.5",
          "transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay-strong active:scale-[0.97] active:duration-100 dark:backdrop-blur-[18px] dark:backdrop-saturate-[1.4]",
          FOCUS_RING,
        )}
      >
        <span className={SMALL_ICON_TILE}>
          <ConnectorIcon item={item} size="xs" />
        </span>
        <span className="max-w-[170px] min-w-0 truncate type-body text-foreground">{item.name}</span>
        {isModel ? <span className="shrink-0 type-badge text-faint">{translateUi("AI model")}</span> : null}
        <StatusLabel id={statusId} label={status.label} tone={status.tone} />
      </button>
      {item.connectOwnSlug ? (
        <AssistantButton
          variant="text"
          disabled={busy}
          onClick={() => onConnect(item.connectOwnSlug!, true)}
        >{translateUi("Connect your own")}</AssistantButton>
      ) : null}
    </div>
  );
}

/** An app to connect: icon, name, how it connects, what it does, and the action at the foot. */
function BrowseCard({
  item,
  onConnect,
  busy,
}: {
  readonly item: ConnectorCardItem;
  readonly onConnect: (slug: string, personal: boolean) => void;
  readonly busy: boolean;
}) {
  useUiTranslation();
  return (
    <article data-plugin-card="" className={PLUGIN_CARD}>
      <div className="flex items-start gap-3">
        <span className={PLUGIN_ICON_TILE}>
          <ConnectorIcon item={item} size="md" />
        </span>
        <div className="min-w-0">
          <h3 title={item.name} className="line-clamp-2 break-words type-card-title text-foreground">{item.name}</h3>
          <p className="type-secondary text-faint">{item.meta}</p>
        </div>
      </div>
      {item.description ? (
        <p title={item.description} className="line-clamp-2 break-words type-body text-muted-foreground">{item.description}</p>
      ) : null}
      <div className="mt-auto flex items-center gap-2 pt-1">
        {item.advancedSetupSlug ? (
          <AssistantButton variant="quiet" asChild>
            <Link
              to="/keys"
              search={{ tab: "services", action: "add-service", slug: item.advancedSetupSlug }}
              aria-label={translateUi("Advanced setup {{value1}}", { value1: item.name })}
            >{translateUi("Advanced setup")}</Link>
          </AssistantButton>
        ) : item.connectSlug ? (
          <AssistantButton
            size="sm"
            disabled={busy}
            aria-label={translateUi("Connect {{value1}}", { value1: item.name })}
            onClick={() => onConnect(item.connectSlug!, false)}
          >{translateUi("Connect")}</AssistantButton>
        ) : null}
      </div>
    </article>
  );
}

function LoadingGrid() {
  useUiTranslation();
  return (
    <div role="status" aria-label={translateUi("Loading the plugin catalog")} className="flex flex-col gap-8">
      <div className="flex flex-wrap gap-2">
        {Array.from({ length: 3 }, (_, i) => (
          <Skeleton key={i} className="h-10 w-44 rounded-full" />
        ))}
      </div>
      <div className={PLUGIN_GRID}>
        {Array.from({ length: 8 }, (_, i) => (
          <Skeleton key={i} className="h-[170px] rounded-2xl" />
        ))}
      </div>
    </div>
  );
}

/** The row at the foot of Connectors that opens the full service setup. */
function AdvancedSetupRow() {
  useUiTranslation();
  const titleId = useId();
  const descriptionId = useId();
  return (
    <Link
      to="/keys"
      search={{ tab: "services", action: "add-service" }}
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      className={cn(ASSISTANT_BOX, ASSISTANT_ROW_PRESS, "assistant-ui -mt-[22px] flex w-full items-center gap-3.5 rounded-2xl p-4 text-left hover:shadow-lift")}
    >
      <span className={PLUGIN_ICON_TILE}>
        <SlidersHorizontal aria-hidden />
      </span>
      <span className="min-w-0 flex-1">
        <span id={titleId} className="block type-card-title text-foreground">{translateUi("Advanced setup")}</span>
        <span id={descriptionId} className="block type-body text-muted-foreground">{translateUi("Add a service that isn't listed, using its web address and a key.")}</span>
      </span>
      <ChevronRight aria-hidden className="text-faint" />
    </Link>
  );
}

/** A provider row in the model picker: name, a short line under it and a chevron. */
const PROVIDER_ROW = cn(
  "assistant-ui flex w-full cursor-pointer items-center gap-3 rounded-xl border border-line px-3.5 py-3 text-left",
  "transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.985] active:duration-100",
  "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-35",
);

function ConnectorsTab() {
  useUiTranslation();
  // "Find an app" filters the app catalogue only (mockup); Connected and AI
  // models always show.
  const [query, setQuery] = useState("");
  const keysQuery = useKeys();
  const catalogQuery = useCatalog();
  const [manageCardId, setManageCardId] = useState<string | null>(null);
  const [connectHref, setConnectHref] = useState<string | null>(null);
  const [modelPicker, setModelPicker] = useState(false);
  const createConnect = useCreateAssistantConnectLink();
  const customDescriptionId = useId();
  function openConnect(slug: string, personal: boolean) {
    if (createConnect.isPending) return;
    void createConnect
      .mutateAsync({ serviceSlug: slug, personal })
      .then((href) => {
        setModelPicker(false);
        setConnectHref(href);
      })
      .catch((cause: unknown) => {
        toast.error(
          translateErrorMessage(cause instanceof Error
            ? cause.message
            : "Could not create connection link"),
        );
      });
  }
  const items = useMemo(
    () => deriveConnectorItems(keysQuery.data ?? [], catalogQuery.data ?? []),
    [keysQuery.data, catalogQuery.data],
  );
  const modelSlugs = useMemo(
    () => new Set(items.models.flatMap((item) => (item.iconSlug ? [item.iconSlug] : []))),
    [items.models],
  );
  const manageItem = items.added.find((item) => item.id === manageCardId);
  const loadFailed = Boolean(keysQuery.error ?? catalogQuery.error);
  useEffect(() => {
    if (loadFailed)
      toast.error(translateErrorMessage("Could not load plugins"), {
        id: "assistant-plugins-load-failed",
        description:
          "The assistant backend did not respond. Showing what has already loaded — retry below.",
      });
  }, [loadFailed]);
  if (keysQuery.isLoading || catalogQuery.isLoading) return <LoadingGrid />;
  const searching = Boolean(query.trim());
  const added = items.added;
  const available = items.available.filter((item) =>
    matchesPluginQuery(item, query),
  );
  const addModel = {
    name: "Add a model connection",
    description:
      "Use your own provider account or a custom OpenAI-compatible endpoint.",
    category: "Models",
  };
  return (
    <div className="flex flex-col gap-8">
      {loadFailed ? (
        <div className="flex flex-wrap items-center gap-3 rounded-2xl border border-dashed border-line-strong px-4 py-3">
          <p className="min-w-0 flex-1 type-body text-muted-foreground">{translateUi("Some plugins may be missing until the catalog loads.")}</p>
          <AssistantButton
            variant="quiet"
            onClick={() => {
              void keysQuery.refetch();
              void catalogQuery.refetch();
            }}
          >
            <RefreshCw aria-hidden />{translateUi("Retry")}</AssistantButton>
        </div>
      ) : null}
      <Section title={translateUi("Connected")} count={added.length || undefined}>
        {added.length ? (
          <div className="flex flex-wrap gap-2">
            {added.map((item) => (
              <ConnectedPill
                key={item.id}
                item={item}
                isModel={Boolean(item.iconSlug && modelSlugs.has(item.iconSlug))}
                onManage={setManageCardId}
                onConnect={openConnect}
                busy={createConnect.isPending}
              />
            ))}
          </div>
        ) : (
          <EmptyNote>
            {loadFailed
              ? translateUi("Connected services could not be loaded right now.")
              : translateUi("No connected services yet. Connect one below and your assistant can call it through the NyxID proxy.")}
          </EmptyNote>
        )}
      </Section>
      <Section title={translateUi("AI models")}>
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-2">
          <AssistantButton variant="quiet" onClick={() => setModelPicker(true)}>
            <Plus aria-hidden />{translateUi("Add a model connection")}</AssistantButton>
          <span className="type-body text-faint">{translateUi(addModel.description)}</span>
        </div>
      </Section>
      {items.available.length > 0 && (
        <Section title={translateUi("Find an app")}>
          <PluginSearch
            value={query}
            onChange={setQuery}
            label={translateUi("Search apps")}
            placeholder={translateUi("Search apps")}
          />
          {available.length > 0 ? (
            <div className={PLUGIN_GRID}>
              {available.map((item) => (
                <BrowseCard key={item.id} item={item} onConnect={openConnect} busy={createConnect.isPending} />
              ))}
            </div>
          ) : searching ? (
            <EmptyNote title={translateUi("No apps match “{{value1}}”", { value1: query.trim() })}>
              {translateUi("Try a shorter word, or the kind of app, like “email”.")}
            </EmptyNote>
          ) : null}
        </Section>
      )}
      <AdvancedSetupRow />
      {manageItem && (
        <ManageConnectionModal
          presentation="panel"
          keyIds={manageItem.manageKeyIds ?? []}
          serviceName={manageItem.name}
          // The status sits in the panel body; the header says how it connects.
          subtitle={manageItem.meta}
          iconSlug={manageItem.iconSlug}
          iconUrl={manageItem.iconUrl}
          onClose={() => setManageCardId(null)}
        />
      )}
      <PluginSidePanel
        open={modelPicker}
        onOpenChange={setModelPicker}
        icon={
          <span className={PLUGIN_ICON_TILE}>
            <Sparkles aria-hidden className="size-5 text-violet-deep" />
          </span>
        }
        title={translateUi("Add a model connection")}
        description={translateUi("Use your own provider account or model endpoint.")}
      >
        <ul className="flex flex-col gap-2">
          {items.models.map((item) => (
            <li key={item.id}>
              <ModelProviderRow
                item={item}
                disabled={createConnect.isPending}
                onChoose={() => openConnect(item.connectSlug!, true)}
              />
            </li>
          ))}
          <li>
            <Link
              to="/keys"
              search={{ tab: "services", action: "add-service" }}
              aria-label={translateUi("Custom OpenAI-compatible endpoint")}
              aria-describedby={customDescriptionId}
              className={PROVIDER_ROW}
            >
              <span className={SMALL_ICON_TILE}>
                <ServiceIcon slug="custom" size="xs" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block text-15 text-foreground">{translateUi("Custom OpenAI-compatible endpoint")}</span>
                <span id={customDescriptionId} className="block type-secondary text-faint">{translateUi("Any service that works like OpenAI. You'll need its web address and a key.")}</span>
              </span>
              <ChevronRight aria-hidden className="text-faint" />
            </Link>
          </li>
        </ul>
      </PluginSidePanel>
      <AssistantLinkModal
        href={connectHref}
        onClose={() => setConnectHref(null)}
      />
    </div>
  );
}

function ModelProviderRow({
  item,
  disabled,
  onChoose,
}: {
  readonly item: ConnectorCardItem;
  readonly disabled: boolean;
  readonly onChoose: () => void;
}) {
  useUiTranslation();
  const descriptionId = useId();
  return (
    <button
      type="button"
      disabled={disabled}
      aria-label={item.name}
      aria-describedby={item.description ? descriptionId : undefined}
      onClick={onChoose}
      className={PROVIDER_ROW}
    >
      <span className={SMALL_ICON_TILE}>
        <BrandIcon slug={item.iconSlug} iconUrl={item.iconUrl} size="xs" />
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-15 text-foreground">{item.name}</span>
        {item.description ? (
          <span id={descriptionId} className="line-clamp-2 type-secondary text-faint">{item.description}</span>
        ) : null}
      </span>
      <ChevronRight aria-hidden className="text-faint" />
    </button>
  );
}

/**
 * The agent whose skills the tab manages: NyxBot unless the owner picks
 * another. A row of agent pills that works as one radio group: Tab reaches the
 * chosen pill, the arrow keys (and Home/End) move the choice. A long roster
 * scrolls sideways instead of wrapping.
 */
function SkillAgentPicker({
  agents,
  value,
  onChange,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly value: string;
  readonly onChange: (id: string) => void;
}) {
  useUiTranslation();
  const pills = useRef<(HTMLButtonElement | null)[]>([]);
  const chosen = Math.max(0, agents.findIndex((agent) => agent.id === value));
  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    const next = step !== undefined
      ? (index + step + agents.length) % agents.length
      : event.key === "Home" ? 0 : event.key === "End" ? agents.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    const agent = agents[next];
    if (!agent) return;
    onChange(agent.id);
    const pill = pills.current[next];
    pill?.focus();
    pill?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
  return (
    <div
      role="radiogroup"
      aria-label={translateUi("Agent for skills")}
      className="-m-1 flex gap-2 overflow-x-auto p-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
    >
      {agents.map((agent, index) => {
        const checked = index === chosen;
        return (
          <button
            key={agent.id}
            ref={(element) => {
              pills.current[index] = element;
            }}
            type="button"
            role="radio"
            aria-checked={checked}
            tabIndex={checked ? 0 : -1}
            onClick={() => onChange(agent.id)}
            onKeyDown={(event) => onKeyDown(event, index)}
            className={cn(
              "assistant-ui inline-flex h-10 max-w-[220px] shrink-0 cursor-pointer items-center gap-2 rounded-full border bg-box pr-3.5 pl-1.5 type-body text-foreground",
              "transition-[background-color,border-color,box-shadow,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97] active:duration-100 dark:backdrop-blur-[18px] dark:backdrop-saturate-[1.4]",
              checked
                ? "border-violet-deep shadow-[0_0_0_1px_var(--color-violet-deep)]"
                : "border-line hover:bg-overlay-strong",
              FOCUS_RING,
            )}
          >
            <AgentAvatar agent={agent} size="lg" className="h-7 w-7" />
            <span className="min-w-0 truncate">{agentTitle(agent)}</span>
          </button>
        );
      })}
    </div>
  );
}

interface SkillCardShape {
  readonly id: string;
  readonly name: string;
  readonly description: string;
}

/** One catalog page after the first, loaded when the owner asks for more. */
function SkillResultsPage({
  query,
  page,
  renderCard,
}: {
  readonly query: string;
  readonly page: number;
  readonly renderCard: (skill: SkillCardShape) => ReactNode;
}) {
  useUiTranslation();
  const result = useSkillSearch(query, page);
  if (result.error) {
    return (
      <div role="alert" className="col-span-full flex flex-wrap items-center gap-3 type-body text-stop">
        {translateUi("More skills could not be loaded.")}
        <AssistantButton variant="quiet" onClick={() => void result.refetch()}>
          <RefreshCw aria-hidden />{translateUi("Retry")}</AssistantButton>
      </div>
    );
  }
  if (!result.data) {
    return (
      <>
        {Array.from({ length: 4 }, (_, i) => (
          <Skeleton key={i} className="h-[150px] rounded-2xl" />
        ))}
      </>
    );
  }
  return <>{result.data.items.map(renderCard)}</>;
}

function SkillsTab({
  agentId: initialAgentId,
}: {
  readonly agentId?: string;
}) {
  useUiTranslation();
  // The skill search lives in "Skill library" (mockup).
  const [query, setQuery] = useState("");
  const agents = useNyxBotAgents();
  // Destroyed agents and agents the owner cannot maintain keep their skills.
  const manageable = (agents.data?.agents ?? []).filter(
    (agent) => agent.status !== "destroyed" && agent.can_maintain !== false,
  );
  const [chosen, setChosen] = useState(initialAgentId ?? "");
  const agent =
    manageable.find((item) => item.id === chosen) ??
    manageable.find((item) => item.kind === "nyxbot") ??
    manageable[0];
  const agentId = agent?.id ?? "";
  const trimmed = query.trim();
  const search = useSkillSearch(trimmed, 1);
  // "Show more" loads the catalog's next page; a new search starts at page 1.
  const [more, setMore] = useState({ query: trimmed, pages: 1 });
  const pages = more.query === trimmed ? more.pages : 1;
  const totalPages = search.data?.total_pages ?? 1;
  const attached = useAgentSkills(agentId);
  const detach = useSetAgentSkills(agentId);
  const attach = useAttachLatestSkill(agentId);
  const pins = attached.data?.skills ?? [];
  const busy = !attached.data || detach.isPending || attach.isPending;
  const full = pins.length >= SKILL_LIMIT;
  const items = search.data?.items ?? [];
  const errors = [
    agents.error,
    attached.error,
    search.error,
    attach.error,
    detach.error,
  ].filter((error): error is Error => Boolean(error));

  function card(skill: SkillCardShape) {
    const added = pins.some((pin) => pin.skill_id === skill.id);
    return (
      <article key={skill.id} data-plugin-card="" className={PLUGIN_CARD}>
        <div className="flex items-center gap-3">
          <span aria-hidden className={SKILL_TILE}>{connectorInitial(skill.name)}</span>
          <h3 title={skill.name} className="min-w-0 line-clamp-2 break-words type-card-title text-foreground">{skill.name}</h3>
        </div>
        {skill.description ? (
          <p title={skill.description} className="line-clamp-2 break-words type-body text-muted-foreground">{skill.description}</p>
        ) : null}
        <div className="mt-auto flex items-center gap-2 pt-1">
          {added ? (
            <>
              <span className="inline-flex h-[30px] items-center gap-1.5 type-row-title text-done">
                <Check aria-hidden className="size-[15px]" />{translateUi("Added")}</span>
              <AssistantButton variant="text" asChild className="-mr-[9px] ml-auto">
                <Link
                  to="/assistant"
                  search={{ agent: agentId, details: "skills" }}
                  aria-label={translateUi("View {{value1}}", { value1: skill.name })}
                >{translateUi("View")}</Link>
              </AssistantButton>
            </>
          ) : (
            <AssistantButton
              size="sm"
              disabled={busy || full}
              title={full ? translateUi("Detach a skill first") : undefined}
              aria-label={translateUi("Attach {{value1}}", { value1: skill.name })}
              onClick={() => {
                if (busy || !attached.data) return;
                if (full) {
                  toast.info(translateUi("This agent already has 16 skills. Detach one first."));
                  return;
                }
                attach.mutate({ skillId: skill.id, current: attached.data });
              }}
            >{translateUi("Attach")}</AssistantButton>
          )}
        </div>
      </article>
    );
  }

  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-col gap-5">
        {agents.isPending ? (
          <Skeleton className="h-10 w-44 rounded-full" />
        ) : manageable.length === 0 && !agents.error ? (
          <p className="type-body text-muted-foreground">{translateUi("No agent you can maintain is available.")}</p>
        ) : agent ? (
          <div>
            <SkillAgentPicker
              agents={manageable}
              value={agent.id}
              onChange={setChosen}
            />
          </div>
        ) : null}
        {errors.map((error, index) => (
          <p key={index} role="alert" className="type-body text-stop">
            {error.message}
          </p>
        ))}
      </div>
      {agent && attached.data ? (
        <Section
          title={translateUi("Attached to {{value1}}", { value1: agentTitle(agent) })}
          count={`${pins.length}/16`}
          label={translateUi("Attached to {{value1}} · {{value2}}/16", { value1: agentTitle(agent), value2: pins.length })}
        >
          {pins.length ? (
            <ul className={cn(ASSISTANT_LIST, "rounded-2xl")}>
              {pins.map((pin) => (
                <li key={pin.skill_id} className="flex items-center gap-3.5 px-4 py-3">
                  <span
                    aria-hidden
                    className={cn(SKILL_TILE, pin.disabled && "bg-overlay-strong text-faint")}
                  >{connectorInitial(pin.name)}</span>
                  <div className="min-w-0 flex-1">
                    <p title={pin.name} className={cn("truncate type-card-title", pin.disabled ? "text-muted-foreground" : "text-foreground")}>{pin.name}</p>
                    {pin.disabled ? (
                      <p className="type-secondary text-faint">{translateUi("Disabled")}</p>
                    ) : attached.data.metadata[pin.skill_id]?.description ? (
                      <p
                        title={attached.data.metadata[pin.skill_id]!.description}
                        className="line-clamp-2 break-words type-secondary text-muted-foreground"
                      >{attached.data.metadata[pin.skill_id]!.description}</p>
                    ) : null}
                  </div>
                  <span className="shrink-0 whitespace-nowrap type-secondary text-faint">{pin.version}</span>
                  <AssistantButton
                    variant="quiet"
                    disabled={busy}
                    aria-label={translateUi("Detach {{value1}}", { value1: pin.name })}
                    onClick={() =>
                      detach.mutate({
                        expected_revision: attached.data.revision,
                        skills: pins.filter(
                          (item) => item.skill_id !== pin.skill_id,
                        ),
                      })
                    }
                  >{translateUi("Detach")}</AssistantButton>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyNote title={translateUi("No skills attached")}>{translateUi("Search the catalog to attach one.")}</EmptyNote>
          )}
          <p className="mt-2.5 type-body text-faint">{translateUi("Versions, tests and edits live in the agent's settings.")}</p>
          {full ? (
            <p className="type-body text-ask">{translateUi("This agent already has 16 skills. Detach one first.")}</p>
          ) : null}
        </Section>
      ) : null}
      <Section title={translateUi("Skill library")}>
        <PluginSearch
          value={query}
          onChange={setQuery}
          label={translateUi("Find a skill")}
          placeholder={translateUi("Find a skill, like “weekly report”")}
        />
        {!trimmed && !items.length ? (
          <EmptyNote title={translateUi("Find a skill")}>{translateUi("Search by name or workflow to explore the Ornn catalog.")}</EmptyNote>
        ) : null}
        {trimmed && items.length === 0 && search.data ? (
          <div className={cn(ASSISTANT_QUIET_BOX, "rounded-2xl p-7 text-center")}>
            <p className="break-words type-card-title text-foreground">
              {translateUi("No skills match “{{value1}}”", { value1: trimmed })}
            </p>
            <p className="mt-1 type-body text-muted-foreground">
              {translateUi("Try a shorter word, or describe the job, like “invoices”.")}
            </p>
          </div>
        ) : null}
        {items.length > 0 && (
          <>
            <div className={PLUGIN_GRID}>
              {items.map(card)}
              {Array.from({ length: pages - 1 }, (_, i) => (
                <SkillResultsPage key={i + 2} query={trimmed} page={i + 2} renderCard={card} />
              ))}
            </div>
            {pages < totalPages ? (
              <AssistantButton
                variant="quiet"
                size="default"
                className="mx-auto mt-3.5 flex"
                onClick={() => setMore({ query: trimmed, pages: pages + 1 })}
              >{translateUi("Show more")}</AssistantButton>
            ) : null}
          </>
        )}
      </Section>
    </div>
  );
}

/** A search box at the top of the section it filters ("Find an app", "Skill library"). */
function PluginSearch({
  value,
  onChange,
  label,
  placeholder,
}: {
  readonly value: string;
  readonly onChange: (value: string) => void;
  readonly label: string;
  readonly placeholder: string;
}) {
  useUiTranslation();
  return (
    <div className="mb-3.5 flex h-[42px] items-center gap-2.5 rounded-full border border-line bg-field px-3.5 text-faint transition-[border-color,box-shadow] duration-150 focus-within:border-violet focus-within:shadow-[0_0_0_3px_color-mix(in_srgb,var(--color-violet)_22%,transparent)]">
      <Search aria-hidden className="size-4 shrink-0" />
      <input
        className="min-w-0 flex-1 bg-transparent text-15 text-foreground outline-none placeholder:text-faint"
        type="search"
        aria-label={label}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder={placeholder}
      />
    </div>
  );
}

export function PluginsView({ agentId }: { readonly agentId?: string } = {}) {
  useUiTranslation();
  const [tab, setTab] = useState("connector");
  return (
    <div className={cn(ASSISTANT_PAGE_WIDTH, "pt-2.5 pb-4")}>
      <header className="mb-8">
        <p className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
          {translateUi("Workspace · Plugins")}
        </p>
        <h1 className="type-assistant-headline text-foreground">
          {translateUi("The apps NyxBot")} <em>{translateUi("works in")}</em>.
        </h1>
        <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
          {translateUi("Connect your services and model accounts. Add skills to teach your assistant new workflows.")}
        </p>
      </header>
      <AssistantTabs value={tab} onValueChange={setTab}>
        <div className="mb-6">
          <AssistantTabList aria-label={translateUi("Plugin type")}>
            <AssistantTab value="connector">{translateUi("Connectors")}</AssistantTab>
            <AssistantTab value="skill">{translateUi("Skills")}</AssistantTab>
          </AssistantTabList>
        </div>
        <AssistantTabPanel value="connector">
          <ConnectorsTab />
        </AssistantTabPanel>
        <AssistantTabPanel value="skill">
          <SkillsTab agentId={agentId} />
        </AssistantTabPanel>
      </AssistantTabs>
    </div>
  );
}
