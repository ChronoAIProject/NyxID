import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { CompactTitleProvider } from "@/components/ui/compact-title";
import { GroupedPage } from "@/components/ui/grouped-dialog";
import {
  GroupedDraftBoundary,
  GroupedDraftDialog,
} from "@/components/ui/grouped-drafts";
import { GroupedFormContext } from "@/lib/grouped-form";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { PLUGIN_ICON_TILE } from "@/components/assistant/plugin-side-panel";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { isBillingAvailable } from "@/types/api";
import { useRemoteMachineAdmission } from "@/hooks/use-remote-machine-admission";
import {
  MachineIsolationBadge,
  MachineSharingBadge,
} from "@/components/shared/machine-isolation";
import { useId, useRef, useState, type ReactNode, type Ref } from "react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import {
  Check,
  Cloud,
  History,
  Laptop,
  Monitor,
  Server,
  Plus,
  Settings,
  X,
} from "lucide-react";
import { useMachineUpdates, useRemoteMachines } from "@/hooks/use-machines";
import type { MachineUpdateStatus, RemoteMachine } from "@/schemas/machines";
import { RemoteMachineDetail } from "@/components/machines/remote-machine-detail";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useNodes } from "@/hooks/use-nodes";
import { useOrgs } from "@/hooks/use-orgs";
import { useAuthStore } from "@/stores/auth-store";
import { parseMachinesSearch } from "@/lib/machine-search";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn } from "@/lib/utils";
import { SavedLoginsPage } from "@/pages/saved-logins";
import { MachineActivity } from "@/components/shared/machine-activity";
import { MachineSettings } from "@/components/shared/machine-settings";
import { AssistantButton } from "@/components/assistant/ui/button";
import {
  AssistantTab,
  AssistantTabList,
  AssistantTabPanel,
  AssistantTabs,
} from "@/components/assistant/ui/tab-switcher";
import {
  ASSISTANT_BOX,
  ASSISTANT_PAGE_WIDTH,
  ASSISTANT_QUIET_BOX,
} from "@/components/assistant/ui/surfaces";
import { Badge } from "@/components/ui/badge";
import type { NodeInfo } from "@/types/nodes";

/*
 * Machines (DESIGN.md "Assistant workspace pages"): each
 * machine is a card that says its state in plain words, offers one main
 * action, and lists what agents can do on it. Abilities are read-only here:
 * they are chosen when the machine is set up.
 */

type Tone = "ok" | "warn" | "bad" | "idle";

const TONE_TEXT: Record<Tone, string> = {
  ok: "text-done",
  warn: "text-ask",
  bad: "text-stop",
  idle: "text-faint",
};
const TONE_DOT: Record<Tone, string> = {
  ok: "bg-done",
  warn: "bg-ask-dot",
  bad: "bg-stop",
  idle: "bg-faint",
};

type Ability = "shell" | "files" | "browser" | "computer";
const ABILITIES: readonly (readonly [Ability, string, string])[] = [
  ["shell", "Run commands", "Can't run commands"],
  ["files", "Read and change files", "Can't read and change files"],
  ["browser", "Use a web browser", "Can't use a web browser"],
  ["computer", "See and control the screen", "Can't see and control the screen"],
];

/** Plain words for a hosted machine's resource state. */
const REMOTE_STATE: Record<
  RemoteMachine["resource_state"],
  readonly [Tone, string, string]
> = {
  ready: ["ok", "Running", "Your agents can use it now."],
  provisioning: ["warn", "Setting up", "Getting ready. This takes a few minutes."],
  resuming: ["warn", "Starting", "Starting up again. Your files are still there."],
  stopping: ["warn", "Pausing", "Pausing now. Your files stay saved."],
  paused: ["idle", "Paused", "Not running. Your files stay saved. Open details to resume it."],
  degraded: ["warn", "Slow to respond", "Agents can use it, but things may take longer."],
  reconciling: ["warn", "Checking", "We're checking on this computer. This usually clears up by itself."],
  failed: ["bad", "Couldn't start", "Something went wrong on our side. Open details to see what happened."],
  deleting: ["idle", "Deleting", "Being removed. Open details to follow the cleanup."],
  deleted: ["idle", "Deleted", "Removed. Open details to review the cleanup."],
};

