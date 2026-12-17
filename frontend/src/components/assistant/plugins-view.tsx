import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { lazy, Suspense, useEffect, useId, useMemo, useState } from "react";
import { ChevronRight, Plus, RefreshCw, SlidersHorizontal, Sparkles } from "lucide-react";
import { toast } from "sonner";
import { Link } from "@tanstack/react-router";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { PLUGIN_ICON_TILE, PluginSidePanel } from "./plugin-side-panel";
import { AssistantButton } from "./ui/button";
import { AssistantTab, AssistantTabList, AssistantTabPanel, AssistantTabs } from "./ui/tab-switcher";
import { ASSISTANT_BOX, ASSISTANT_PAGE_WIDTH, ASSISTANT_ROW_PRESS, PLUGIN_CARD, PLUGIN_GRID } from "./ui/surfaces";
import { ServiceIcon } from "@/components/service-icon";
import { BrandIcon } from "./brand-icon";
import { useCreateAssistantConnectLink } from "@/hooks/use-connect-links";
import { useKeys } from "@/hooks/use-keys";
import { useConnectedCatalog, useModelCatalog, usePluginCatalog } from "@/hooks/use-plugin-catalog";
import { cn } from "@/lib/utils";
import { deriveConnectorItems, type ConnectorCardItem } from "@/lib/assistant/plugins";
import { EmptyNote, PageEnd, PluginSearch, Section } from "./plugin-grid";

const SkillsTab = lazy(() => import("./plugin-skills-tab"));
const CustomEndpointEditor = lazy(async () => ({
  default: (await import("./own-models")).CustomEndpointEditor,
}));
const ManageConnectionModal = lazy(async () => ({
  default: (await import("./manage-connection-modal")).ManageConnectionModal,
}));
const AssistantLinkModal = lazy(async () => ({
  default: (await import("./assistant-link-modals")).AssistantLinkModal,
}));

/** A 30 px icon tile for the connected-app pills and the provider rows. */
const SMALL_ICON_TILE =
  "flex size-[30px] shrink-0 items-center justify-center rounded-[9px] border border-line bg-box type-secondary-strong text-muted-foreground";

