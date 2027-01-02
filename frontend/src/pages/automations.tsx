import { AutomationTransferAction, AutomationTransferNote, AutomationWebhookSetup } from "@/components/shared/automation-transfer";
import { ACCOUNT_PANEL_KEYS } from "@/lib/assistant/account-panel-search";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { useNotificationSettings, usePushDevices } from "@/hooks/use-approvals";
import { automationExecutionStatus, automationRunStatus, automationPushStatus, automationPushMessage } from "@/lib/automation-status";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { Label } from "@/components/ui/label";
import { describeChanges, labelValue } from "@/lib/grouped-form-changes";
import { formatCapacityWait } from "@/lib/assistant/capacity-wait";
import { modelFailureMessage, storedError } from "@/lib/assistant/nyxagent-transport";
import { Link, useSearch } from "@tanstack/react-router";
import { parseAutomationSearch } from "@/lib/automation-search";
import { browserTimezone, formatAutomationTime } from "@/lib/automation-time";
import { friendlyTime } from "@/lib/friendly-time";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { TimezoneSelect } from "@/components/shared/timezone-select";
import { AutomationDateTime } from "@/components/shared/automation-date-time";
import {
  Select,
  SelectValue,
  SelectContent,
  SelectItem,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { AutomationPreferences } from "@/components/assistant/automation-preferences";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { AssistantButton } from "@/components/assistant/ui/button";
import { TunedSwitch } from "@/components/assistant/ui/tuned-switch";
import { ASSISTANT_BOX, ASSISTANT_PAGE_WIDTH } from "@/components/assistant/ui/surfaces";
import { OverlayLayer } from "@/components/ui/overlay-layer";
import { DialogFocusReturnContext } from "@/components/ui/dialog-focus-return";
import { useOverlayLayer } from "@/lib/overlay-layer";
import { cn } from "@/lib/utils";
import { useEffect, useId, useRef, useState, type ComponentType, type ReactNode } from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  Bell,
  Clock,
  MessageSquare,
  Monitor,
  Play,
  Plus,
  Send,
  Smartphone,
  Webhook,
  X,
} from "lucide-react";
import { toast } from "sonner";
import {
  useCreateTrigger,
  useDeleteTrigger,
  useTriggers,
  useUpdateTrigger,
} from "@/hooks/use-triggers";
import {
  isAutomationHistoryAccessError,
  useAutomationChats,
  useAutomationRuns,
  useAutomationSetup,
  useCancelAutomationRun,
  useRunAutomation,
  useSchedulePreview,
  type AutomationSetup,
} from "@/hooks/use-automations";
import {
  useNyxBotAgents,
  useNyxBotSettings,
  useUpdateNyxBotSettings,
} from "@/hooks/use-nyxbot-agents";
import {
  automationDefaults,
  automationFormSchema,
  automationRequest,
  formSchedule,
  type AutomationForm,
  type ScheduleSpec,
  type TriggerRun,
} from "@/schemas/automations";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type { TriggerResponse, TriggerStatus } from "@/schemas/triggers";
import { ErrorBanner } from "@/components/shared/error-banner";
import {
  OneTimeSecretDialog,
  type OneTimeSecretValue,
} from "@/components/shared/one-time-secret-dialog";
import { Button } from "@/components/ui/button";
import { Form, useAppForm } from "@/components/ui/form";
import {
  Dialog,
  DialogContent,
  DialogBody,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog";
import {
  GroupedList,
  GroupedRow,
  GroupedInput,
  GroupedTextarea,
  GroupedSelectTrigger,
  GroupedDisclosure,
  GroupedFooter,
} from "@/components/ui/grouped-list";
import { GroupedDialogActions } from "@/components/ui/grouped-form";
import {
  GroupedPage,
  GroupedDialog,
  GroupedDialogContent,
} from "@/components/ui/grouped-dialog";
import {
  SegmentedControl,
  SegmentedControlList,
  SegmentedControlTrigger,
} from "@/components/ui/segmented-control";

const message = (e: unknown) =>
  e instanceof Error ? e.message : "Could not save automation";

/** Focus ring shared by every control on this page (DESIGN.md "Interaction Rules"). */
const FOCUS = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep";

/** A starting point offered in the empty state; the form opens filled in with it. */
interface AutomationIdea {
  readonly chip: string;
  readonly label: string;
  readonly instruction: string;
  readonly source: "schedule" | "webhook";
  /** Cron for a schedule idea, in the owner's time zone. */
  readonly expression?: string;
}

const AUTOMATION_IDEAS: readonly AutomationIdea[] = [
  {
    chip: "Send me a morning brief every weekday",
    label: "Morning brief",
    instruction: "Send me a short morning brief: today's meetings, the unread email that needs me and anything due today.",
    source: "schedule",
    expression: "0 8 * * 1-5",
  },
  {
    chip: "Sum up my sales every Friday",
    label: "Weekly sales summary",
    instruction: "Add up this week's sales and send me a short summary with the total and anything unusual.",
    source: "schedule",
    expression: "30 17 * * 5",
  },
  {
    chip: "Reply to new Google reviews",
    label: "Reply to new Google reviews",
    instruction: "When a new Google review comes in, draft a friendly reply and ask me before posting it.",
    source: "webhook",
  },
];

export function AutomationsPage() {
  useUiTranslation();
  return (
    <GroupedPage>
      <AutomationsContent />
    </GroupedPage>
  );
}

/** One line under a card or panel title: where the next run stands, then the last result. */
function nextRunText(row: TriggerResponse, status: TriggerStatus, zone: string) {
  return row.source === "webhook"
    ? translateUi("Runs on webhook events")
    : status !== "active"
      ? translateUi("Schedule paused")
      : row.next_run_at
        ? translateUi("Next: {{value1}}", { value1: formatAutomationTime(row.next_run_at, zone) })
        : translateUi("No run scheduled");
}

function lastRunText(row: TriggerResponse) {
  return row.last_run?.outcome
    ? translateUi("Last run: {{value1}}", { value1: automationRunStatus(row.last_run) })
    : translateUi("Not run yet");
}

const EVERY_TEXT = {
  minutes: ["Every minute", "Every {{value1}} minutes"],
  hours: ["Every hour", "Every {{value1}} hours"],
  days: ["Every day", "Every {{value1}} days"],
} as const;

/**
 * The schedule in plain words for the card chip. Common calendar schedules
 * ("0 8 * * 1-5") read as words; anything else shows its expression.
 */
function scheduleText(row: TriggerResponse) {
  const schedule = row.schedule;
  if (row.source === "webhook" || !schedule) return translateUi("When a webhook event arrives");
  // The date of a one-time run shows as "Next:" while it is on; a paused card never shows it as upcoming.
  if (schedule.kind === "at") return translateUi("Once");
  if (schedule.kind === "every") {
    const [one, many] = EVERY_TEXT[schedule.unit];
    return schedule.amount === 1 ? translateUi(one) : translateUi(many, { value1: schedule.amount });
  }
  const match = /^(\d{1,2}) (\d{1,2}) \* \* (\*|1-5|[0-7])$/.exec(schedule.expression.trim());
  const minute = Number(match?.[1]), hour = Number(match?.[2]);
  if (!match || minute > 59 || hour > 23) return translateUi("Calendar: {{value1}}", { value1: schedule.expression });
  const locale = getFormattingLocale();
  const time = new Intl.DateTimeFormat(locale, { timeStyle: "short", timeZone: "UTC" }).format(Date.UTC(2000, 0, 1, hour, minute));
  if (match[3] === "*") return translateUi("Every day, {{value1}}", { value1: time });
  if (match[3] === "1-5") return translateUi("Weekdays, {{value1}}", { value1: time });
  // 2 January 2000 was a Sunday, so day n of the cron week is 2 + n.
  const day = new Intl.DateTimeFormat(locale, { weekday: "long", timeZone: "UTC" }).format(Date.UTC(2000, 0, 2 + (Number(match[3]) % 7)));
  return translateUi("Every {{value1}}, {{value2}}", { value1: day, value2: time });
}

type Icon = ComponentType<{ className?: string; "aria-hidden"?: boolean }>;

/** Where the result arrives, for the second chip and the avatar fallback. */
function destination(row: TriggerResponse): { readonly icon: Icon; readonly text: string } {
  const delivery = row.delivery;
  if (delivery.type === "assistant") {
    return delivery.deliver_to.type === "chat"
      ? { icon: Send, text: translateUi("Channel chat") }
      : delivery.deliver_to.type === "notification"
        ? { icon: Smartphone, text: translateUi("Mobile push") }
        : { icon: MessageSquare, text: translateUi("Web thread") };
  }
  return delivery.type === "agent"
    ? { icon: Monitor, text: translateUi("Device agent") }
    : delivery.type === "notification"
      ? { icon: Bell, text: translateUi("Notification") }
      : { icon: Webhook, text: translateUi("Webhook") };
}

/** The agent's face, or the delivery icon on a quiet circle for automations without an agent. */
function AutomationFace({ row, agent }: { readonly row: TriggerResponse; readonly agent?: AssistantAgent }) {
  if (agent) return <AgentAvatar agent={agent} size="xl" className="size-10" />;
  const { icon: DeliveryIcon } = destination(row);
  return (
    <span aria-hidden className="grid size-10 shrink-0 place-items-center rounded-full bg-quiet text-muted-foreground">
      <DeliveryIcon className="size-[18px]" aria-hidden />
    </span>
  );
}

function Chips({ row }: { readonly row: TriggerResponse }) {
  const { icon: DeliveryIcon, text } = destination(row);
  const chip = "inline-flex min-h-[30px] min-w-0 items-center gap-1.5 rounded-full bg-quiet px-3 py-[5px] type-body text-foreground break-words [&_svg]:size-[15px] [&_svg]:shrink-0";
  return (
    <span className="flex flex-wrap gap-2">
      <span className={chip}><Clock aria-hidden />{scheduleText(row)}</span>
      <span className={chip}><DeliveryIcon aria-hidden />{text}</span>
    </span>
  );
}

/** Warnings the owner may need to act on: a failed delivery and why the automation paused. */
function Warnings({ row }: { readonly row: TriggerResponse }) {
  useUiTranslation();
  return (
    <>
      {row.last_run?.notification_delivery && automationPushMessage(row.last_run.notification_delivery) && (
        <span className="block type-body text-ask">
          {automationPushMessage(row.last_run.notification_delivery)}
        </span>
      )}
      {row.transfer_setup ? <AutomationTransferNote row={row} /> : row.pause_reason && (
        <span className="block type-body text-ask">
          {automationPauseReason(row.pause_reason)}
        </span>
      )}
    </>
  );
}

function AutomationsContent() {
  useUiTranslation();
  const search = parseAutomationSearch(useSearch({ strict: false }));
  const setup = useAutomationSetup(search.setup);
  const settings = useNyxBotSettings();
  const zone = settings.data?.timezone ?? browserTimezone();
  const triggers = useTriggers();
  const agents = useNyxBotAgents();
  const update = useUpdateTrigger();
  const [editing, setEditing] = useState<"new" | null>(() =>
    search.setup ? "new" : null,
  );
  // An idea chip from the empty state that the create form starts from.
  const [idea, setIdea] = useState<AutomationIdea>();
  const [history, setHistory] = useState<TriggerResponse | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  // Switch changes show at once and settle when the list confirms them.
  const [pendingStatus, setPendingStatus] = useState<Readonly<Record<string, TriggerStatus>>>({});
  const [secrets, setSecrets] = useState<readonly OneTimeSecretValue[]>([]);
  const opener = useRef<HTMLElement | null>(null);
  const createButton = useRef<HTMLButtonElement>(null);
  const all = triggers.data?.triggers;
  const filterAgent = search.agent;
  const rows = (all ?? []).filter(
    (row) =>
      !filterAgent ||
      (row.delivery.type === "assistant" &&
        row.delivery.agent_id === filterAgent),
  );
  // A refreshed list settles the switches it now agrees with (or no longer lists).
  const [seenTriggers, setSeenTriggers] = useState(all);
  if (seenTriggers !== all) {
    setSeenTriggers(all);
    const settled = Object.keys(pendingStatus).filter((id) => {
      const row = all?.find((item) => item.id === id);
      return !row || row.status === pendingStatus[id];
    });
    if (settled.length) {
      const next = { ...pendingStatus };
      for (const id of settled) delete next[id];
      setPendingStatus(next);
    }
  }
  // The panel slides out before it unmounts and stops reading run history.
  useEffect(() => {
    if (historyOpen || !history) return;
    const timer = setTimeout(() => setHistory(null), 320);
    return () => clearTimeout(timer);
  }, [historyOpen, history]);
  const agentOf = (row: TriggerResponse) => {
    const delivery = row.delivery;
    return delivery.type === "assistant"
      ? agents.data?.agents.find((a) => a.id === delivery.agent_id)
      : undefined;
  };
  const target = (row: TriggerResponse) => {
    const delivery = row.delivery;
    return delivery.type === "assistant"
      ? (agentOf(row)?.name ?? translateUi("Agent"))
      : delivery.type === "agent"
        ? translateUi("Device agent")
        : delivery.type === "notification"
          ? translateUi("Notification")
          : translateUi("Webhook");
  };
  const restricted = (row: TriggerResponse) => agentOf(row)?.can_use === false;
  const statusOf = (row: TriggerResponse) => pendingStatus[row.id] ?? row.status;
  const settle = (id: string) =>
    setPendingStatus((old) => {
      if (!(id in old)) return old;
      const next = { ...old };
      delete next[id];
      return next;
    });
  function setActive(row: TriggerResponse, active: boolean) {
    const status: TriggerStatus = active ? "active" : "disabled";
    setPendingStatus((old) => ({ ...old, [row.id]: status }));
    void update
      .mutateAsync({ id: row.id, data: { status } })
      .then((result) => {
        if (result.trigger.status !== status) settle(row.id);
      })
      .catch((e: unknown) => {
        settle(row.id);
        toast.error(translateErrorMessage(message(e)));
      });
  }
  const panelRow = history ? (all?.find((row) => row.id === history.id) ?? history) : null;
  return (
    <div className={cn("pt-2.5", ASSISTANT_PAGE_WIDTH)}>
      <header className="mb-8 flex flex-wrap items-end gap-4">
        <div className="min-w-0 flex-1">
          <p className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            {translateUi("Workspace · Automations")}
          </p>
          <h1 className="type-assistant-headline text-foreground">
            {translateUi("Work that runs")} <em>{translateUi("on its own")}</em>.
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("Things your agents do for you on their own, on a schedule or when something happens.")}
          </p>
        </div>
        <AssistantButton ref={createButton} onClick={() => setEditing("new")}>
          <Plus aria-hidden />
          {translateUi("Create automation")}
        </AssistantButton>
      </header>
      <div className="mb-8">
        <AutomationPreferences variant="strip" />
      </div>
      <section aria-labelledby="automations-heading">
        <div className="mb-2.5 flex min-h-8 items-center gap-2">
          <h2 id="automations-heading" className="type-assistant-section text-foreground">
            {translateUi("Your automations")}
          </h2>
          {all ? (
            <span className="type-meta tabular-nums text-faint">{rows.length.toLocaleString(getFormattingLocale())}</span>
          ) : null}
        </div>
        {triggers.error && (
          <div className="mb-3">
            <ErrorBanner
              message={triggers.error.message}
              onRetry={() => void triggers.refetch()}
            />
          </div>
        )}
        {triggers.isPending ? (
          <Skeleton className="h-36 w-full rounded-[18px]" aria-label={translateUi("Loading automations")} />
        ) : rows.length === 0 ? (
          <div className="rounded-[18px] border border-dashed border-line-strong px-7 py-9 text-center">
            <p className="type-subheading text-foreground">{translateUi("No automations yet")}</p>
            <p className="mx-auto mt-1.5 mb-4 max-w-[46ch] text-15 text-muted-foreground">
              {translateUi("Ask NyxBot to schedule a task or create one here.")}
            </p>
            {!filterAgent && (
              <ul aria-label={translateUi("Ideas to start from")} className="flex flex-wrap justify-center gap-2">
                {AUTOMATION_IDEAS.map((item) => (
                  <li key={item.chip} className="min-w-0">
                    <button
                      type="button"
                      aria-haspopup="dialog"
                      className={cn(
                        "assistant-ui h-[34px] max-w-full cursor-pointer truncate rounded-full border border-line-strong bg-box px-3.5 type-body text-foreground transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.97] active:duration-100",
                        FOCUS,
                      )}
                      onClick={() => {
                        setIdea(item);
                        setEditing("new");
                      }}
                    >
                      {translateUi(item.chip)}
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : (
          <ul className="grid grid-cols-[minmax(0,1fr)] gap-3 min-[1180px]:grid-cols-2">
            {rows.map((row) => (
              <li key={row.id} className="flex min-w-0">
                <AutomationCard
                  row={row}
                  status={statusOf(row)}
                  agent={agentOf(row)}
                  target={target(row)}
                  zone={zone}
                  toggleDisabled={restricted(row) && statusOf(row) !== "active"}
                  onToggle={(active) => setActive(row, active)}
                  onOpen={(element) => {
                    opener.current = element;
                    setHistory(row);
                    setHistoryOpen(true);
                  }}
                />
              </li>
            ))}
          </ul>
        )}
        <Link
          className={cn("mt-[22px] inline-block rounded-sm type-body text-muted-foreground underline decoration-line-strong underline-offset-3", FOCUS)}
          to="/triggers"
        >{translateUi("Webhook secrets and delivery replay")}</Link>
      </section>
      {setup.error && <ErrorBanner message={setup.error.message} />}
      {search.setup && setup.isPending && (
        <Skeleton className="h-24 w-full" aria-label={translateUi("Loading setup")} />
      )}
      <DialogFocusReturnContext value>
        {editing && (!search.setup || setup.data) && (
          <AutomationEditor
            prefill={setup.data}
            idea={search.setup ? undefined : idea}
            watchId={search.setup}
            agentId={search.agent}
            onClose={() => {
              setEditing(null);
              setIdea(undefined);
            }}
            onSecrets={setSecrets}
          />
        )}
      </DialogFocusReturnContext>
      {panelRow && (
        <AutomationPanel
          key={panelRow.id}
          open={historyOpen}
          row={panelRow}
          status={statusOf(panelRow)}
          agent={agentOf(panelRow)}
          target={target(panelRow)}
          zone={zone}
          restricted={restricted(panelRow)}
          onToggle={(active) => setActive(panelRow, active)}
          onSecrets={setSecrets}
          onClose={() => setHistoryOpen(false)}
          onDeleted={() => {
            opener.current = null;
            setHistoryOpen(false);
          }}
          returnFocus={() => {
            const element = opener.current?.isConnected ? opener.current : createButton.current;
            element?.focus({ preventScroll: true });
          }}
        />
      )}
      <OneTimeSecretDialog
        open={secrets.length > 0}
        onOpenChange={(open) => {
          if (!open) setSecrets([]);
        }}
        values={secrets}
        title={translateUi("Automation secrets")}
        description={translateUi("Save these secrets now. They are shown only once.")}
      />
    </div>
  );
}

/**
 * An automation card (DESIGN.md "Assistant workspace pages"). The card
 * itself opens the history panel; the switch sits on top of it, outside the
 * button, so each stays its own control. A paused card fades with its switch.
 */
function AutomationCard({
  row,
  status,
  agent,
  target,
  zone,
  toggleDisabled,
  onToggle,
  onOpen,
}: {
  readonly row: TriggerResponse;
  readonly status: TriggerStatus;
  readonly agent?: AssistantAgent;
  readonly target: string;
  readonly zone: string;
  readonly toggleDisabled: boolean;
  readonly onToggle: (active: boolean) => void;
  readonly onOpen: (element: HTMLElement) => void;
}) {
  useUiTranslation();
  const id = useId();
  const off = status !== "active";
  const fade = cn("transition-opacity duration-200 ease-out", off && "opacity-55");
  return (
    <article
      className={cn(
        ASSISTANT_BOX,
        // No lift in dark: the glass box stands on its own (as in the mockup).
        "group/card relative flex w-full min-w-0 rounded-[18px] transition-[border-color,box-shadow,transform,translate,scale] duration-150 ease-out-strong dark:shadow-none",
        "has-[[data-card-open]:active]:scale-[0.985] has-[[data-card-open]:active]:duration-100",
      )}
    >
      <button
        type="button"
        data-card-open=""
        aria-labelledby={`${id}-title`}
        aria-describedby={`${id}-next`}
        aria-haspopup="dialog"
        className={cn("assistant-ui flex w-full min-w-0 cursor-pointer flex-col gap-3.5 rounded-[18px] p-4 text-left", FOCUS)}
        onClick={(event) => onOpen(event.currentTarget)}
      >
        <span className="flex items-start gap-3 pr-[54px]">
          <span className={fade}><AutomationFace row={row} agent={agent} /></span>
          <span className={cn("min-w-0 flex-1", fade)}>
            <span id={`${id}-title`} data-trigger-title="" className="line-clamp-2 type-subheading tracking-[-0.01em] break-words text-foreground">
              {row.label}
            </span>
            <span className="block truncate type-body text-faint">{target}</span>
          </span>
        </span>
        <span className={fade}><Chips row={row} /></span>
        <Warnings row={row} />
        <span className="mt-auto flex w-full min-w-0 items-center gap-2.5">
          <span id={`${id}-next`} className="min-w-0 flex-1 truncate type-body tabular-nums text-faint">
            {nextRunText(row, status, zone)} · {lastRunText(row)}
          </span>
          <span aria-hidden className="shrink-0 type-row-title text-foreground underline-offset-3 group-hover/card:underline">
            {translateUi("See history")}
          </span>
        </span>
      </button>
      <TunedSwitch
        className="absolute top-4 right-4"
        aria-label={row.label}
        checked={status === "active"}
        disabled={toggleDisabled}
        onCheckedChange={onToggle}
      />
    </article>
  );
}

/**
 * The run history side panel (DESIGN.md "Side panels"): slides in from the
 * right over a light scrim, keeps its actions in a footer with a divider, and
 * returns focus to the card that opened it.
 */
function AutomationPanel({
  open,
  row,
  status,
  agent,
  target,
  zone,
  restricted,
  onToggle,
  onSecrets,
  onClose,
  onDeleted,
  returnFocus,
}: {
  readonly open: boolean;
  readonly row: TriggerResponse;
  readonly status: TriggerStatus;
  readonly agent?: AssistantAgent;
  readonly target: string;
  readonly zone: string;
  readonly restricted: boolean;
  readonly onToggle: (active: boolean) => void;
  readonly onSecrets: (values: readonly OneTimeSecretValue[]) => void;
  readonly onClose: () => void;
  readonly onDeleted: () => void;
  readonly returnFocus: () => void;
}) {
  useUiTranslation();
  const layer = useOverlayLayer();
  const run = useRunAutomation();
  const remove = useDeleteTrigger();
  const [editing, setEditing] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const instruction = row.delivery.type === "assistant" ? row.delivery.instruction : "";
  return (
    <DialogPrimitive.Root
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <OverlayLayer layer={layer}>
        <DialogPrimitive.Portal>
          <DialogPrimitive.Overlay
            className="fixed inset-0 bg-[rgba(23,23,26,0.16)] duration-200 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:fade-out-0"
            style={{ zIndex: layer - 1 }}
          />
          <DialogPrimitive.Content
            className={cn(
              "fixed top-3 right-3 bottom-3 flex w-[min(420px,calc(100vw-24px))] flex-col overflow-hidden rounded-[20px] border border-line bg-panel shadow-[0_30px_60px_-30px_rgba(23,23,26,0.5)] outline-none",
              "ease-out-strong data-[state=open]:duration-300 data-[state=closed]:duration-200 data-[state=open]:animate-in data-[state=open]:slide-in-from-right-8 data-[state=open]:fade-in-0 data-[state=closed]:animate-out data-[state=closed]:slide-out-to-right-8 data-[state=closed]:fade-out-0 motion-reduce:[--tw-enter-translate-x:0]! motion-reduce:[--tw-exit-translate-x:0]!",
            )}
            style={{ zIndex: layer }}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              returnFocus();
            }}
          >
            <div className="flex items-start gap-3 px-[18px] pt-[18px]">
              <AutomationFace row={row} agent={agent} />
              <div className="min-w-0 flex-1">
                <DialogPrimitive.Title className="line-clamp-4 type-subheading tracking-[-0.01em] break-words text-foreground">
                  {row.label}
                </DialogPrimitive.Title>
                <p className="truncate type-body text-faint">{target}</p>
              </div>
              <DialogPrimitive.Close asChild>
                <AssistantButton variant="text" size="icon" className="rounded-[10px] text-faint" aria-label={translateUi("Close")}>
                  <X aria-hidden />
                </AssistantButton>
              </DialogPrimitive.Close>
            </div>
            <div className="assistant-scrollbar min-h-0 flex-1 overflow-y-auto px-[18px] pt-3.5 pb-[18px]">
              {instruction ? <p className="text-15 break-words text-muted-foreground">{instruction}</p> : null}
              <div className={cn(instruction && "mt-3")}><Chips row={row} /></div>
              <div className="mt-3.5 flex items-center justify-between gap-3 rounded-xl bg-overlay px-3.5 py-3">
                <span className="min-w-0 type-row-title text-foreground">
                  {status === "active"
                    ? translateUi("On. {{value1}}", { value1: nextRunText(row, status, zone) })
                    : translateUi("Paused")}
                </span>
                <TunedSwitch
                  aria-label={row.label}
                  checked={status === "active"}
                  disabled={restricted && status !== "active"}
                  onCheckedChange={onToggle}
                />
              </div>
              <div className="mt-3 space-y-1 empty:hidden"><Warnings row={row} /></div>
              <h3 className="mt-[18px] type-secondary-emphasis text-faint">{translateUi("Recent")}</h3>
              <DialogPrimitive.Description className="type-secondary text-faint">
                {translateUi("Up to 1,000 recent runs are retained for 90 days.")}
              </DialogPrimitive.Description>
              <AutomationRuns row={row} zone={zone} />
            </div>
            <div className="flex flex-wrap items-center gap-2 border-t border-line px-[18px] py-3.5">
              <AssistantButton
                size="sm"
                disabled={status !== "active" || run.isPending || restricted}
                onClick={() => {
                  void run
                    .mutateAsync(row.id)
                    .then(() => toast.success(translateUi("Run queued")))
                    .catch((e: unknown) => toast.error(translateErrorMessage(message(e))));
                }}
              >
                <Play aria-hidden />
                {translateUi("Run now")}
              </AssistantButton>
              <AssistantButton variant="quiet" onClick={() => setEditing(true)}>
                {translateUi("Change")}
              </AssistantButton>
              {row.delivery.type === "assistant" && !row.transfer_setup && <AutomationTransferAction row={row} />}
              {row.transfer_setup && row.source === "webhook" && <AutomationWebhookSetup row={row} onSecrets={onSecrets} />}
              <AssistantButton variant="deny" className="ml-auto" onClick={() => setDeleting(true)}>
                {translateUi("Delete")}
              </AssistantButton>
            </div>
            {/* Dialogs opened from the panel return focus to the button that opened them. */}
            <DialogFocusReturnContext value>
              {editing && (
                <AutomationEditor
                  row={row}
                  onClose={() => setEditing(false)}
                  onSecrets={onSecrets}
                />
              )}
            <Dialog open={deleting} onOpenChange={setDeleting}>
              <DialogContent>
                <DialogHeader>
                  <DialogTitle>{translateUi("Delete ")}{row.label}?</DialogTitle>
                  <DialogDescription>{translateUi("Future runs stop. Existing run threads remain available.")}</DialogDescription>
                </DialogHeader>
                <DialogFooter>
                  <Button variant="outline" onClick={() => setDeleting(false)}>{translateUi("Cancel")}</Button>
                  <Button
                    variant="destructive"
                    disabled={remove.isPending}
                    onClick={() => {
                      void remove
                        .mutateAsync(row.id)
                        .then(() => {
                          setDeleting(false);
                          onDeleted();
                        })
                        .catch((e: unknown) => toast.error(translateErrorMessage(message(e))));
                    }}
                  >{translateUi("Delete")}</Button>
                </DialogFooter>
              </DialogContent>
            </Dialog>
            </DialogFocusReturnContext>
          </DialogPrimitive.Content>
        </DialogPrimitive.Portal>
      </OverlayLayer>
    </DialogPrimitive.Root>
  );
}

export function AutomationEditor({
  row,
  prefill,
  idea,
  watchId,
  agentId,
  onClose,
  onSecrets,
}: {
  readonly row?: TriggerResponse;
  readonly prefill?: AutomationSetup;
  /** An empty-state idea the new automation starts from (name, task, schedule). */
  readonly idea?: AutomationIdea;
  readonly watchId?: string;
  readonly agentId?: string;
  readonly onClose: () => void;
  readonly onSecrets: (values: readonly OneTimeSecretValue[]) => void;
}) {
  useUiTranslation();
  const settings = useNyxBotSettings();
  const saveSettings = useUpdateNyxBotSettings();
  const agents = useNyxBotAgents();
  const create = useCreateTrigger();
  const update = useUpdateTrigger();
  const [error, setError] = useState<string>();
  const [advanced, setAdvanced] = useState(false);
  const [prefillDirty, setPrefillDirty] = useState(Boolean(!row && (prefill || idea)));
  const [defaults] = useState(() => {
    const value = automationDefaults(
      settings.data?.timezone ?? browserTimezone(),
      row,
    );
    if (!row) {
      value.agent_id = agentId ?? "";
      if (prefill) {
        value.source = "webhook";
        value.label = prefill.label;
        value.agent_id = prefill.agent_id;
        value.instruction = prefill.instruction;
        value.confirmation_policy = prefill.confirmation_policy;
        value.thread_policy = prefill.thread_policy ?? "default";
      } else if (idea) {
        value.label = translateUi(idea.label);
        value.instruction = translateUi(idea.instruction);
        value.source = idea.source;
        if (idea.expression) value.expression = idea.expression;
      }
    }
    return value;
  });
  const form = useAppForm<AutomationForm>({
    mode: "onChange",
    resolver: zodResolver(automationFormSchema),
    defaultValues: defaults,
  });
  const ownerTimezone = settings.data?.timezone;
  const hasCalendarTimezone = row?.schedule?.kind === "cron";
  useEffect(() => {
    if (
      ownerTimezone &&
      !hasCalendarTimezone &&
      !form.getFieldState("timezone").isDirty
    ) {
      form.setValue("timezone", ownerTimezone, {
        shouldDirty: false,
        shouldTouch: false,
        shouldValidate: false,
      });
    }
  }, [form, ownerTimezone, hasCalendarTimezone]);
  const values = form.watch();
  const restrictedTarget = values.delivery_type === "assistant" && agents.data?.agents.some((a) => a.id === values.agent_id && a.can_use === false);
  const chats = useAutomationChats(values.deliver_type === "chat");
  const [spec, setSpec] = useState<ScheduleSpec>();
  const serialized = JSON.stringify(values);
  useEffect(() => {
    const timer = setTimeout(() => {
      try {
        const v = JSON.parse(serialized) as AutomationForm;
        setSpec(v.source === "schedule" ? formSchedule(v) : undefined);
      } catch {
        setSpec(undefined);
      }
    }, 350);
    return () => clearTimeout(timer);
  }, [serialized]);
  const preview = useSchedulePreview(spec);
  function fieldError(name: keyof AutomationForm) {
    const error = form.formState.errors[name];
    return error ? (
      <GroupedFooter>
        <p
          id={`automation-${name}-error`}
          role="alert"
          className="text-destructive"
        >
          {error.message}
        </p>
      </GroupedFooter>
    ) : null;
  }
  function input(name: keyof AutomationForm, label: string, type = "text") {
    return (
      <GroupedRow key={name} asChild className="block space-y-0.5">
        <Label>
          <span className="text-text-tertiary">
            {translateUi(label)}
          </span>
          <GroupedInput
            type={type}
            aria-invalid={Boolean(form.formState.errors[name])}
            aria-describedby={`automation-${name}-error`}
            disabled={Boolean(row) && name === "signature_header"}
            {...form.register(name, { valueAsNumber: name === "amount" })}
          />
          {fieldError(name)}
        </Label>
      </GroupedRow>
    );
  }
  function select(
    name: keyof AutomationForm,
    label: string,
    options: readonly (readonly [string, string])[],
    disabled = false,
  ) {
    return (
      <>
        <GroupedRow
          title={translateUi(label)}
          accessory={
            <Select
              value={String(form.watch(name)) || "__empty"}
              onValueChange={(value) =>
                form.setValue(
                  name,
                  value === "__empty" ? "" : (value as AutomationForm[typeof name]),
                )
              }
              disabled={disabled}
            >
              <GroupedSelectTrigger
                aria-label={translateUi(label)}
                aria-describedby={`automation-${name}-error`}
                aria-invalid={Boolean(form.formState.errors[name])}
              >
                <SelectValue />
              </GroupedSelectTrigger>
              <SelectContent>
                {options.map(([value, text]) => (
                  <SelectItem key={value || "__empty"} value={value || "__empty"}>
                    {text}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          }
        />
        {fieldError(name)}
      </>
    );
  }
  function segmented(
    name: "source" | "kind",
    label: string,
    options: readonly (readonly [string, string])[],
    disabled = false,
  ) {
    return (
      <GroupedRow className="block space-y-2">
        <Label asChild><p>{label}</p></Label>
        <SegmentedControl
          value={values[name]}
          onValueChange={(value) =>
            form.setValue(name, value as AutomationForm[typeof name])
          }
        >
          <SegmentedControlList aria-label={label}>
            {options.map(([value, text]) => (
              <SegmentedControlTrigger
                key={value}
                value={value}
                disabled={disabled}
              >
                {text}
              </SegmentedControlTrigger>
            ))}
          </SegmentedControlList>
        </SegmentedControl>
      </GroupedRow>
    );
  }
  function dateTime(
    name: "at" | "anchor" | "start" | "end",
    label: string,
    optional: boolean,
  ) {
    return (
      <>
        <AutomationDateTime
          grouped
          errorId={`automation-${name}-error`}
          invalid={Boolean(form.formState.errors[name])}
          timezone={values.timezone}
          label={translateUi(label)}
          optional={optional}
          value={values[name]}
          onChange={(value) => form.setValue(name, value)}
        />
        {fieldError(name)}
      </>
    );
  }
  async function save(v: AutomationForm) {
    if (restrictedTarget) return;
    try {
      setError(undefined);
      if (!settings.data?.timezone)
        await saveSettings.mutateAsync({
          timezone: v.timezone || browserTimezone(),
        });
      const request = automationRequest(v);
      if (row) {
        const result = await update.mutateAsync({
          id: row.id,
          data: {
            label: request.label,
            delivery: request.delivery,
            schedule: request.schedule,
            overlap: request.overlap,
          },
        });
        if (result.delivery_signing_secret)
          onSecrets([
            {
              label: "Delivery signing secret",
              value: result.delivery_signing_secret,
            },
          ]);
      } else {
        const result = await create.mutateAsync({
          ...request,
          ...(watchId ? { watch_id: watchId } : {}),
        });
        const secrets: OneTimeSecretValue[] = [];
        if (result.trigger.inbound_url)
          secrets.push({
            label: "Inbound URL",
            value: result.trigger.inbound_url,
          });
        if (result.secret)
          secrets.push({ label: "Inbound secret", value: result.secret });
        if (result.delivery_signing_secret)
          secrets.push({
            label: "Delivery signing secret",
            value: result.delivery_signing_secret,
          });
        if (secrets.length) onSecrets(secrets);
      }
      toast.success(translateUi(row ? "Automation updated" : "Automation created"));
      onClose();
    } catch (e) {
      setError(message(e));
    }
  }
  const busy = create.isPending || update.isPending || saveSettings.isPending;
  return (
    <GroupedDialog
      open
      retainedSearchKeys={ACCOUNT_PANEL_KEYS}
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <GroupedDialogContent data-retains-account-panels="" scrollMode="body" className="md:max-w-xl">
        <DialogHeader className="shrink-0 pr-6">
          <DialogTitle>
            {row ? translateUi("Edit automation") : translateUi("Create automation")}
          </DialogTitle>
          <DialogDescription>{translateUi("Choose when to run, what to do and where the answer arrives.")}</DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form className="min-h-0" onSubmit={form.handleSubmit(save)}>
            <DialogBody className="space-y-6 pb-4">
              <GroupedList title={translateUi("What")}>
                {input("label", translateUi("Label"))}
                {values.delivery_type === "assistant" && (
                  <GroupedRow asChild className="block space-y-0.5">
                    <Label>
                      <span className="text-text-tertiary">{translateUi("Instruction")}</span>
                      <GroupedTextarea
                        {...form.register("instruction")}
                        aria-invalid={Boolean(
                          form.formState.errors.instruction,
                        )}
                        aria-describedby="automation-instruction-error"
                      />
                      {fieldError("instruction")}
                    </Label>
                  </GroupedRow>
                )}
              </GroupedList>
              <GroupedList
                title={translateUi("When")}
                footer={
                  values.source === "schedule" && values.kind === "cron"
                    ? translateUi("Minute · hour · day · month · weekday. Missing DST times run once at the first valid time after the gap; repeated times use the earlier instant.")
                    : undefined
                }
              >
                {segmented(
                  "source",
                  "Source",
                  [
                    ["schedule", "Schedule"],
                    ["webhook", "Webhook"],
                  ],
                  Boolean(row),
                )}
                {values.source === "schedule" ? (
                  <>
                    {segmented("kind", "Schedule type", [
                      ["cron", "Calendar"],
                      ["every", "Every"],
                      ["at", "Once"],
                    ])}
                    {values.kind === "cron" ? (
                      <>
                        <GroupedRow
                          title={translateUi("Preset")}
                          accessory={
                            <Select
                              onValueChange={(value) =>
                                form.setValue("expression", value)
                              }
                            >
                              <GroupedSelectTrigger aria-label={translateUi("Preset")}>
                                <SelectValue placeholder={translateUi("Choose a preset…")} />
                              </GroupedSelectTrigger>
                              <SelectContent>
                                <SelectItem value="0 8 * * 1-5">{translateUi("Weekdays at 8:00")}</SelectItem>
                                <SelectItem value="0 9 * * *">{translateUi("Daily at 9:00")}</SelectItem>
                                <SelectItem value="0 17 * * 5">{translateUi("Friday at 17:00")}</SelectItem>
                              </SelectContent>
                            </Select>
                          }
                        />
                        {input("expression", translateUi("Cron expression"))}
                      </>
                    ) : values.kind === "every" ? (
                      <>
                        <GroupedRow
                          title={translateUi("Interval")}
                          accessory={
                            <div className="flex max-w-full flex-wrap items-center gap-2">
                              <GroupedInput
                                type="number"
                                className="w-16"
                                aria-label={translateUi("Interval amount")}
                                aria-invalid={Boolean(
                                  form.formState.errors.amount,
                                )}
                                aria-describedby="automation-amount-error"
                                {...form.register("amount", {
                                  valueAsNumber: true,
                                })}
                              />
                              <Select
                                value={values.unit}
                                onValueChange={(value) =>
                                  form.setValue(
                                    "unit",
                                    value as AutomationForm["unit"],
                                  )
                                }
                              >
                                <GroupedSelectTrigger
                                  aria-label={translateUi("Interval unit")}
                                  aria-invalid={Boolean(
                                    form.formState.errors.unit,
                                  )}
                                  aria-describedby="automation-unit-error"
                                >
                                  <SelectValue />
                                </GroupedSelectTrigger>
                                <SelectContent>
                                  {["minutes", "hours", "days"].map((unit) => (
                                    <SelectItem key={unit} value={unit}>
                                      {unit.charAt(0).toUpperCase() +
                                        unit.slice(1)}
                                    </SelectItem>
                                  ))}
                                </SelectContent>
                              </Select>
                            </div>
                          }
                        />
                        {fieldError("amount")}
                        {fieldError("unit")}
                        {dateTime("anchor", translateUi("Anchor"), false)}
                      </>
                    ) : (
                      dateTime("at", translateUi("Run at"), false)
                    )}
                    <TimezoneSelect
                      grouped
                      label={translateUi("IANA timezone")}
                      describedBy="automation-timezone-error"
                      invalid={Boolean(form.formState.errors.timezone)}
                      value={values.timezone}
                      onChange={(zone) => form.setValue("timezone", zone)}
                    />
                    {fieldError("timezone")}
                    <GroupedDisclosure
                      aria-expanded={advanced}
                      onClick={() => setAdvanced(!advanced)}
                    >{translateUi("Start, end and run limits")}</GroupedDisclosure>
                  </>
                ) : (
                  <>
                    {select(
                      "verification_mode",
                      translateUi("Inbound verification"),
                      [
                        ["bearer", "Bearer token"],
                        ["query", "Query token"],
                        ["hmac", "HMAC-SHA256"],
                      ],
                      Boolean(row),
                    )}
                    {values.verification_mode === "hmac" &&
                      input("signature_header", translateUi("Signature header"))}
                  </>
                )}
              </GroupedList>
              {values.source === "schedule" && advanced && (
                <GroupedList title={translateUi("Start, end and run limits")}>
                  {dateTime("start", translateUi("Start"), true)}
                  {dateTime("end", translateUi("End"), true)}
                  {input("max_runs", translateUi("Maximum occurrences"), "number")}
                  {input(
                    "grace_seconds",
                    translateUi("Grace window in seconds (optional)"),
                    "number",
                  )}
                </GroupedList>
              )}
              {values.source === "schedule" && (
                <GroupedList
                  title={translateUi("Next runs")}
                  aria-live="polite"
                  footer={
                    preview.error ? (
                      <p role="alert" className="text-destructive">
                        {preview.error.message}
                      </p>
                    ) : (
                      preview.data?.description
                    )
                  }
                >
                  {preview.isFetching ? (
                    <GroupedRow>
                      <Skeleton
                        className="h-8 w-full"
                        aria-label={translateUi("Calculating next runs")}
                      />
                    </GroupedRow>
                  ) : preview.data?.next_runs.length ? (
                    preview.data.next_runs.map((time) => (
                      <GroupedRow
                        key={time}
                        title={formatAutomationTime(
                          time,
                          settings.data?.timezone ?? values.timezone,
                        )}
                      />
                    ))
                  ) : (
                    <GroupedRow title={translateUi("Choose a valid schedule to preview its next runs")} />
                  )}
                </GroupedList>
              )}
              {values.delivery_type === "assistant" && (
                <GroupedList
                  title={translateUi("Who")}
                  footer={
                    <>
                      {values.source === "webhook" &&
                        values.confirmation_policy === "destructive" && (
                          <p role="alert" className="text-warning">{translateUi("Untrusted webhook content can cause changes using your account without confirmation. Choose this only for event sources you trust.")}</p>
                        )}
                      {values.source === "webhook" &&
                        values.thread_policy === "home" && (
                          <p role="alert" className="text-warning">{translateUi("Untrusted webhook content will remain in your home thread and can influence later owner turns, including private channel chats, with full account authority. Webhook confirmations do not protect those later turns. Choose this only if you accept that risk.")}</p>
                        )}
                    </>
                  }
                >
                  {select("agent_id", translateUi("Target agent"), [
                    ["", "Choose an agent…"],
                    ...(agents.data?.agents
                      .filter((a) => a.status !== "destroyed" && a.can_use !== false)
                      .map((a) => [a.id, a.display_name ?? a.name] as const) ??
                      []),
                  ])}
                  {select("thread_policy", translateUi("Thread"), [
                    [
                      "default",
                      values.source === "webhook"
                        ? "Default (dedicated thread)"
                        : "Default (NyxBot home, specialist dedicated)",
                    ],
                    ["home", "Home thread"],
                    ["dedicated", "One thread for this automation"],
                    ["new", "New thread each run"],
                  ])}
                  {values.source === "webhook" &&
                    select("confirmation_policy", translateUi("Confirm webhook actions"), [
                      ["changes", "Every changing action (recommended)"],
                      ["destructive", "Only destructive actions"],
                    ])}
                </GroupedList>
              )}
              <GroupedList title={translateUi("Deliver to")} footer={values.delivery_type === "assistant" && values.deliver_type === "notification" ? translateUi("Mobile push requires an enabled, registered device in the NyxID app. For Telegram reports, choose Channel chat; linking Telegram notifications does not enable push.") : undefined}>
                {select("delivery_type", translateUi("Delivery"), [
                  ["assistant", "NyxBot / specialist"],
                  ["notification", "Notification reminder"],
                  ["webhook", "Webhook"],
                  ["agent", "Device agent"],
                ])}
                {values.delivery_type === "assistant" ? (
                  <>
                    {select("deliver_type", translateUi("Send result to"), [
                      ["thread", "Web thread"],
                      ["chat", "Channel chat"],
                      ["notification", "Mobile push"],
                    ])}
                    {values.deliver_type === "notification" && <AutomationPushReadiness />}
                    {values.deliver_type === "chat" &&
                      select("chat_id", translateUi("Chat (posting must be allowed)"), [
                        ["", "Choose a chat…"],
                        ...(chats.data?.map(
                          (chat) =>
                            [
                              chat.id,
                              `${chat.bot_label}: ${chat.title ?? chat.kind ?? "Chat"}`,
                            ] as const,
                        ) ?? []),
                      ])}
                  </>
                ) : values.delivery_type === "webhook" ? (
                  input("webhook_url", translateUi("Delivery HTTPS URL"))
                ) : values.delivery_type === "agent" ? (
                  input("conversation_id", translateUi("Device conversation ID"))
                ) : null}
              </GroupedList>
              <GroupedList
                title={translateUi("If still running")}
                footer={
                  error && (
                    <p role="alert" className="text-destructive">
                      {translateUi(error)}
                    </p>
                  )
                }
              >
                {select("overlap", translateUi("If the previous run is still active"), [
                  ["skip", "Skip"],
                  ["queue", "Queue one"],
                ])}
              </GroupedList>
            </DialogBody>
            <GroupedDialogActions
              changes={() => describeChanges(form.formState.defaultValues, form.getValues(), [{ key: "label", label: "Label" }, { key: "instruction", label: "Instruction" }, { key: "source", label: "Source", format: labelValue({ schedule: "Schedule", webhook: "Webhook" }) }, { key: "kind", label: "Schedule type", format: labelValue({ cron: "Calendar", every: "Every", at: "Once" }) }, { key: "expression", label: "Cron expression" }, { key: "timezone", label: "Timezone" }, { key: "amount", label: "Interval" }, { key: "unit", label: "Interval unit", format: labelValue({ minutes: "Minutes", hours: "Hours", days: "Days" }) }, { key: "anchor", label: "Anchor" }, { key: "at", label: "Run at" }, { key: "start", label: "Start" }, { key: "end", label: "End" }, { key: "max_runs", label: "Maximum runs" }, { key: "grace_seconds", label: "Grace period (seconds)" }, { key: "delivery_type", label: "Delivery type", format: labelValue({ assistant: "Assistant", notification: "Notification", webhook: "Webhook", agent: "Device agent" }) }, { key: "agent_id", label: "Target agent", format: (value) => { const agent = agents.data?.agents.find((agent) => agent.id === value); return agent?.display_name || agent?.name || String(value || "None"); } }, { key: "thread_policy", label: "Thread", format: labelValue({ default: values.source === "webhook" ? "Default (dedicated thread)" : "Default (NyxBot home, specialist dedicated)", home: "Home thread", dedicated: "One thread for this automation", new: "New thread each run" }) }, { key: "confirmation_policy", label: "Confirmation policy", format: labelValue({ changes: "Every changing action (recommended)", destructive: "Only destructive actions" }) }, { key: "deliver_type", label: "Send result to", format: labelValue({ thread: "Web thread", chat: "Channel chat", notification: "Mobile push" }) }, { key: "chat_id", label: "Chat", format: (value) => { const chat = chats.data?.find((chat) => chat.id === value); return chat ? `${chat.bot_label}: ${chat.title ?? chat.kind ?? "Chat"}` : value ? "Saved chat" : "None"; } }, { key: "overlap", label: "If still running", format: labelValue({ skip: "Skip", queue: "Queue one" }) }, { key: "webhook_url", label: "Webhook URL", format: (value) => value === form.formState.defaultValues?.webhook_url ? "Saved destination (hidden)" : "New destination (hidden)" }, { key: "conversation_id", label: "Device conversation" }, { key: "verification_mode", label: "Verification method", format: labelValue({ bearer: "Bearer token", query: "Query token", hmac: "HMAC signature" }) }, { key: "signature_header", label: "Signature header" }])}
              intent={row ? "edit" : "create"}
              disabled={!form.formState.isValid || restrictedTarget}
              label={translateUi("automation")}
              dirty={form.formState.isDirty || prefillDirty}
              pending={busy}
              save={form.handleSubmit(save)}
              discard={() => {
                form.reset();
                setPrefillDirty(false);
                setError(undefined);
                if (prefillDirty) onClose();
              }}
              saveLabel={translateUi("Save automation")}
            />
          </form>
        </Form>
      </GroupedDialogContent>
    </GroupedDialog>
  );
}

const RUN_DOT: Readonly<Record<TriggerRun["outcome"], string>> = {
  completed: "bg-done",
  pending: "bg-ask-dot",
  started: "bg-ask-dot",
  waiting: "bg-ask-dot",
  skipped: "bg-faint",
  failed: "bg-stop",
};

/** A labelled fact under a run ("Task execution: completed"). */
function RunFact({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return (
    <div className="flex flex-wrap gap-x-1.5">
      <dt className="text-faint">{label}</dt>
      <dd className="min-w-0 text-foreground">{children}</dd>
    </div>
  );
}

/** Run history inside the side panel: the newest runs, their details and older-run paging. */
function AutomationRuns({
  row,
  zone,
}: {
  readonly row: TriggerResponse;
  readonly zone: string;
}) {
  useUiTranslation();
  const history = useAutomationRuns(row.id);
  const cancelRun = useCancelAutomationRun();
  const [cancelling, setCancelling] = useState<string | null>(null);
  const [olderRunsFailed, setOlderRunsFailed] = useState(false);
  const error = history.error;
  const accessDenied = isAutomationHistoryAccessError(error);
  const pages = accessDenied ? [] : history.data?.pages ?? [];
  const runs = pages.flatMap((page) => page.runs);
  const hasHistory = pages.length > 0;
  const hasOlderRuns = hasHistory && history.hasNextPage;
  // Polling refreshes the loaded pages and can clear the query's next-page error.
  const retryOlderRuns = hasOlderRuns && (olderRunsFailed || history.isFetchNextPageError);
  if (!hasHistory) {
    if (cancelling !== null) setCancelling(null);
    if (olderRunsFailed) setOlderRunsFailed(false);
  }
  const historyById = new Map(runs.map((run) => [run.id, run]));
  return (
    <div className="mt-1 space-y-3">
      <Dialog open={cancelling !== null} onOpenChange={(open) => { if (!open) setCancelling(null); }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{translateUi("Cancel this automation run?")}</DialogTitle>
            <DialogDescription>{translateUi("Stop this run and its delegated work. Completed actions remain completed.")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setCancelling(null)}>{translateUi("Keep run")}</Button>
            <Button variant="destructive" disabled={cancelRun.isPending} onClick={() => {
              if (cancelling) cancelRun.mutate({ triggerId: row.id, runId: cancelling });
              setCancelling(null);
            }}>{translateUi("Confirm cancellation")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {accessDenied ? (
        <ErrorBanner message={error.message} />
      ) : error && !hasHistory ? (
        <ErrorBanner message={error.message} onRetry={() => void history.refetch()} />
      ) : history.isRefetchError && history.fetchStatus === "idle" ? (
        <ErrorBanner
          message={translateUi("Could not refresh run history.")}
          onRetry={() => void history.refetch({ cancelRefetch: false })}
        />
      ) : null}
      {hasHistory && cancelRun.error && <ErrorBanner message={cancelRun.error.message} />}
      {!hasHistory && !error && (
        <Skeleton className="h-24 w-full" aria-label={translateUi("Loading runs")} />
      )}
      {hasHistory && runs.length === 0 && (
        <p className="py-2.5 type-body text-faint">{translateUi("No runs yet.")}</p>
      )}
      {runs.length > 0 && (
        <ol className="list-none">
          {runs.map((run) => (
            <li key={run.id} className="border-t border-line first:border-t-0">
              <section
                id={`automation-run-${run.id}`}
                tabIndex={-1}
                aria-labelledby={`automation-run-${run.id}-title`}
                className="flex gap-3 rounded-md py-[11px] outline-none focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
              >
                <span aria-hidden className={cn("mt-[7px] size-2 shrink-0 rounded-full", RUN_DOT[run.execution_outcome ?? run.outcome])} />
                <div className="min-w-0 flex-1 type-body">
                  <h4 id={`automation-run-${run.id}-title`} className="type-body text-foreground first-letter:uppercase">
                    {automationRunStatus(run)}
                  </h4>
                  <div className="break-words text-faint">
                    {run.started_at && (
                      <p>{translateUi("Started")}{" "}
                        {formatAutomationTime(run.started_at, zone, true)}
                      </p>
                    )}
                    {run.capacity_wait_ms != null &&
                      run.capacity_wait_ms > 0 && (
                        <p>{translateUi("waited ")}{formatCapacityWait(run.capacity_wait_ms)}{translateUi(" for capacity")}</p>
                      )}
                    {run.notification_delivery && (
                      <>
                        {automationPushMessage(run.notification_delivery) && <p>{automationPushMessage(run.notification_delivery)}</p>}
                        {run.notification_delivery.retry_at && <p>{translateUi("Next delivery attempt: ")}{formatAutomationTime(run.notification_delivery.retry_at, zone, true)}</p>}
                        <p>{run.notification_delivery.attempts}{translateUi(" push ")}{run.notification_delivery.attempts === 1 ? translateUi("attempt") : translateUi("attempts")}{run.notification_delivery.http_status != null ? translateUi(" · Provider HTTP {{value1}}", { value1: run.notification_delivery.http_status }) : ""}</p>
                      </>
                    )}
                    {run.missed ? (
                      <p>{translateUi("Missed ")}{run.missed.count}{translateUi(" occurrences between")}{" "}
                        {formatAutomationTime(run.missed.from, zone)}{translateUi(" and")}{" "}
                        {formatAutomationTime(run.missed.through, zone)}.
                      </p>
                    ) : run.outcome === "skipped" && (run.reason === "overlap_skip" || run.reason === "overlap") ? (
                      <OverlapSkipDetails
                        runId={run.blocking_run_id}
                        scheduledAt={historyById.get(run.blocking_run_id ?? "")?.scheduled_at}
                        hasOlderRuns={hasOlderRuns}
                        retryOlderRuns={retryOlderRuns}
                        zone={zone}
                      />
                    ) : run.failure_reason?.source === "nyxid" && run.failure_reason.stage === "permit" ? (
                      <p>{translateUi("A temporary server problem interrupted this run. Check completed actions before starting another run.")}</p>
                    ) : run.failure_reason?.source === "nyxid" && run.failure_reason.stage === "shutdown" ? (
                      <p>{translateUi("NyxID restarted during this run. Check completed actions before starting another run.")}</p>
                    ) : run.failure_reason && (run.failure_reason.stage !== "scheduler" || !run.reason) ? (
                      <p>
                        {modelFailureMessage(run.failure_reason.code) ?? (run.failure_reason.stage === "stream" && run.failure_reason.code === "turn_failed"
                          ? translateUi("The reply was interrupted. The exact cause is unknown.")
                          : run.failure_reason.code === "api_key_scope_forbidden"
                            ? translateUi("The access key lacks permission for this model request.")
                            : run.failure_reason.stage === "model_proxy"
                              ? translateUi("Model request failed")
                              : translateUi("Assistant request failed"))}
                        {run.failure_reason.http_status != null &&
                          ` (HTTP ${run.failure_reason.http_status})`}
                        {run.thread_id && run.failure_reason.stage === "stream" && (
                          <> {translateUi("Open the thread to see diagnostic details.")}</>
                        )}
                      </p>
                    ) : (
                      run.reason && run.reason !== run.notification_delivery?.reason && <p>{run.reason === "coordinator_timeout"
                        ? translateUi("Coordinator deadline expired (coordinator_timeout).")
                        : run.outcome === "waiting" && run.wait_kind === "coordinator"
                          ? translateUi("Waiting for delegated work to finish")
                          : modelFailureMessage(run.reason) ?? run.reason.replaceAll("_", " ")}</p>
                    )}
                    {run.duration_ms !== null && (
                      <p>{(run.duration_ms / 1000).toFixed(1)}{translateUi(" seconds")}</p>
                    )}
                  </div>
                  {(run.execution_outcome || run.notification_delivery || (run.outcome === "waiting" && run.coordinator_deadline)) && (
                    <dl className="mt-1.5 space-y-0.5">
                      {run.execution_outcome && <RunFact label={translateUi("Task execution")}>{automationExecutionStatus(run.execution_outcome)}</RunFact>}
                      {run.notification_delivery && (
                        <RunFact label={translateUi("Mobile push delivery")}>
                          {automationPushStatus(run.notification_delivery)}
                        </RunFact>
                      )}
                      {run.outcome === "waiting" && run.coordinator_deadline && (
                        <RunFact label={translateUi("Completion deadline")}>
                          {formatAutomationTime(run.coordinator_deadline, zone, true)}
                        </RunFact>
                      )}
                    </dl>
                  )}
                  {(run.can_cancel || run.thread_id) && (
                    <div className="mt-2 flex flex-wrap items-center gap-2">
                      {run.can_cancel && (
                        <AssistantButton
                          variant="quiet"
                          disabled={cancelRun.isPending}
                          onClick={() => setCancelling(run.id)}
                        >{translateUi("Cancel run")}</AssistantButton>
                      )}
                      {run.thread_id && (
                        <Link
                          className={cn("rounded-sm type-row-title text-foreground underline decoration-line-strong underline-offset-3 hover:decoration-current", FOCUS)}
                          to="/assistant"
                          search={{ c: run.thread_id, run: run.id }}
                        >{translateUi("Open thread")}</Link>
                      )}
                    </div>
                  )}
                </div>
                <span className="shrink-0 type-secondary tabular-nums whitespace-nowrap text-faint">
                  {run.scheduled_at ? (
                    <time dateTime={run.scheduled_at} title={formatAutomationTime(run.scheduled_at, zone)}>
                      {friendlyTime(run.scheduled_at, zone) ?? formatAutomationTime(run.scheduled_at, zone)}
                    </time>
                  ) : translateUi("On demand")}
                </span>
              </section>
            </li>
          ))}
        </ol>
      )}
      {hasOlderRuns && (
        <div>
          <AssistantButton
            variant="text"
            className="-ml-[9px] text-foreground"
            disabled={history.isFetching}
            onClick={async () => {
              const result = await history.fetchNextPage({ cancelRefetch: false });
              if (result.isFetchNextPageError) {
                setOlderRunsFailed(true);
              } else if (result.data && result.data.pages.length > pages.length) {
                setOlderRunsFailed(false);
              }
            }}
          >{history.isFetchingNextPage
            ? translateUi("Loading older runs…")
            : retryOlderRuns
              ? translateUi("Retry loading older runs")
              : translateUi("Load older runs")}</AssistantButton>
          {retryOlderRuns && (
            <p role="alert" className="mt-1 type-body text-stop">{translateUi("Could not load older runs.")}</p>
          )}
        </div>
      )}
    </div>
  );
}

function OverlapSkipDetails({ runId, scheduledAt, hasOlderRuns, retryOlderRuns, zone }: {
  readonly runId: string | null | undefined;
  readonly scheduledAt: string | undefined;
  readonly hasOlderRuns: boolean;
  readonly retryOlderRuns: boolean;
  readonly zone: string;
}) {
  if (!runId) {
    return <p>{translateUi("Skipped because another run was in progress. The blocking run was not recorded.")}</p>;
  }
  if (!scheduledAt && retryOlderRuns) {
    return <p>{translateUi("Skipped because of run {{value1}}. Retry loading older runs to look for it.", { value1: runId })}</p>;
  }
  if (!scheduledAt) {
    return (
      <p>{hasOlderRuns
        ? translateUi("Skipped because of run {{value1}}. Load older runs to look for it.", { value1: runId })
        : translateUi("Skipped because of run {{value1}}. That run is unavailable in history.", { value1: runId })}
      </p>
    );
  }
  return (
    <p>
      <button
        type="button"
        className="text-primary-text underline"
        onClick={() => {
          const section = document.getElementById(`automation-run-${runId}`);
          section?.scrollIntoView({ block: "nearest" });
          section?.focus({ preventScroll: true });
        }}
      >
        {translateUi("Skipped because of the run scheduled for {{value1}}", {
          value1: formatAutomationTime(scheduledAt, zone, true),
        })}
      </button>
    </p>
  );
}

function automationPauseReason(reason: string): string {
  if (["insufficient_credits", "wallet_suspended", "plan_entitlement_required", "credential_invalid", "credential_revoked", "model_unavailable", "model_not_configured"].includes(reason)) return storedError(reason);
  return reason.replaceAll("_", " ");
}

function AutomationPushReadiness() {
  useUiTranslation();
  const account = useAccountPanel();
  const settings = useNotificationSettings();
  const devices = usePushDevices();
  const disabled = settings.data?.push_enabled === false;
  const noDevices = devices.data?.devices.length === 0;
  if (!disabled && !noDevices && settings.data && devices.data && !settings.error && !devices.error) return null;
  return (
    <GroupedFooter>
      <div role="status" className="space-y-1 text-warning">
        {disabled && <p>{automationPushMessage({ state: "failed", reason: "push_disabled", attempts: 0 })}</p>}
        {noDevices && <p>{automationPushMessage({ state: "failed", reason: "push_no_devices", attempts: 0 })}</p>}
        {settings.error || devices.error ? (
          <p>{translateUi("Could not check mobile push setup. Check notification settings before relying on push delivery.")}</p>
        ) : !settings.data || !devices.data ? (
          <p>{translateUi("Checking mobile push setup…")}</p>
        ) : null}
        <button type="button" className={cn("rounded-sm underline", FOCUS)} onClick={(event) => void account.open("settings", { panelTab: "notifications" }, event.currentTarget)}>{translateUi("Notification settings")}</button>
      </div>
    </GroupedFooter>
  );
}