const ROW_GAP = "flex flex-wrap items-center gap-2";

function StateWord({ tone, children }: { readonly tone: Tone; readonly children: ReactNode }) {
  return (
    <span className={cn("inline-flex shrink-0 items-center gap-[7px] whitespace-nowrap type-row-title", TONE_TEXT[tone])}>
      <span aria-hidden className={cn("size-2 rounded-full", TONE_DOT[tone])} />
      {children}
    </span>
  );
}

/** A count beside a section heading: 13 px, regular, faint (DESIGN.md "Assistant type"). */
function Count({ value }: { readonly value: number }) {
  return (
    <span className="type-meta tabular-nums text-faint">
      {value.toLocaleString(getFormattingLocale())}
    </span>
  );
}

function MachineGroup({
  id,
  label,
  title,
  intro,
  count,
  children,
}: {
  readonly id: string;
  readonly label: string;
  readonly title: string;
  readonly intro: string;
  readonly count?: number;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  return (
    <section aria-label={label} data-machine-group={id} className="space-y-3.5">
      <div>
        <div className="flex items-center gap-2">
          <h2 className="type-assistant-section text-foreground">{title}</h2>
          {count !== undefined ? <Count value={count} /> : null}
        </div>
        <p className="mt-1.5 max-w-[62ch] type-body text-muted-foreground">{intro}</p>
      </div>
      {children}
    </section>
  );
}

/** The read-only "What agents can do here" column of a machine card. */
function AbilityList({ can }: { readonly can: (ability: Ability) => boolean }) {
  useUiTranslation();
  return (
    <div className="min-w-0 border-t border-line pt-3.5 min-[1180px]:border-t-0 min-[1180px]:border-l min-[1180px]:pt-0 min-[1180px]:pl-6">
      <h3 className="mb-1.5 type-secondary-emphasis text-faint">{translateUi("What agents can do here")}</h3>
      <ul className="grid gap-1.5">
        {ABILITIES.map(([ability, yes, no]) => {
          const on = can(ability);
          const Icon = on ? Check : X;
          return (
            <li key={ability} className={cn("flex items-center gap-2 type-body", on ? "text-foreground" : "text-faint")}>
              <Icon aria-hidden className={cn("size-[15px] shrink-0", on ? "text-done" : "text-faint")} />
              {translateUi(on ? yes : no)}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** Own computers: a laptop for Mac and Windows, a server for the rest (as in the mockup). */
function ComputerIcon({ os }: { readonly os?: string | null }) {
  return /darwin|mac|win/i.test(os ?? "") ? <Laptop /> : <Server />;
}

function MachineCardFrame({
  icon,
  title,
  meta,
  state,
  say,
  children,
  actions,
  abilities,
}: {
  readonly icon: ReactNode;
  readonly title: ReactNode;
  readonly meta: ReactNode;
  readonly state: ReactNode;
  readonly say: ReactNode;
  readonly children?: ReactNode;
  readonly actions: ReactNode;
  readonly abilities?: ReactNode;
}) {
  return (
    <article
      className={cn(
        ASSISTANT_BOX,
        "grid grid-cols-[minmax(0,1fr)] gap-6 rounded-[18px] p-5",
        abilities && "min-[1180px]:grid-cols-[minmax(0,1fr)_280px]",
      )}
    >
      <div className="flex min-w-0 flex-col gap-3">
        <div className="flex items-start gap-3.5">
          <span aria-hidden className="grid size-11 shrink-0 place-items-center rounded-[12px] bg-overlay-strong text-foreground [&_svg]:size-[22px]">
            {icon}
          </span>
          <div className="min-w-0 flex-1">
            {title}
            <p className="type-body break-words text-faint">{meta}</p>
          </div>
          {state}
        </div>
        <p className="type-body text-muted-foreground">{say}</p>
        {children}
        <div className="mt-auto flex flex-wrap gap-2">{actions}</div>
      </div>
      {abilities}
    </article>
  );
}

/*
 * The card's badges (version update, isolation, sharing) as the mockup's
 * pills: 24 px tall, fully round, 13 px text. The shared Badge keeps its
 * Studio look elsewhere; here its neutral fill stays no darker than the card.
 */
const BADGE_PILLS =
  "[&>div]:h-6 [&>div]:rounded-full [&>div]:px-2.5 [&>div]:py-0 [&>div]:text-13 [&>.bg-muted]:border-line [&>.bg-muted]:bg-overlay-strong";

const CARD_TITLE = "line-clamp-2 type-subheading tracking-[-0.01em] break-words text-foreground";

function MachineCard({
  node,
  onSettings,
  onActivity,
  onReconnect,
  update,
}: {
  readonly node: NodeInfo;
  readonly onSettings: () => void;
  readonly onActivity: () => void;
  readonly onReconnect: () => void;
  readonly update?: MachineUpdateStatus;
}) {
  useUiTranslation();
  const machine = node.machine!;
  const browser = Boolean(machine.browser ?? machine.computer);
  const desktop = machine.computer || machine.browser;
  const tone: Tone = node.is_connected ? "ok" : node.status === "draining" ? "warn" : "idle";
  const word = node.is_connected
    ? translateUi("Online")
    : node.status === "draining"
      ? translateUi("Draining")
      : translateUi("Offline");
  const say = node.is_connected
    ? machine.computer && !machine.computer_ready
      ? translateUi("Your agents can use it now. Screen control needs permission or a display on that computer.")
      : translateUi("Your agents can use it now.")
    : node.status === "draining"
      ? translateUi("Finishing its current work and not taking new work.")
      : translateUi("Not connected. Start NyxID on that computer to reconnect.");
  return (
    <MachineCardFrame
      icon={<ComputerIcon os={machine.os} />}
      title={
        <h3 data-machine-card-title="" title={node.name} className={CARD_TITLE}>
          {node.name}
        </h3>
      }
      meta={`${node.owner.display_name} · ${machine.os} / ${machine.arch}`}
      state={<StateWord tone={tone}>{word}</StateWord>}
      say={say}
      actions={
        <>
          {desktop && node.is_connected ? (
            <AssistantButton asChild size="sm">
              <Link
                to="/assistant/machines/$nodeId/desktop"
                params={{ nodeId: node.id }}
              >
                <Monitor aria-hidden />{translateUi("Open desktop")}</Link>
            </AssistantButton>
          ) : null}
          {!node.is_connected && node.status !== "draining" ? (
            <AssistantButton
              variant="quiet"
              aria-haspopup="dialog"
              onClick={onReconnect}
            >{translateUi("How to reconnect")}</AssistantButton>
          ) : null}
          <AssistantButton variant="quiet" onClick={onActivity}>
            <History aria-hidden />{translateUi("Activity")}</AssistantButton>
          <AssistantButton
            variant="quiet"
            onClick={onSettings}
            aria-label={translateUi("Settings for {{value1}}", { value1: node.name })}
          >
            <Settings aria-hidden />{translateUi("Settings")}</AssistantButton>
        </>
      }
      abilities={
        <AbilityList
          can={(ability) =>
            ability === "browser" ? browser : Boolean(machine[ability])
          }
        />
      }
    >
      <div className={cn(ROW_GAP, BADGE_PILLS)}>
        <span className="type-meta tabular-nums text-faint">
          v{node.metadata?.agent_version ?? translateUi("unknown")}
        </span>
        {update?.update_available ? (
          <Badge variant="warning">{translateUi("Update available (")}{update.target_version})
          </Badge>
        ) : null}
        <MachineIsolationBadge machine={machine} />
        <MachineSharingBadge />
      </div>
    </MachineCardFrame>
  );
}

/** "Hosted by NyxID · 2 processors, 4 GB memory, 20 GB storage". */
function hostedSpec(machine: RemoteMachine) {
  const { cpu_millis, memory_mib, workspace_gib } = machine.profile;
  return translateUi("Hosted by NyxID · {{value1}} processors, {{value2}} GB memory, {{value3}} GB storage", {
    value1: cpu_millis / 1000,
    value2: memory_mib / 1024,
    value3: workspace_gib,
  });
}

function RemoteMachineCard({
  machine,
  node,
  billingAvailable,
  onOpen,
}: {
  readonly machine: RemoteMachine;
  readonly node?: NodeInfo;
  /** Whether this person can buy credits here (the Add credits action). */
  readonly billingAvailable: boolean;
  readonly onOpen: (id: string) => void;
}) {
  useUiTranslation();
  const name = machine.name ?? machine.sandbox_name;
  const [tone, word, say] = REMOTE_STATE[machine.resource_state];
  const label = (value: string) =>
    value.replaceAll("_", " ").replace(/^./, (c) => c.toUpperCase());
  // The same rule as the detail sheet: a desktop needs a connected node with a
  // browser or screen, a live runtime and active execution authorization.
  const desktop =
    node &&
    (node.machine?.browser || node.machine?.computer) &&
    node.is_connected &&
    ["ready", "degraded"].includes(machine.resource_state) &&
    machine.authorization_state === "active";
  // A paused machine whose billing is on hold needs credits before it can
  // resume; the top-up itself happens in the account's Billing panel.
  const needsCredits =
    billingAvailable &&
    machine.resource_state === "paused" &&
    machine.billing_state === "suspended";
  const viewLabel = translateUi("View {{value1}}", { value1: name });
  const capabilities = machine.capabilities;
  return (
    <MachineCardFrame
      icon={<Cloud />}
      title={<h3 title={name} className={CARD_TITLE}>{name}</h3>}
      meta={hostedSpec(machine)}
      state={<StateWord tone={tone}>{translateUi(word)}</StateWord>}
      say={
        needsCredits
          ? translateUi("Not running. Billing is on hold, so add credits before you resume it. Your files stay saved.")
          : translateUi(say)
      }
      actions={
        desktop || needsCredits ? (
          <>
            {desktop ? (
              <AssistantButton asChild size="sm">
                <Link
                  to="/assistant/machines/$nodeId/desktop"
                  params={{ nodeId: machine.node_id }}
                >
                  <Monitor aria-hidden />{translateUi("Open desktop")}</Link>
              </AssistantButton>
            ) : (
              <AddCreditsButton />
            )}
            <AssistantButton variant="quiet" aria-haspopup="dialog" onClick={() => onOpen(machine.node_id)} aria-label={viewLabel}>{translateUi("View details")}</AssistantButton>
          </>
        ) : (
          <AssistantButton size="sm" aria-haspopup="dialog" onClick={() => onOpen(machine.node_id)} aria-label={viewLabel}>{translateUi("View details")}</AssistantButton>
        )
      }
      abilities={
        capabilities ? (
          <AbilityList can={(ability) => capabilities.includes(ability)} />
        ) : undefined
      }
    >
      <p className="type-meta tabular-nums text-faint">{translateUi("Billing: ")}{label(machine.billing_state)}{translateUi(" · Authorization:")}{" "}
        {label(machine.authorization_state)}
      </p>
    </MachineCardFrame>
  );
}

/** Opens the account's Billing panel at Add credits (the real top-up flow). */
function AddCreditsButton() {
  useUiTranslation();
  const account = useAccountPanel();
  return (
    <AssistantButton
      size="sm"
      onClick={(event) =>
        void account.open(
          "billing",
          { panelTab: "billing", panelAction: "topup" },
          event.currentTarget,
        )
      }
    >
      <Plus aria-hidden />{translateUi("Add credits")}</AssistantButton>
  );
}

/**
 * A machine side panel (DESIGN.md "Side panels"): the same floating sheet as
 * the automation history and plugin panels (420 px, 12 px from the edges,
 * 20 px corners, light scrim), with a header, a scrolling body and a footer
 * behind a hairline. Unlike `PluginSidePanel` it keeps the grouped-sheet
 * draft guard, so closing with unsaved settings still asks first.
 */
function MachinePanel(props: MachinePanelProps) {
  return (
    <GroupedDraftBoundary navigation={props.open}>
      <GroupedFormContext.Provider value={null}>
        <MachinePanelFrame {...props} />
      </GroupedFormContext.Provider>
    </GroupedDraftBoundary>
  );
}

interface MachinePanelProps {
  readonly open: boolean;
  readonly onClose: () => void;
  readonly icon: ReactNode;
  readonly title: ReactNode;
  /**
   * The dialog's accessible name when it differs from the visible title, so
   * a panel that now shows the machine's name keeps its established name.
   */
  readonly accessibleName?: string;
  readonly description: ReactNode;
  readonly children: ReactNode;
  readonly footer?: ReactNode;
  /** A footer slot the body can portal its actions into. */
  readonly footerRef?: Ref<HTMLDivElement>;
  /**
   * `false` when the body scrolls itself (machine settings keeps its own
   * scroller so its save bar stays pinned under it as the footer).
   */
  readonly scroll?: boolean;
}

function MachinePanelFrame({
  open,
  onClose,
  icon,
  title,
  accessibleName,
  description,
  children,
  footer,
  footerRef,
  scroll = true,
}: MachinePanelProps) {
  useUiTranslation();
  const nameId = useId();
  const guard = useGroupedDraftGuard();
  const layer = useOverlayLayer();
  const opener = useRef<HTMLElement | null>(null);
  return (
    <DialogPrimitive.Root
      open={open}
      onOpenChange={(next) => {
        if (next) return;
        if (!guard) onClose();
        else
          void guard.confirmDiscard().then((discard) => {
            if (discard) onClose();
          });
      }}
    >
      <OverlayLayer layer={layer}>
        <DialogPrimitive.Portal>
          <DialogPrimitive.Overlay
            style={{ zIndex: layer - 1 }}
            className="fixed inset-0 bg-[rgba(23,23,26,0.16)] duration-200 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:fade-out-0"
          />
          <DialogPrimitive.Content
            style={{ zIndex: layer }}
            {...(accessibleName ? { "aria-labelledby": nameId } : {})}
            onOpenAutoFocus={() => {
              opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
            }}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              // The opener can be gone (a deleted machine's card); then focus stays put.
              if (opener.current?.isConnected) opener.current.focus({ preventScroll: true });
              opener.current = null;
            }}
            className={cn(
              "fixed top-3 right-3 bottom-3 flex w-[min(420px,calc(100vw-24px))] flex-col overflow-hidden rounded-[20px] border border-line bg-panel text-foreground shadow-[0_30px_60px_-30px_rgba(23,23,26,0.5)] outline-none",
              "ease-out-strong data-[state=open]:duration-300 data-[state=closed]:duration-200 data-[state=open]:animate-in data-[state=open]:slide-in-from-right-8 data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right-8 data-[state=closed]:fade-out-0 motion-reduce:[--tw-enter-translate-x:0]! motion-reduce:[--tw-exit-translate-x:0]!",
            )}
          >
            {accessibleName ? <span id={nameId} hidden>{accessibleName}</span> : null}
            <div className="flex shrink-0 items-start gap-3 px-[18px] pt-[18px]">
              <span aria-hidden className={cn(PLUGIN_ICON_TILE, "[&_svg]:size-5")}>{icon}</span>
              <div className="min-w-0 flex-1">
                <DialogPrimitive.Title className="line-clamp-4 break-words type-subheading tracking-[-0.01em] text-foreground">
                  {title}
                </DialogPrimitive.Title>
                <DialogPrimitive.Description className="line-clamp-2 type-body break-words text-faint">
                  {description}
                </DialogPrimitive.Description>
              </div>
              <DialogPrimitive.Close asChild>
                <AssistantButton variant="text" size="icon" aria-label={translateUi("Close")} className="rounded-[10px] text-faint">
                  <X aria-hidden />
                </AssistantButton>
              </DialogPrimitive.Close>
            </div>
            <CompactTitleProvider>
              <div
                className={cn(
                  "min-h-0 flex-1",
                  scroll
                    ? "assistant-scrollbar overflow-y-auto px-[18px] pt-3.5 pb-[18px]"
                    : "flex flex-col pt-3.5",
                  // A body's own save bar becomes the panel footer.
                  "[&_[data-grouped-save-bar]]:justify-start [&_[data-grouped-save-bar]]:border-line [&_[data-grouped-save-bar]]:bg-panel [&_[data-grouped-save-bar]]:px-[18px] [&_[data-grouped-save-bar]]:py-3.5",
                )}
              >
                {children}
              </div>
            </CompactTitleProvider>
            <div
              ref={footerRef}
              className="flex shrink-0 flex-wrap items-center gap-2 border-t border-line px-[18px] py-3.5 empty:hidden"
            >
              {footer}
            </div>
            <GroupedDraftDialog />
          </DialogPrimitive.Content>
        </DialogPrimitive.Portal>
      </OverlayLayer>
    </DialogPrimitive.Root>
  );
}

/** Real reconnect steps for a paired computer that has gone offline. */
function ReconnectSteps({ name }: { readonly name: string }) {
  useUiTranslation();
  return (
    <ol className="grid list-decimal gap-3 pl-5 type-body text-muted-foreground marker:text-faint">
      <li>{translateUi("Turn on {{value1}} and check it's connected to the internet.", { value1: name })}</li>
      <li>
        {translateUi("Start NyxID on it. If you set it up from a terminal, run this there:")}
        <code className="mt-1.5 block rounded-lg bg-overlay-strong px-3 py-2 font-mono text-13 break-all text-foreground">
          nyxid node daemon start
        </code>
      </li>
      <li>{translateUi("If NyxID runs in Docker on that computer, start its container again.")}</li>
      <li>{translateUi("Keep this page open. It shows Online here a few seconds after it reconnects.")}</li>
    </ol>
  );
}

export function MachinesPage() {
  useUiTranslation();
  return (
    <GroupedPage>
      <MachinesContent />
    </GroupedPage>
  );
}

function MachinesContent() {
  useUiTranslation();
  const remoteAdmission = useRemoteMachineAdmission();
  const navigate = useNavigate();
  const search = parseMachinesSearch(
    useSearch({ strict: false }) as Record<string, unknown>,
  );
  const nodes = useNodes({ pollIntervalMs: 5000 });
  const updates = useMachineUpdates();
  const remote = useRemoteMachines();
  const orgs = useOrgs();
  const userId = useAuthStore((state) => state.user?.id);
  const billingAvailable = useAuthStore((state) => isBillingAvailable(state.user));
  const [activityId, setActivityId] = useState<string>();
  const [reconnectId, setReconnectId] = useState<string>();
  // Footers the panel bodies portal their actions into.
  const [detailFooter, setDetailFooter] = useState<HTMLDivElement | null>(null);
  const [activityFooter, setActivityFooter] = useState<HTMLDivElement | null>(null);
  const [selectedId, setSelectedId] = useState<string | undefined>(
    search.machine,
  );
  const [linkedMachine, setLinkedMachine] = useState(search.machine);
  if (linkedMachine !== search.machine) {
    setLinkedMachine(search.machine);
    setSelectedId(search.machine);
  }
  const tab = search.tab ?? "machines";
  const adminOrgs = new Set(
    orgs.data?.filter((org) => org.your_role === "admin").map((org) => org.id),
  );
  const hostedMachines = remote.data ?? [];
  const hostedIds = new Set(hostedMachines.map((machine) => machine.node_id));
  const machines = (nodes.data ?? []).filter(
    (node) =>
      node.machine &&
      node.metadata?.provisioning_source !== "remote_machine" &&
      !hostedIds.has(node.id) &&
      (node.owner.id === userId ||
        (node.owner.kind === "org" && adminOrgs.has(node.owner.id))),
  );
  const selected = machines.find((node) => node.id === selectedId);
  const selectedRemote = hostedMachines.find(
    (machine) => machine.node_id === selectedId,
  );
  // Deleted resources leave the active list but retain an owner-readable
  // tombstone. Resolve direct links independently so cleanup stays reviewable.
  const remoteDetailId =
    selectedRemote?.node_id ??
    (selectedId &&
    selectedId === search.machine &&
    !selected &&
    !nodes.isPending
      ? selectedId
      : undefined);
  const ownedNode = (id: string) =>
    nodes.error
      ? undefined
      : nodes.data?.find((node) => node.id === id && node.owner.id === userId);
  const selfLoading = nodes.isPending || orgs.isPending;
  const selfError = nodes.error || orgs.error;
  // One empty state for the whole page once both lists are known to be empty.
  const noMachines =
    !remote.isPending &&
    !remote.error &&
    !hostedMachines.length &&
    !selfLoading &&
    !selfError &&
    !machines.length;
  const activityNode = machines.find((node) => node.id === activityId);
  const reconnectNode = machines.find((node) => node.id === reconnectId);
  const closeRemote = () => {
    setSelectedId(undefined);
    void navigate({ to: "/assistant/machines", search: {} });
  };
  function openRemote(machineId: string, operationId?: string) {
    setSelectedId(machineId);
    void navigate({
      to: "/assistant/machines",
      search: { machine: machineId, operation: operationId },
    });
  }
  return (
    <div className={cn(ASSISTANT_PAGE_WIDTH, "w-full min-w-0 pt-2.5")}>
      <header className="mb-8 flex flex-wrap items-end gap-4">
        <div className="min-w-0 flex-1">
          <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            {translateUi("Workspace · Machines")}
          </div>
          <h1 className="type-assistant-headline text-foreground">
            {translateUi("Computers your agents")} <em>{translateUi("can use")}</em>.
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("Computers your agents can work on: ours in the cloud, or your own.")}
          </p>
        </div>
        {tab === "machines" ? (
          <div className="flex flex-wrap gap-2">
            {remoteAdmission && (
              <AssistantButton
                variant="quiet"
                size="default"
                onClick={() =>
                  void navigate({
                    to: "/assistant/machines/new",
                    search: { where: "hosted" },
                  })
                }
              >
                <Cloud aria-hidden />{translateUi("Create remote machine")}</AssistantButton>
            )}
            <AssistantButton
              onClick={() =>
                void navigate({ to: "/assistant/machines/new" })
              }
            >
              <Plus aria-hidden />{translateUi("Add a machine")}</AssistantButton>
          </div>
        ) : null}
      </header>
      <AssistantTabs
        value={tab}
        onValueChange={(next) =>
          void navigate({
            to: "/assistant/machines",
            search: { tab: next === "logins" ? "logins" : undefined },
          })
        }
      >
        <AssistantTabList className="mb-6" aria-label={translateUi("Machines and saved logins")}>
          <AssistantTab value="machines">{translateUi("Machines")}</AssistantTab>
          <AssistantTab value="logins">{translateUi("Saved logins")}</AssistantTab>
        </AssistantTabList>
        <AssistantTabPanel value="machines" className="space-y-8">
          {noMachines ? (
            <div className="rounded-[18px] border border-dashed border-line-strong px-7 py-8 text-center">
              <h2 className="type-subheading text-foreground">{translateUi("No computers yet")}</h2>
              <p className="mx-auto mt-1.5 mb-4 max-w-[48ch] text-15 text-muted-foreground">
                {translateUi("Give your agents a computer to work on. Use one of ours in the cloud, or connect one of your own.")}
              </p>
              {!remote.discoveryComplete && (
                <p role="status" className="mb-4 type-body text-muted-foreground">{translateUi("Complete remote Machine discovery is not confirmed by this server.")}</p>
              )}
              <div className="flex flex-wrap justify-center gap-2">
                {remoteAdmission && (
                  <AssistantButton
                    size="sm"
                    onClick={() =>
                      void navigate({
                        to: "/assistant/machines/new",
                        search: { where: "hosted" },
                      })
                    }
                  >
                    <Cloud aria-hidden />{translateUi("Get a cloud computer")}</AssistantButton>
                )}
                <AssistantButton
                  variant="quiet"
                  onClick={() => void navigate({ to: "/assistant/machines/new" })}
                >{translateUi("Connect my computer")}</AssistantButton>
              </div>
            </div>
          ) : (
            <>
          <MachineGroup
            id="remote"
            label={translateUi("Remote machines")}
            title={translateUi("NyxID cloud computers")}
            intro={translateUi("Computers we run for you. You only pay while they're running.")}
            count={!remote.isPending && !remote.error ? hostedMachines.length : undefined}
          >
            {!remote.isPending &&
              !remote.error &&
              !remote.discoveryComplete && (
                <p role="status" className="type-body text-muted-foreground">{translateUi("Complete remote Machine discovery is not confirmed by this server.")}</p>
              )}
            {remote.isPending ? (
              <p role="status" className="type-body text-muted-foreground">{translateUi("Loading remote machines…")}</p>
            ) : remote.error ? (
              <ErrorBanner
                message={translateUi("Remote machine management could not be loaded. This deployment may not expose it yet.")}
                onRetry={() => void remote.refetch()}
              />
            ) : hostedMachines.length ? (
              <div className="grid gap-3">
                {hostedMachines.map((machine) => (
                  <RemoteMachineCard
                    key={machine.node_id}
                    machine={machine}
                    node={ownedNode(machine.node_id)}
                    billingAvailable={billingAvailable}
                    onOpen={openRemote}
                  />
                ))}
              </div>
            ) : (
              <p className={ASSISTANT_QUIET_BOX}>{translateUi("No remote machines. Check your free slot and the configured profile before creating one.")}</p>
            )}
          </MachineGroup>
          <MachineGroup
            id="self"
            label={translateUi("Self-hosted machines")}
            title={translateUi("Your own computers")}
            intro={translateUi("Computers you've connected. Your agents can only do what you allow here.")}
            count={!selfLoading && !selfError ? machines.length : undefined}
          >
            {selfLoading ? (
              <p role="status" className="type-body text-muted-foreground">{translateUi("Loading machines…")}</p>
            ) : null}
            {selfError ? (
              <p role="alert" className="type-body text-stop">{translateUi("Could not load machines.")}{" "}
                {nodes.error?.message ?? orgs.error?.message}
              </p>
            ) : null}
            {!selfLoading && !selfError && !machines.length ? (
              <p className={ASSISTANT_QUIET_BOX}>{translateUi("Add a machine to let NyxBot run commands, work with files and use a desktop.")}</p>
            ) : null}
            {machines.length ? (
              <div className="grid gap-3">
                {machines.map((node) => (
                  <MachineCard
                    key={node.id}
                    node={node}
                    update={updates.data?.find((row) => row.node_id === node.id)}
                    onSettings={() => setSelectedId(node.id)}
                    onActivity={() => setActivityId(node.id)}
                    onReconnect={() => setReconnectId(node.id)}
                  />
                ))}
              </div>
            ) : null}
          </MachineGroup>
            </>
          )}
        </AssistantTabPanel>
        <AssistantTabPanel value="logins">
          <SavedLoginsPage />
        </AssistantTabPanel>
      </AssistantTabs>
      <MachinePanel
        open={Boolean(remoteDetailId)}
        onClose={closeRemote}
        icon={<Cloud />}
        title={
          selectedRemote?.name ??
          selectedRemote?.sandbox_name ??
          translateUi("Remote machine details")
        }
        accessibleName={translateUi("Remote machine details")}
        description={
          selectedRemote
            ? hostedSpec(selectedRemote)
            : translateUi("Lifecycle, access, work history and billing for this machine.")
        }
        footerRef={setDetailFooter}
      >
        {remoteDetailId ? (
          <RemoteMachineDetail
            key={`${userId}:${remoteDetailId}:${search.operation ?? ""}:${search.confirmation ?? ""}`}
            operationId={search.operation}
            confirmationId={search.confirmation}
            machineId={remoteDetailId}
            onClose={closeRemote}
            initialMachine={selectedRemote}
            node={ownedNode(remoteDetailId)}
            actionsTarget={detailFooter}
            showName={!selectedRemote}
          />
        ) : null}
      </MachinePanel>
      <MachinePanel
        open={Boolean(activityId)}
        onClose={() => setActivityId(undefined)}
        icon={<History />}
        title={translateUi("Machine activity")}
        description={activityNode?.name}
        footerRef={setActivityFooter}
      >
        {activityId && (
          <MachineActivity
            key={activityId}
            nodeId={activityId}
            actionsTarget={activityFooter}
          />
        )}
      </MachinePanel>
      <MachinePanel
        open={Boolean(selected)}
        onClose={() => setSelectedId(undefined)}
        icon={<Settings />}
        title={translateUi("{{value1}} settings", { value1: selected?.name ?? "" })}
        description={translateUi("Control confirmations, saved-login typing and specialist access.")}
        scroll={false}
      >
        {selected ? (
          <MachineSettings
            key={selected.id}
            node={selected}
            canManage
            update={updates.data?.find((row) => row.node_id === selected.id)}
          />
        ) : null}
      </MachinePanel>
      <MachinePanel
        open={Boolean(reconnectNode)}
        onClose={() => setReconnectId(undefined)}
        icon={<ComputerIcon os={reconnectNode?.machine?.os} />}
        title={translateUi("How to reconnect")}
        description={reconnectNode?.name}
        footer={
          <AssistantButton variant="quiet" onClick={() => setReconnectId(undefined)}>{translateUi("Done")}</AssistantButton>
        }
      >
        {reconnectNode ? <ReconnectSteps name={reconnectNode.name} /> : null}
      </MachinePanel>
    </div>
  );
}