const FOCUS_RING = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep";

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
          "transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay-strong active:scale-[0.97] active:duration-100",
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
          <AssistantButton solid variant="quiet" asChild>
            <Link
              to="/keys"
              search={{ tab: "services", action: "add-service", slug: item.advancedSetupSlug }}
              aria-label={translateUi("Advanced setup {{value1}}", { value1: item.name })}
            >{translateUi("Advanced setup")}</Link>
          </AssistantButton>
        ) : item.connectSlug ? (
          <AssistantButton
            solid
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
  const [query, setQuery] = useState("");
  const keysQuery = useKeys();
  const catalogQuery = usePluginCatalog(query);
  const connected = useConnectedCatalog(keysQuery.data ?? []);
  const [manageCardId, setManageCardId] = useState<string | null>(null);
  const [connectHref, setConnectHref] = useState<string | null>(null);
  const [modelPicker, setModelPicker] = useState(false);
  const models = useModelCatalog(modelPicker);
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
  const { added, models: connectedModels } = useMemo(
    () => deriveConnectorItems(keysQuery.data ?? [], connected.data ?? []),
    [keysQuery.data, connected.data],
  );
  const modelSlugs = new Set(connectedModels.map((item) => item.iconSlug));
  const available = useMemo(() => {
    if (!keysQuery.data) return [];
    const entries = catalogQuery.data?.pages.flatMap((page) => page.entries) ?? [];
    // An older replica may ignore the cursor and return its entire catalog.
    const unique = new Map(entries.map((entry) => [entry.slug, entry]));
    return deriveConnectorItems(keysQuery.data, [...unique.values()]).available;
  }, [catalogQuery.data, keysQuery.data]);
  const manageItem = added.find((item) => item.id === manageCardId);
  const loadFailed = Boolean(keysQuery.error ?? connected.error ?? catalogQuery.error);
  useEffect(() => {
    if (loadFailed)
      toast.error(translateErrorMessage("Could not load plugins"), {
        id: "assistant-plugins-load-failed",
        description:
          "The assistant backend did not respond. Showing what has already loaded — retry below.",
      });
  }, [loadFailed]);
  if (keysQuery.isLoading) return <LoadingGrid />;
  const loading = catalogQuery.debouncing || catalogQuery.isLoading;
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
              if (connected.error) void connected.refetch();
              if (catalogQuery.isFetchNextPageError) void catalogQuery.fetchNextPage();
              else void catalogQuery.refetch();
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
      <Section title={translateUi("Find an app")}>
        <PluginSearch
          value={query}
          onChange={setQuery}
          label={translateUi("Search apps")}
          placeholder={translateUi("Search apps")}
        />
        <div className={PLUGIN_GRID}>
          {!loading && available.map((item) => (
            <BrowseCard key={item.id} item={item} onConnect={openConnect} busy={createConnect.isPending} />
          ))}
          {(loading || catalogQuery.isFetchingNextPage) && Array.from({ length: 4 }, (_, i) => (
            <Skeleton key={i} className="h-[170px] rounded-2xl" />
          ))}
        </div>
        {!loading && !catalogQuery.isFetching && !catalogQuery.error && keysQuery.data && (
          !catalogQuery.hasNextPage && !available.length && query.trim() ? (
            <EmptyNote title={translateUi("No apps match “{{value1}}”", { value1: query.trim() })}>
              {translateUi("Try a shorter word, or the kind of app, like “email”.")}
            </EmptyNote>
          ) : (
            <PageEnd more={catalogQuery.hasNextPage} load={() => void catalogQuery.fetchNextPage({ cancelRefetch: false })} />
          )
        )}
      </Section>
      <AdvancedSetupRow />
      {manageItem && <Suspense fallback={null}>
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
      </Suspense>}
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
          {models.isLoading && <li><Skeleton className="h-12 rounded-xl" /></li>}
          {models.error && (
            <li>
              <AssistantButton variant="quiet" onClick={() => void models.refetch()}>
                <RefreshCw aria-hidden />{translateUi("Retry")}
              </AssistantButton>
            </li>
          )}
          {deriveConnectorItems([], models.data?.filter(entry => entry.inference?.accepts_own_keys !== false) ?? []).models.map((item) => (
            <li key={item.id}>
              <ModelProviderRow
                item={item}
                disabled={createConnect.isPending}
                onChoose={() => openConnect(item.connectSlug!, true)}
              />
            </li>
          ))}
          <li>
            <Dialog>
              <DialogTrigger asChild>
                <button
                  type="button"
                  disabled={createConnect.isPending}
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
                </button>
              </DialogTrigger>
              <DialogContent scrollMode="body">
                <DialogHeader>
                  <DialogTitle>{translateUi("Custom endpoint")}</DialogTitle>
                  <DialogDescription>{translateUi("Your provider bills you directly. Connection fees may apply. Auto never uses these keys.")}</DialogDescription>
                </DialogHeader>
                <DialogBody>
                  <Suspense fallback={<Skeleton className="h-12 rounded-xl" />}>
                    <CustomEndpointEditor onSaved={() => setModelPicker(false)} />
                  </Suspense>
                </DialogBody>
              </DialogContent>
            </Dialog>
          </li>
        </ul>
      </PluginSidePanel>
      {connectHref && <Suspense fallback={null}>
        <AssistantLinkModal href={connectHref} onClose={() => setConnectHref(null)} />
      </Suspense>}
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
          <Suspense fallback={<LoadingGrid />}>
            <SkillsTab agentId={agentId} />
          </Suspense>
        </AssistantTabPanel>
      </AssistantTabs>
    </div>
  );
}
