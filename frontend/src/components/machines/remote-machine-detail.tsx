import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { getFormattingLocale } from "@/lib/formatting-locale";
import {
  GroupedDialog,
  GroupedDialogContent,
} from "@/components/ui/grouped-dialog";
import { GroupedField, GroupedMessage } from "@/components/ui/grouped-fields";
import {
  GroupedList,
  GroupedRow,
  GroupedFooter,
} from "@/components/ui/grouped-list";
import { GroupedDialogActions } from "@/components/ui/grouped-form";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import {
  assertRemoteMachineAdmission,
  useRemoteMachineAdmission,
} from "@/hooks/use-remote-machine-admission";
import { RemoteMachineServiceUsage } from "@/components/machines/remote-machine-service-usage";
import { useEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { friendlyTime, fullTime } from "@/lib/friendly-time";
import { AssistantButton } from "@/components/assistant/ui/button";
import {
  AssistantTab,
  AssistantTabList,
  AssistantTabPanel,
  AssistantTabs,
} from "@/components/assistant/ui/tab-switcher";
import { RemoteMachineQuota } from "./remote-machine-preflight";
import { RemoteMachinePlatformReadiness } from "./remote-machine-platform-readiness";
import { Link } from "@tanstack/react-router";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import {
  Copy,
  Pause,
  Play,
  RefreshCw,
} from "lucide-react";
import { toast } from "sonner";
import {
  useRemoteMachine,
  useRemoteMachineAction,
  useRemoteMachineEvents,
  useRemoteMachineQuote,
  useRemoteMachineOperation,
  useRemoteMachineRuntimeBilling,
  useRemoteMachineEntitlement,
} from "@/hooks/use-machines";
import { useNode } from "@/hooks/use-nodes";
import {
  RemoteMachineOperationCard,
  type MachineAccountingView,
} from "./remote-machine-lifecycle";
export { RemoteMachineOperationCard } from "./remote-machine-lifecycle";
import { usePublicConfig } from "@/hooks/use-public-config";
import { useAuthStore } from "@/stores/auth-store";
import { remoteMachineActionRequestSchema } from "@/schemas/machines";
import type { RemoteMachine, RemoteMachinePolicy } from "@/schemas/machines";
import type { NodeInfo } from "@/types/nodes";
import { ApiError } from "@/lib/api-client";
import {
  clearRemoteMachineIntent,
  getRemoteMachineIntent,
  readRemoteMachineIntent,
} from "@/lib/remote-machine-intent";
import { cn, copyToClipboard } from "@/lib/utils";
import {
  buildClaudeCodeConfig,
  buildCodexConfig,
} from "@/pages/settings.helpers";
import { DetailRow } from "@/components/shared/detail-row";
import { DetailSection } from "@/components/shared/detail-section";
import { ErrorBanner } from "@/components/shared/error-banner";
import { PageHeader } from "@/components/shared/page-header";
import { MachineGrantList } from "@/components/shared/machine-grant-list";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import {
  Dialog,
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
  FormLabel,
  useAppForm,
} from "@/components/ui/form";
import { Skeleton } from "@/components/ui/skeleton";
import { RemoteMachineAgentAccess } from "./remote-machine-agent-access";
import { RemoteMachineJobs } from "./remote-machine-jobs";
import { RemoteMachineBilling } from "./remote-machine-billing";
import { RemoteMachineConfirmations } from "./remote-machine-confirmations";
import { RemoteMachinePaidStart } from "./remote-machine-paid-start";
import { RemoteMachineUsage } from "./remote-machine-usage";

const actionReviewSchema = z.object({
  acknowledged: z
    .boolean()
    .refine(Boolean, "Review and acknowledge this action before continuing."),
});
type OwnerAction = "pause" | "resume" | "delete";
const capabilityLabels = {
  shell: "Commands",
  files: "Files",
  browser: "Browser",
  computer: "Computer",
} as const;

function readable(value: string) {
  return value.replaceAll("_", " ");
}
/** A time in plain words ("Today, 8:00 AM"), with the full date on hover. */
function time(value: string | null | undefined): ReactNode {
  const friendly = value ? friendlyTime(value) : null;
  return friendly ? (
    <time dateTime={value ?? undefined} title={fullTime(value ?? "")}>{friendly}</time>
  ) : (
    translateUi("Not reported")
  );
}
/** The same plain-words time as text, for detail rows. */
function timeText(value: string | null | undefined): string {
  return (value ? friendlyTime(value) : null) ?? translateUi("Not reported");
}
/** The machine's state in the same plain words as its card. */
const STATE_WORD: Record<RemoteMachine["resource_state"], string> = {
  ready: "Running",
  provisioning: "Setting up",
  resuming: "Starting",
  stopping: "Pausing",
  paused: "Paused",
  degraded: "Slow to respond",
  reconciling: "Checking",
  failed: "Couldn't start",
  deleting: "Deleting",
  deleted: "Deleted",
};
function statusVariant(
  value: string,
): "success" | "warning" | "destructive" | "secondary" {
  if (["ready", "active", "free", "succeeded", "complete"].includes(value))
    return "success";
  if (
    ["failed", "revoked", "suspended", "unavailable", "degraded"].includes(
      value,
    )
  )
    return "destructive";
  if (
    [
      "provisioning",
      "resuming",
      "stopping",
      "deleting",
      "reconciling",
      "pending",
      "accepted",
      "applying",
    ].includes(value)
  )
    return "warning";
  return "secondary";
}

type RemoteMachineDetailProps = {
  readonly machineId: string;
  readonly initialMachine?: RemoteMachine;
  readonly node?: NodeInfo;
  readonly policy?: RemoteMachinePolicy;
  readonly onClose?: () => void;
  readonly operationId?: string;
  readonly confirmationId?: string;
  readonly accessPanel?: React.ReactNode;
  /**
   * Inside a side panel: the panel footer that the lifecycle actions render
   * into. The panel header already names the machine, so the page header and
   * the "Back to machines" button are left out.
   */
  readonly actionsTarget?: HTMLElement | null;
  /** Inside a side panel whose header could not name the machine (a deleted one). */
  readonly showName?: boolean;
};

export function RemoteMachineDetail(props: RemoteMachineDetailProps) {
  useUiTranslation();
  const owner = useAuthStore((state) => state.user?.id);
  return (
    <RemoteMachineDetailView key={`${owner}:${props.machineId}`} {...props} />
  );
}

function RemoteMachineDetailView({
  machineId,
  initialMachine,
  node: suppliedNode,
  policy: suppliedPolicy,
  onClose,
  operationId: linkedOperationId,
  confirmationId,
  accessPanel,
  actionsTarget,
  showName = false,
}: RemoteMachineDetailProps) {
  useUiTranslation();
  const inPanel = actionsTarget !== undefined;
  const draftGuard = useGroupedDraftGuard();
  const userId = useAuthStore((state) => state.user?.id);
  const remoteAdmission = useRemoteMachineAdmission();
  const query = useRemoteMachine(machineId);
  const candidate = query.data ?? initialMachine;
  const machine =
    !query.error && candidate?.node_id === machineId ? candidate : undefined;
  const node =
    suppliedNode?.id === machineId &&
    suppliedNode.owner.kind === "user" &&
    suppliedNode.owner.id === userId
      ? suppliedNode
      : undefined;
  const entitlement = useRemoteMachineEntitlement(
    Boolean(machine && !suppliedPolicy),
    machine?.profile.profile_version,
  );
  const policy =
    suppliedPolicy ??
    (!entitlement.error ? entitlement.data?.policy : undefined);
  const operationQuery = useRemoteMachineOperation(
    machine?.active_operation_id ?? undefined,
  );
  const activeOperation =
    !operationQuery.error &&
    operationQuery.data?.id === machine?.active_operation_id &&
    operationQuery.data?.machine_id === machineId
      ? operationQuery.data
      : undefined;
  const [selectedOperationId, setSelectedOperationId] = useState<string | null>(
    linkedOperationId ?? null,
  );
  const selectedQuery = useRemoteMachineOperation(
    selectedOperationId && selectedOperationId !== machine?.active_operation_id
      ? selectedOperationId
      : undefined,
  );
  const selectedOperation =
    selectedOperationId === activeOperation?.id
      ? activeOperation
      : selectedQuery.data?.machine_id === machineId &&
          selectedQuery.data.id === selectedOperationId
        ? selectedQuery.data
        : undefined;
  const [tab, setTab] = useState(confirmationId ? "confirmations" : "overview");
  const [reviewAction, setReviewAction] = useState<OwnerAction | null>(null);
  const [paidResumeOpen, setPaidResumeOpen] = useState(false);
  const [acceptedAction, setAcceptedAction] = useState<OwnerAction | null>(
    null,
  );
  if (!remoteAdmission && (reviewAction === "resume" || paidResumeOpen)) {
    setReviewAction(null);
    setPaidResumeOpen(false);
  }
  const freeSlot = machine?.free_slot ?? machine?.billing_state === "free";
  const billing = useRemoteMachineRuntimeBilling(
    machine && !freeSlot ? machine.node_id : undefined,
    machine?.runtime_run_id ?? undefined,
  );
  const billingData =
    !billing.error &&
    billing.data?.node_id === machineId &&
    (!machine?.runtime_run_id || billing.data.run_id === machine.runtime_run_id)
      ? billing.data
      : undefined;
  const accounting: MachineAccountingView = freeSlot
    ? {
        label: "Free runtime · no paid contract",
        detail: "Downstream services are charged independently.",
        closed: true,
      }
    : billingData
      ? {
          label:
            billingData.state === "closed"
              ? "Runtime contract closed"
              : `Runtime contract ${readable(billingData.state)}`,
          detail:
            billingData.state === "closed"
              ? "The runtime billing read confirms accounting closure."
              : "Accounting closure has not been confirmed.",
          closed: billingData.state === "closed",
        }
      : {
          label: "Accounting finality unknown",
          detail: billing.isPending
            ? "Reading the runtime billing contract…"
            : "The runtime contract could not be confirmed. Open Billing to review or retry.",
          closed: false,
        };
  const notifications = useRemoteMachineEvents(machine?.node_id);
  const notice = !notifications.error
    ? notifications.data?.events.find(
        (event) =>
          event.notification &&
          (!activeOperation || event.operation_id === activeOperation.id) &&
          !(
            event.kind === "accepted" &&
            activeOperation &&
            ["succeeded", "failed"].includes(activeOperation.state)
          ),
      )
    : undefined;

  async function refreshProgress() {
    const results = await Promise.allSettled([
      query.refetch(),
      operationQuery.refetch(),
    ]);
    return results.every(
      (result) => result.status === "fulfilled" && !result.value?.error,
    );
  }

  if (query.isPending && !machine)
    return (
      <div
        role="status"
        aria-label={translateUi("Loading remote machine")}
        className={cn("space-y-4", !inPanel && "p-5")}
      >
        <Skeleton className="h-12 w-48" />
        <Skeleton className="h-48 w-full" />
      </div>
    );
  if (!machine)
    return (
      <div className={cn(!inPanel && "p-5")}>
        <ErrorBanner
          message={query.error?.message ?? translateUi("Remote machine not found.")}
          onRetry={() => void query.refetch()}
        />
        {onClose && (
          <AssistantButton variant="quiet" className="mt-3" onClick={onClose}>{translateUi("Back to machines")}</AssistantButton>
        )}
      </div>
    );

  const closed = machine.resource_state === "deleted";
  const canResume = machine.resource_state === "paused";
  const canPause = ["ready", "degraded"].includes(machine.resource_state);
  const desktopNode =
    node && (node.machine?.browser || node.machine?.computer)
      ? node
      : undefined;
  const desktopUnavailable = desktopNode
    ? !desktopNode.is_connected
      ? "Desktop unavailable while this machine is disconnected."
      : !canPause || machine.authorization_state !== "active"
        ? "Desktop unavailable until this machine has an active runtime."
        : null
    : null;
  const acceptancePending =
    acceptedAction &&
    activeOperation?.state !== "failed" &&
    !(
      (acceptedAction === "delete" && closed) ||
      (acceptedAction === "pause" && machine.resource_state === "paused") ||
      (acceptedAction === "resume" && machine.resource_state === "ready")
    );
  const title = closed
    ? machine.cleanup_state === "pending"
      ? "Background supplemental cleanup"
      : "Machine deleted"
    : machine.resource_state === "deleting"
      ? machine.cleanup_state === "complete"
        ? "Platform object cleanup confirmed"
        : "Deletion remains pending"
      : machine.resource_state === "paused"
        ? !remoteAdmission
          ? "Resume currently unavailable"
          : "Machine paused"
        : ["reconciling", "failed", "degraded"].includes(machine.resource_state)
          ? "Resource state needs attention"
          : ["provisioning", "resuming", "stopping"].includes(
                machine.resource_state,
              )
            ? `${readable(machine.resource_state)} · awaiting confirmation`
            : node && !node.is_connected
              ? "Machine connection unavailable"
              : null;
  const attention = closed
    ? machine.cleanup_state === "pending"
      ? "Later scans are checking supplemental cleanup. The machine stays deleted and the original deletion remains successful; execution stays closed and no new deletion retry is available."
      : "The platform confirmed Sandbox and related object cleanup, terminal creation responsibilities and accounting before final deletion. Physical disk release or erasure is not verified."
    : machine.resource_state === "deleting"
      ? machine.cleanup_state === "complete"
        ? accounting.closed
          ? "Platform objects are clear. Final deletion still requires the platform’s remaining finality checks."
          : billingData
            ? "Awaiting accounting closure. Platform object cleanup does not establish billing finality."
            : "Runtime accounting is independently checked below; its finality is currently unknown."
        : "Execution is closed. Platform object cleanup, creation responsibilities and runtime accounting must be confirmed independently."
      : machine.resource_state === "paused"
        ? !remoteAdmission
          ? "Remote Machines are not enabled for this account. Resume is unavailable. Existing records and deletion remain available."
          : "The workspace is retained. Resume starts a new runtime after review and does not restore old processes or jobs."
        : ["reconciling", "failed", "degraded"].includes(machine.resource_state)
          ? "The platform is checking resource and runtime evidence. A disconnected node does not prove the runtime has stopped."
          : node && !node.is_connected
            ? "Connection loss does not prove processes stopped or that charging ended. Resource and accounting observations remain separate."
            : "An accepted request is awaiting a confirmed resource result.";

  const actions = (
    <>
      {canPause && (
        <AssistantButton size="sm" onClick={() => setReviewAction("pause")}>
          <Pause aria-hidden />{translateUi("Pause machine")}</AssistantButton>
      )}
      {canResume && (
        <AssistantButton
          size="sm"
          onClick={() =>
            freeSlot ? setReviewAction("resume") : setPaidResumeOpen(true)
          }
          disabled={!remoteAdmission}
        >
          <Play aria-hidden />
          {freeSlot ? translateUi("Resume machine") : translateUi("Review quote to resume")}
        </AssistantButton>
      )}
      <AssistantButton
        variant="quiet"
        size="icon"
        className={cn(inPanel && "ml-auto")}
        aria-label={translateUi("Refresh machine")}
        onClick={() => void refreshProgress()}
        disabled={query.isFetching}
      >
        <RefreshCw aria-hidden />
      </AssistantButton>
    </>
  );
  const spec = translateUi("{{value1}} processors, {{value2}} GB memory, {{value3}} GB storage", { value1: machine.profile.cpu_millis / 1000, value2: machine.profile.memory_mib / 1024, value3: machine.profile.workspace_gib });

  return (
    <div className={cn(
      "@container min-h-0 min-w-0 space-y-6 [&_h2]:break-words [&>div:first-child>div:last-child]:max-w-full max-sm:[&_div.flex.text-14]:flex-col max-sm:[&_div.flex.text-14]:items-start max-sm:[&_div.flex.text-14]:gap-1 max-sm:[&_div.flex.text-14>div]:max-w-full max-sm:[&_.text-right]:text-left",
      inPanel ? "space-y-5" : "p-4 sm:p-5",
    )}>
      {inPanel ? (
        <>
          {showName && (
            <h3 className="type-card-title break-words text-foreground">
              {machine.name ?? node?.name ?? translateUi("Remote Nyx Machine")}
            </h3>
          )}
          {actionsTarget ? createPortal(actions, actionsTarget) : null}
        </>
      ) : (
        <PageHeader
          title={machine.name ?? node?.name ?? translateUi("Remote Nyx Machine")}
          description={spec}
          actions={<div className="flex flex-wrap gap-2">{actions}</div>}
        />
      )}
      <div className="flex flex-wrap items-center gap-2 [&_div.inline-flex]:h-6 [&_div.inline-flex]:rounded-full [&_div.inline-flex]:px-2.5 [&_div.inline-flex]:py-0 [&_div.inline-flex]:text-13 [&_div.bg-muted]:border-line [&_div.bg-muted]:bg-overlay-strong">
        <Badge variant={statusVariant(machine.resource_state)}>
          {translateUi(STATE_WORD[machine.resource_state])}
        </Badge>
        <div
          role="group"
          aria-label={translateUi("Enabled capability badges")}
          className="flex flex-wrap gap-2"
        >
          {machine.capabilities?.length ? (
            machine.capabilities.map((capability) => (
              <Badge key={capability} variant="secondary">
                {capabilityLabels[capability]}
              </Badge>
            ))
          ) : (
            <Badge variant="secondary">{translateUi("Capabilities not reported")}</Badge>
          )}
        </div>
        <Badge variant="secondary">{translateUi("Shared environment")}</Badge>
        {onClose && !inPanel && (
          <AssistantButton variant="text" onClick={onClose}>{translateUi("Back to machines")}</AssistantButton>
        )}
      </div>
      {(title ||
        notice ||
        activeOperation ||
        operationQuery.error ||
        acceptancePending) && (
        <section
          aria-label={translateUi("Current attention")}
          className="space-y-4 rounded-xl border border-line p-4"
        >
          {title && (
            <div className="space-y-1">
              <h3 className="type-card-title">{title}</h3>
              <p className="text-14 text-muted-foreground">{attention}</p>
            </div>
          )}
          {notice && (
            <div className="space-y-1 text-14">
              <p>{notice.message}</p>
              <a
                className="break-all text-primary-text underline"
                href={`/assistant/machines?machine=${encodeURIComponent(machineId)}&operation=${encodeURIComponent(notice.operation_id)}`}
              >{translateUi("View operation ")}{notice.operation_id}
              </a>
            </div>
          )}
          {acceptancePending && acceptedAction && (
            <p role="status" className="text-14">
              {translateUi(readable(acceptedAction))}{translateUi(" request accepted. Waiting for the resource and runtime result.")}</p>
          )}
          {activeOperation && (
            <RemoteMachineOperationCard
              key={activeOperation.id}
              operation={activeOperation}
              machine={machine}
              accounting={accounting}
              onRetryAccepted={() => void refreshProgress()}
              onReview={refreshProgress}
            />
          )}
          {operationQuery.error && (
            <ErrorBanner
              message={translateUi("Operation status unavailable. {{value1}}", { value1: operationQuery.error.message })}
              onRetry={() => void operationQuery.refetch()}
            />
          )}
        </section>
      )}
      <RemoteMachinePaidStart
        open={paidResumeOpen && remoteAdmission}
        onOpenChange={setPaidResumeOpen}
        machine={machine}
        onAccepted={() => {
          setAcceptedAction("resume");
          setTab("overview");
          void query.refetch();
        }}
      />
      <AssistantTabs
        value={tab}
        onValueChange={async (value) => {
          if (!draftGuard || (await draftGuard.confirmDiscard())) setTab(value);
        }}
        className="min-w-0"
      >
        {/* Seven sections outgrow a 420 px panel: the track scrolls sideways
            on its own (the focused tab scrolls into view), never the page. */}
        <AssistantTabList
          className="flex w-full overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
          aria-label={translateUi("Machine detail sections")}
        >
          <AssistantTab className="shrink-0 px-3.5" value="overview">{translateUi("Overview")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="access">{translateUi("Access")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="jobs">{translateUi("Jobs")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="confirmations">{translateUi("Confirmations")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="billing">{translateUi("Billing")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="timeline">{translateUi("Events")}</AssistantTab>
          <AssistantTab className="shrink-0 px-3.5" value="policy">{translateUi("Settings and rules")}</AssistantTab>
        </AssistantTabList>
        <AssistantTabPanel value="overview" className="mt-5 space-y-6">
          <section
            aria-label={translateUi("Independent machine status")}
            className="grid min-w-0 gap-4 @xl:grid-cols-3"
          >
            <div className="min-w-0 space-y-1">
              <p className="text-13 text-muted-foreground">{translateUi("Execution")}</p>
              <p className="type-card-title">
                {machine.authorization_state === "active" && canPause
                  ? translateUi("Runtime authorized")
                  : translateUi("Execution unavailable")}
              </p>
              <p className="text-13 text-muted-foreground">{translateUi("Agent and external grants are checked separately.")}</p>
            </div>
            <div className="min-w-0 space-y-1">
              <p className="text-13 text-muted-foreground">{translateUi("Runtime billing")}</p>
              <p className="type-card-title">{accounting.label}</p>
              <p className="text-13 text-muted-foreground">
                {accounting.detail}
              </p>
              <AssistantButton variant="text" className="-ml-[9px] text-foreground" onClick={() => setTab("billing")}>{translateUi("Review billing")}</AssistantButton>
            </div>
            <div className="min-w-0 space-y-1">
              <p className="text-13 text-muted-foreground">{translateUi("Connection")}</p>
              <p className="type-card-title">
                {node
                  ? node.is_connected
                    ? translateUi("Connected")
                    : translateUi("Not connected")
                  : translateUi("Status unknown")}
              </p>
              <p className="text-13 text-muted-foreground">{translateUi("Last seen: ")}{time(machine.last_heartbeat_at)}
              </p>
            </div>
          </section>
          <DetailSection title={translateUi("Workspace and temporary storage")}>
            <DetailRow
              label={translateUi("Workspace allocation")}
              value={translateUi("{{value1}} GB", { value1: machine.profile.workspace_gib })}
            />
            <DetailRow
              label={translateUi("Temporary capacity policy")}
              value="No fixed capacity declared"
            />
            <RemoteMachineUsage machineId={machineId} />
            <details className="text-14">
              <summary className="cursor-pointer px-4 py-3 font-medium">{translateUi("Storage and recovery rules")}</summary>
              <div className="space-y-3 px-4 py-3 text-muted-foreground">
                <p>{translateUi("Temporary storage is managed by the deployment environment. Temporary data may be lost after pause or Pod recreation.")}</p>
                <p>{translateUi("If a disk fills, writes and jobs may fail. Disk pressure can evict the Pod. Use an authorized file or shell client to remove unneeded files when available. This fixed profile cannot be expanded; review recovery with the platform operator before irreversible deletion.")}</p>
              </div>
            </details>
          </DetailSection>
          <DetailSection title={translateUi("Using this machine")}>
            <div className="space-y-3 px-4 py-3 text-14 text-muted-foreground">
              <p className="font-medium text-foreground">
                {machine.specialist_assignment_state
                  ? {
                      none: "No specialist assigned",
                      pending: "Specialist assignment is pending",
                      assigned: "Specialist assigned",
                      permissions_required:
                        "Specialist permissions need configuration",
                      failed: "Specialist assignment could not be completed",
                    }[machine.specialist_assignment_state]
                  : translateUi("Specialist assignment status is unavailable")}
              </p>
              <p>{translateUi("Agent permissions are configured separately. External OAuth and Agent Key tools remain limited to authorized Commands and Files. All granted clients share the OS user and workspace; file roots do not isolate shell commands.")}</p>
              <div className="flex flex-wrap gap-2">
                <AssistantButton variant="quiet" onClick={() => setTab("access")}>{translateUi("Review agent access")}</AssistantButton>
                {desktopNode &&
                  (desktopUnavailable ? (
                    <AssistantButton variant="quiet" disabled>{translateUi("Watch / Take over desktop")}</AssistantButton>
                  ) : (
                    <AssistantButton variant="quiet" asChild>
                      <Link
                        to="/assistant/machines/$nodeId/desktop"
                        params={{ nodeId: desktopNode.id }}
                      >{translateUi("Watch / Take over desktop")}</Link>
                    </AssistantButton>
                  ))}
                {machine.specialist_id && (
                  <AssistantButton variant="quiet" asChild>
                    <Link
                      to="/assistant/automations"
                      search={{ agent: machine.specialist_id }}
                    >{translateUi("Open specialist settings")}</Link>
                  </AssistantButton>
                )}
              </div>
              {desktopUnavailable ? (
                <p role="status">{desktopUnavailable}</p>
              ) : desktopNode && !desktopNode.machine?.computer_ready ? (
                <p role="status">{translateUi("Computer permissions or display unavailable")}</p>
              ) : null}
            </div>
          </DetailSection>
          <RemoteMachineTechnicalDetails machine={machine} />
        </AssistantTabPanel>
        <AssistantTabPanel value="access" className="mt-6 space-y-6">
          {accessPanel ?? (
            <RemoteMachineAgentAccess machineId={machineId} node={node} />
          )}
          <MachineGrantList machineId={machineId} />
        </AssistantTabPanel>
        <AssistantTabPanel value="jobs" className="mt-6">
          <RemoteMachineJobs machineId={machineId} />
        </AssistantTabPanel>
        <AssistantTabPanel value="confirmations" className="mt-6">
          <RemoteMachineConfirmations
            machineId={machineId}
            confirmationId={confirmationId}
          />
        </AssistantTabPanel>
        <AssistantTabPanel value="billing" className="mt-6 space-y-6">
          <RemoteMachineBilling
            machineId={machineId}
            billingState={machine.billing_state}
          />
          <RemoteMachineServiceUsage machineId={machineId} />
        </AssistantTabPanel>
        <AssistantTabPanel value="timeline" className="mt-6">
          <RemoteMachineTimeline
            machineId={machineId}
            onOperation={setSelectedOperationId}
          />
        </AssistantTabPanel>
        <AssistantTabPanel value="policy" className="mt-6 space-y-8">
          <RemoteMachinePolicyPanel machine={machine} policy={policy} />
          <RemoteMachineClientSetup />
          {!closed && (
            <GroupedList footer={translateUi("Permanent workspace deletion. Review pending work and accounting before continuing.")}>
              <GroupedRow asChild interactive>
                <button
                  type="button"
                  className="text-destructive"
                  onClick={() => setReviewAction("delete")}
                  disabled={machine.resource_state === "deleting"}
                >{translateUi("Delete machine")}</button>
              </GroupedRow>
            </GroupedList>
          )}
        </AssistantTabPanel>
      </AssistantTabs>
      {selectedOperationId && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setSelectedOperationId(null);
          }}
        >
          <DialogContent className="max-h-[85dvh] overflow-y-auto">
            <DialogHeader>
              <DialogTitle>
                {selectedOperationId === machine.active_operation_id
                  ? translateUi("Current operation details")
                  : translateUi("Historical operation")}
              </DialogTitle>
              <DialogDescription>{translateUi("This read-only view does not change the current lifecycle operation.")}</DialogDescription>
            </DialogHeader>
            {selectedQuery.error ? (
              <ErrorBanner
                message={selectedQuery.error.message}
                onRetry={() => void selectedQuery.refetch()}
              />
            ) : selectedOperation ? (
              <RemoteMachineOperationCard
                key={selectedOperation.id}
                operation={selectedOperation}
              />
            ) : (
              <p role="status">{translateUi("Loading operation…")}</p>
            )}
          </DialogContent>
        </Dialog>
      )}
      {reviewAction && (reviewAction !== "resume" || remoteAdmission) && (
        <LifecycleActionDialog
          key={`${machineId}:${reviewAction}`}
          action={reviewAction}
          machine={machine}
          policy={policy}
          onClose={() => setReviewAction(null)}
          onAccepted={() => {
            setAcceptedAction(reviewAction);
            setReviewAction(null);
            setTab("overview");
            void query.refetch();
          }}
          onReload={() => void query.refetch()}
        />
      )}
    </div>
  );
}

function RemoteMachineTechnicalDetails({
  machine,
}: {
  readonly machine: RemoteMachine;
}) {
  useUiTranslation();
  return (
    <details className="rounded-xl border border-border/50 bg-card text-14">
      <summary className="cursor-pointer px-4 py-3 font-medium">{translateUi("Technical information and resource binding")}</summary>
      <DetailRow
        label={translateUi("Machine / Node ID")}
        value={machine.node_id}
        mono
        copyable
      />
      <DetailRow
        label={translateUi("Resource state")}
        value={readable(machine.resource_state)}
      />
      <DetailRow
        label={translateUi("Billing state")}
        value={readable(machine.billing_state)}
      />
      <DetailRow
        label={translateUi("Authorization state")}
        value={readable(machine.authorization_state)}
      />
      <DetailRow
        label={translateUi("Stop reason")}
        value={
          machine.stop_reason ? readable(machine.stop_reason) : "Not reported"
        }
      />
      <DetailRow
        label={translateUi("Runtime generation")}
        value={String(machine.runtime_generation)}
      />
      <DetailRow
        label={translateUi("Credential epoch")}
        value={String(machine.credential_epoch)}
      />
      <DetailRow label={translateUi("Resource revision")} value={String(machine.revision)} />
      <DetailRow label={translateUi("Updated")} value={timeText(machine.updated_at)} />
      {machine.runtime_run_id && (
        <DetailRow
          label={translateUi("Runtime billing run")}
          value={machine.runtime_run_id}
          mono
          copyable
        />
      )}
      {machine.funded_until && (
        <DetailRow
          label={translateUi("Current funded deadline")}
          value={timeText(machine.funded_until)}
        />
      )}
      <DetailRow
        label={translateUi("Sandbox")}
        value={`${machine.sandbox_namespace}/${machine.sandbox_name}`}
        mono
      />
      <DetailRow
        label={translateUi("Sandbox UID")}
        value={machine.sandbox_uid ?? "Not observed"}
        mono
      />
      <DetailRow
        label={translateUi("Pod UID")}
        value={machine.pod_uid ?? "Not observed"}
        mono
      />
      <DetailRow
        label={translateUi("Workspace claim")}
        value={machine.pvc_name ?? "Not observed"}
        mono
      />
      <DetailRow
        label={translateUi("Workspace claim UID")}
        value={machine.pvc_uid ?? "Not observed"}
        mono
      />
      <DetailRow label={translateUi("Profile")} value={machine.profile.profile_version} mono />
      <p className="px-4 py-3 text-muted-foreground">{translateUi("These observed identifiers do not prove physical runtime stop or storage erasure.")}</p>
    </details>
  );
}

function LifecycleActionDialog({
  action,
  machine,
  policy,
  onClose,
  onAccepted,
  onReload,
}: {
  readonly action: OwnerAction;
  readonly machine: RemoteMachine;
  readonly policy?: RemoteMachinePolicy;
  readonly onClose: () => void;
  readonly onAccepted: (id: string) => void;
  readonly onReload: () => void;
}) {
  useUiTranslation();
  const ownerId = useAuthStore((s) => s.user?.id ?? "");
  const mutation = useRemoteMachineAction();
  const scope = `${machine.node_id}:${action}`;
  const [review] = useState(() => {
    try {
      return {
        intent: ownerId ? readRemoteMachineIntent(ownerId, scope) : null,
        revision: machine.revision,
        error: null,
      };
    } catch (error) {
      return {
        intent: null,
        revision: machine.revision,
        error:
          error instanceof Error
            ? error.message
            : "Stored action could not be read.",
      };
    }
  });
  const [error, setError] = useState<string | null>(review.error);
  const [conflict, setConflict] = useState(false);
  const form = useAppForm<z.infer<typeof actionReviewSchema>>({
    mode: "onChange",
    resolver: zodResolver(actionReviewSchema),
    defaultValues: { acknowledged: false },
  });
  const reviewRevision =
    review.intent?.body.expected_revision ?? review.revision;
  const label =
    action === "delete"
      ? "Delete permanently"
      : action === "resume"
        ? "Resume machine"
        : "Pause machine";
  async function submit() {
    if (!ownerId) {
      setError("Sign in as the machine owner before managing this resource.");
      return;
    }
    const body = {
      action,
      expected_revision: review.revision,
      ...(action === "delete"
        ? {
            data_policy_version:
              policy?.data_policy_version ?? machine.data_policy_version,
            acknowledge_data_loss: true,
          }
        : {}),
      ...(action === "resume"
        ? {
            profile_version: machine.profile.profile_version,
            policy_version: machine.policy_version,
            data_policy_version: machine.data_policy_version,
            acknowledge_shared_environment: true,
          }
        : {}),
    };
    try {
      if (action === "resume") assertRemoteMachineAdmission(ownerId);
      setError(null);
      const intent = getRemoteMachineIntent(ownerId, scope, body);
      const result = await mutation.mutateAsync({
        machineId: machine.node_id,
        body: remoteMachineActionRequestSchema.parse(intent.body),
        idempotencyKey: intent.idempotencyKey,
      });
      clearRemoteMachineIntent(ownerId, scope, intent.idempotencyKey);
      onAccepted(result.operation.id);
    } catch (cause) {
      setConflict(cause instanceof ApiError && cause.status === 409);
      setError(
        cause instanceof Error
          ? cause.message
          : "The operation could not be accepted. Retry keeps the same reviewed request.",
      );
    }
  }
  return (
    <GroupedDialog
      open
      onOpenChange={(open) => {
        if (!open && !mutation.isPending) onClose();
      }}
    >
      <GroupedDialogContent>
        <DialogHeader>
          <DialogTitle>{label}</DialogTitle>
          <DialogDescription>{translateUi("Review resource revision ")}{String(reviewRevision)}{translateUi(". Only the signed-in owner can authorize this lifecycle action. ")}</DialogDescription>
        </DialogHeader>
        <Form {...form}>
          <form onSubmit={form.handleSubmit(submit)} className="space-y-6">
            <GroupedList title={translateUi("Review action")}>
              <GroupedFooter>
                <div className="space-y-2">
                  {action === "resume" && (
                    <FreeResumePreflight machine={machine} />
                  )}
                  {action === "delete" ? (
                    <>
                      <p>{translateUi("This permanently removes the workspace and temporary runtime data, including HOME, /tmp and other temporary runtime files. There are no snapshots or recovery. Running work will be stopped, and resource cleanup remains pending until current Kubernetes observations confirm the original Sandbox, Pod and workspace PVC are absent after cascade cleanup. Underlying storage is handled by its reclaim policy. Accounting progress is tracked separately.")}</p>
                      <p>{translateUi("The cleanup target is")}{" "}
                        {policy
                          ? translateUi("{{value1}} hours", { value1: policy.cleanup_target_hours })
                          : translateUi("not reported")}{translateUi(", not a guaranteed erasure deadline. Submitting deletion does not mean all data has been physically erased. A durable tombstone and necessary evidence remain. A free slot is not released until finalization.")}</p>
                      <p>{translateUi("Deletion immediately denies further output reads. Output is never archived and may disappear before its one-hour maximum after completion. Terminal job metadata remains for")}{" "}
                        {policy
                          ? translateUi("{{value1}} days", { value1: policy.job_history_days })
                          : translateUi("the published retention period")}{translateUi(", and terminal operation history for")}{" "}
                        {policy
                          ? translateUi("{{value1}} days", { value1: policy.operation_history_days })
                          : translateUi("the published retention period")}
                        {translateUi(". Required audit and financial evidence is retained separately. ")}</p>
                    </>
                  ) : action === "pause" ? (
                    <>
                      <p>{translateUi("Pause stops the compute Pod and retains the same workspace and Machine identity. Completion is confirmed only after current Sandbox and Pod observations. Paused storage is free and remains until you choose deletion.")}</p>
                      <p>{translateUi("Resume starts a new runtime using the retained workspace; it does not restore processes, memory or old jobs. An uncertain stop remains pending for retry or operator review. A later top-up never resumes the machine automatically.")}</p>
                    </>
                  ) : (
                    <>
                      <p>{translateUi("Resume this free machine only after live eligibility and current Kubernetes lifecycle checks. A new runtime uses the retained workspace without restoring old processes or jobs. It will never silently switch to paid.")}</p>
                      <p>{translateUi("Retained profile: ")}{machine.profile.profile_version}{translateUi(". Policy: ")}{machine.policy_version}{translateUi(". Data policy:")}{" "}
                        {machine.data_policy_version}{translateUi(". Resume preserves the saved specification and workspace. ")}</p>
                      <p>{translateUi("Temporary storage has no fixed capacity commitment.")}{" "}{translateUi("Temporary data may be lost after pause or Pod recreation. All granted clients share the OS user and workspace. File roots do not isolate shell commands.")}</p>
                    </>
                  )}
                </div>
              </GroupedFooter>
              <FormField
                control={form.control}
                name="acknowledged"
                render={({ field }) => (
                  <GroupedField inline>
                    <div className="flex w-full items-start gap-3">
                      <FormControl>
                        <Switch
                          className="order-last shrink-0"
                          checked={field.value}
                          onCheckedChange={(checked) =>
                            field.onChange(checked === true)
                          }
                        />
                      </FormControl>
                      <FormLabel className="min-w-0 flex-1">{translateUi("I understand")}{" "}
                        {action === "delete"
                          ? translateUi("the irreversible data loss and cleanup policy")
                          : action === "pause"
                            ? translateUi("that work stops and the workspace is retained")
                            : translateUi("the current policies and shared environment risk")}
                        .
                      </FormLabel>
                    </div>
                    <GroupedMessage />
                  </GroupedField>
                )}
              />
              <GroupedFooter>
                {review.intent && (
                  <p className="text-14 text-muted-foreground">{translateUi("A previous request is awaiting a confirmed result. Retrying uses its original body and idempotency key.")}</p>
                )}
                {error && (
                  <div role="alert">
                    <ErrorBanner message={error} />
                  </div>
                )}
              </GroupedFooter>
              {review.error && (
                <>
                  <GroupedFooter>
                    <p>{translateUi("Review the current machine and operation state before discarding an unreadable request. Its previous outcome may be unknown.")}</p>
                  </GroupedFooter>
                  <GroupedRow asChild interactive>
                    <button
                      type="button"
                      onClick={() => {
                        clearRemoteMachineIntent(ownerId, scope);
                        onReload();
                        onClose();
                      }}
                    >{translateUi("Reset unreadable saved action and review")}</button>
                  </GroupedRow>
                </>
              )}
              {conflict && (
                <GroupedRow asChild interactive>
                  <button
                    type="button"
                    onClick={() => {
                      clearRemoteMachineIntent(ownerId, scope);
                      onReload();
                      onClose();
                    }}
                  >{translateUi("Reload and review a new action")}</button>
                </GroupedRow>
              )}
            </GroupedList>
            <GroupedDialogActions
              intent="create"
              label={translateUi("machine lifecycle acceptance")}
              dirty={form.formState.isDirty}
              pending={mutation.isPending}
              disabled={
                !form.formState.isValid || !form.watch("acknowledged") || conflict || Boolean(review.error)
              }
              save={form.handleSubmit(submit)}
              discard={() => form.reset()}
              saveLabel={label}
              saveVariant={action === "delete" ? "destructive" : "primary"}
            />
          </form>
        </Form>
      </GroupedDialogContent>
    </GroupedDialog>
  );
}

function FreeResumePreflight({ machine }: { readonly machine: RemoteMachine }) {
  useUiTranslation();
  const machineId = machine.node_id;
  const profileVersion = machine.profile.profile_version;
  const quote = useRemoteMachineQuote();
  const request = quote.mutate;
  useEffect(() => {
    request({
      free_slot: true,
      machine_id: machineId,
      profile_version: profileVersion,
    });
  }, [request, machineId, profileVersion]);
  return (
    <section aria-label={translateUi("Retained workspace resume preflight")}>
      {quote.error && (
        <p>{translateUi("Resume preflight is unavailable. Submitting repeats current checks; a saved accepted request can still recover its result.")}</p>
      )}
      <RemoteMachinePlatformReadiness grouped
        platform={!quote.error ? quote.data?.platform : undefined}
      />
      <RemoteMachineQuota grouped
        quota={!quote.error ? quote.data?.quota : undefined}
      />
    </section>
  );
}

function RemoteMachineTimeline({
  machineId,
  onOperation,
}: {
  readonly machineId: string;
  readonly onOperation: (id: string) => void;
}) {
  useUiTranslation();
  const [selectedEventId, setSelectedEventId] = useState<string | null>(null);
  const [pages, setPages] = useState<{
    machineId: string;
    cursors: (string | undefined)[];
  }>({ machineId, cursors: [undefined] });
  if (pages.machineId !== machineId)
    setPages({ machineId, cursors: [undefined] });
  const cursor =
    pages.machineId === machineId ? pages.cursors.at(-1) : undefined;
  const query = useRemoteMachineEvents(machineId, cursor);
  const events = query.error ? [] : (query.data?.events ?? []);
  const uniqueEvents = events.filter(
    (event, index) => events.findIndex((row) => row.id === event.id) === index,
  );
  const selectedEvent = uniqueEvents.find(
    (event) => event.id === selectedEventId,
  );
  return (
    <div className="space-y-4">
      <p className="text-14 text-muted-foreground">{translateUi("Safe lifecycle events only. This timeline contains no commands, environment values, file contents or job output. Terminal projections remain for 90 days; required active work, cleanup, idempotency and billing evidence are retained separately.")}</p>
      {query.isPending && (
        <p role="status" className="text-14">{translateUi("Loading operation timeline…")}</p>
      )}
      {query.error && (
        <ErrorBanner
          message={translateUi("Timeline unavailable. {{value1}}", { value1: query.error.message })}
          onRetry={() => void query.refetch()}
        />
      )}
      {!query.isPending && !query.error && !uniqueEvents.length && (
        <p className="rounded-lg border border-dashed border-border p-4 text-14 text-muted-foreground">{translateUi("No lifecycle events are available on this page.")}</p>
      )}
      <ol className="space-y-3">
        {uniqueEvents.map((event) => (
          <li
            key={event.id}
            className="space-y-2 rounded-xl border border-border/50 bg-card p-4"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="type-card-title">
                {readable(event.kind)}
              </span>
              <time
                className="text-13 text-text-tertiary"
                dateTime={event.created_at}
              >
                {time(event.created_at)}
              </time>
            </div>
            <p className="text-14 text-muted-foreground">{event.message}</p>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-13 text-text-tertiary">{translateUi("Responsibility: ")}{event.responsibility}
              </span>
              <Button
                variant="ghost"
                onClick={() => setSelectedEventId(event.id)}
              >{translateUi("Event details")}</Button>
            </div>
          </li>
        ))}
      </ol>
      <div className="space-y-2 text-14 text-muted-foreground">
        <p>{translateUi("Loaded ")}{uniqueEvents.length}{" "}
          {uniqueEvents.length === 1 ? translateUi("event") : translateUi("events")}{translateUi(" on this page")}</p>
        <p>
          {query.data?.next_cursor === undefined
            ? translateUi(" Older-history availability is unknown on this server.")
            : translateUi(" The server cursor preserves events with matching timestamps.")}
        </p>
        <div className="flex flex-wrap gap-2">
          <Button
            disabled={pages.cursors.length < 2 || query.isFetching}
            onClick={() =>
              setPages({ machineId, cursors: pages.cursors.slice(0, -1) })
            }
          >{translateUi("Newer events")}</Button>
          <Button
            disabled={!query.data?.next_cursor || query.isFetching}
            onClick={() => {
              if (query.data?.next_cursor)
                setPages({
                  machineId,
                  cursors: [...pages.cursors, query.data.next_cursor],
                });
            }}
          >{translateUi("Older events")}</Button>
          <Button
            onClick={() => {
              setPages({ machineId, cursors: [undefined] });
              void query.refetch();
            }}
          >{translateUi("Refresh timeline")}</Button>
        </div>
      </div>
      {selectedEvent && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setSelectedEventId(null);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>{translateUi("Event details")}</DialogTitle>
              <DialogDescription>{selectedEvent.message}</DialogDescription>
            </DialogHeader>
            <DetailRow label={translateUi("Event type")} value={selectedEvent.kind} />
            <DetailRow
              label={translateUi("Event time")}
              value={fullTime(selectedEvent.created_at) || translateUi("Not reported")}
            />
            <DetailRow
              label={translateUi("Responsibility")}
              value={selectedEvent.responsibility}
            />
            <DetailRow
              label={translateUi("Operation ID")}
              value={selectedEvent.operation_id}
              mono
              copyable
            />
            <DialogFooter>
              <Button
                onClick={() => {
                  setSelectedEventId(null);
                  onOperation(selectedEvent.operation_id);
                }}
              >{translateUi("View operation")}</Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}

function RemoteMachinePolicyPanel({
  machine,
  policy,
}: {
  readonly machine: RemoteMachine;
  readonly policy?: RemoteMachinePolicy;
}) {
  useUiTranslation();
  const owner = useAuthStore((state) => state.user?.id);
  const nodeQuery = useNode(machine.node_id);
  const node =
    !nodeQuery.error &&
    nodeQuery.data?.id === machine.node_id &&
    nodeQuery.data.owner.kind === "user" &&
    nodeQuery.data.owner.id === owner
      ? nodeQuery.data
      : undefined;
  return (
    <div className="space-y-6">
      <GroupedList title={translateUi("Confirmation policy")}>
        {nodeQuery.error ? (
          <GroupedFooter>
            <ErrorBanner
              message={translateUi("Confirmation policy unavailable. {{value1}}", { value1: nodeQuery.error.message })}
              onRetry={() => void nodeQuery.refetch()}
            />
          </GroupedFooter>
        ) : (
          <GroupedRow
            title={translateUi("Node confirmation policy")}
            accessory={
              node?.machine_confirm
                ? {
                    none: "No machine confirmation",
                    changes: "Confirm changes",
                    all: "Confirm every operation",
                  }[node.machine_confirm]
                : nodeQuery.isPending
                  ? "Loading confirmation policy…"
                  : "Not reported"
            }
          />
        )}
        <GroupedFooter>
          <p>{translateUi("Read-only settings from the Node detail. Agent access mode and source policies may require additional confirmation; a single setting does not authorize execution.")}</p>
        </GroupedFooter>
      </GroupedList>
      <GroupedList title={translateUi("Fixed profile and limits")}>
        <GroupedRow
          title={translateUi("CPU")}
          accessory={`${machine.profile.cpu_millis / 1000} vCPU`}
        />
        <GroupedRow
          title={translateUi("Memory")}
          accessory={`${machine.profile.memory_mib / 1024} GiB`}
        />
        <GroupedRow
          title={translateUi("Persistent workspace")}
          accessory={`${machine.profile.workspace_gib} GiB`}
        />
        <GroupedRow
          title={translateUi("Temporary storage")}
          accessory="No fixed capacity declared"
        />
        <GroupedRow
          title={translateUi("Concurrent commands")}
          accessory={policy ? String(policy.concurrent_jobs) : "Not reported"}
        />
        <GroupedRow
          title={translateUi("Command timeout")}
          accessory={
            policy
              ? `${policy.default_command_timeout_seconds}s default · ${policy.maximum_command_timeout_seconds}s maximum`
              : "Not reported"
          }
        />
        <GroupedRow
          title={translateUi("Output limits")}
          accessory={
            policy
              ? `${policy.job_output_bytes.toLocaleString(getFormattingLocale())} bytes per job · ${policy.machine_output_cache_bytes.toLocaleString(getFormattingLocale())} bytes machine cache`
              : "Not reported"
          }
        />
        <GroupedRow
          title={translateUi("Command input")}
          accessory="32 KiB command · 64 KiB stdin"
        />
        <GroupedFooter>
          <p>{translateUi("All subjects and child credentials share the command slots. There is no persistent queue; capacity rejection does not mean work is queued. File reads are paged at up to 4 KiB. Exact edits handle at most 16 MiB for both the original and result; this is not a universal file-size or write-request limit. Smaller gateway and protocol limits still apply. A command can stop before its requested timeout when authentication, grant, execution lease, funding or runtime authority expires.")}</p>
        </GroupedFooter>
      </GroupedList>
      <GroupedList title={translateUi("Network, environment and sharing")} footer={
          <div className="space-y-2">
            <p>{translateUi("Full Machine image includes Chromium, desktop and computer tooling. Only the selected capabilities are enabled; agent grants and live runtime readiness determine use. Only the human owner can watch or take over the desktop. Treat visible browser and desktop content as sensitive. External OAuth and Agent Key tools remain limited to authorized Commands and Files.")}</p>
            <p>{translateUi("This profile has no PTY, inbound ports, public IP or port mapping. It does not offer custom images, upgrades, autoscaling, exports or snapshots. This personal-account profile cannot be transferred to an organization or charged to an organization wallet.")}</p>
            <p>{translateUi("All authorized clients share the Machine and workspace. Commands and file tools use the shared command OS user. Authorized agents also share browser sessions in the existing shared mode. File roots constrain file tools and working directories; they do not isolate shell authority or secrets between clients.")}</p>
            <p>{translateUi("Only /workspace persists; HOME, /tmp, browser profiles and downloads are temporary unless safely saved in the workspace. Temporary storage is managed by the deployment environment; new Machines have no fixed temporary capacity commitment. Temporary data may be lost after pause or Pod recreation. A new runtime does not restore browser sessions or running processes.")}</p>
            <p>{translateUi("There is no persistent environment editor or secret manager. Job environment values are temporary. Downstream credentials stay in NyxID; each job must declare its services and remains bounded by its principal’s live service access and Machine service ceiling.")}</p>
          </div>
      } />
      <GroupedList title={translateUi("Retention and charging policy")}>
        <GroupedRow title={translateUi("Policy version")} accessory={machine.policy_version} />
        <GroupedRow
          title={translateUi("Data policy version")}
          accessory={machine.data_policy_version}
        />
        <GroupedFooter>
          <div className="space-y-2">
            <p>{translateUi("Job metadata retention:")}{" "}
              {policy ? translateUi("{{value1}} days", { value1: policy.job_history_days }) : translateUi("not reported")}{translateUi("; terminal operation retention:")}{" "}
              {policy ? translateUi("{{value1}} days", { value1: policy.operation_history_days }) : translateUi("not reported")}{translateUi(". Output is read only from the currently authorized live node, retained at most one hour after a job finishes, and can disappear earlier after cache eviction or runtime loss. ")}</p>
            <p>{translateUi("Deletion confirms Sandbox and related namespace object cleanup, terminal creation responsibilities and accounting. Underlying storage follows its reclaim policy; physical storage release or erasure is not verified. Cleanup target:")}{" "}
              {policy ? translateUi("{{value1}} hours", { value1: policy.cleanup_target_hours }) : translateUi("not reported")}{translateUi(". A target is not a completion guarantee. ")}</p>
            <p>{translateUi("Paused workspaces have no automatic expiry and no storage fee. A free machine never implies free downstream services. Runtime and gateway service charges are separate.")}</p>
            <p>{translateUi("Paid runs require an accepted rate and account-balance funding, with no per-instance cap. Account funds and runtime estimates are shared with other Machines and services, and do not promise a duration. Manual resume requires a new accepted quote after earlier liability is closed.")}</p>
          </div>
        </GroupedFooter>
      </GroupedList>
    </div>
  );
}

function RemoteMachineClientSetup() {
  useUiTranslation();
  const config = usePublicConfig();
  const url = config.data?.mcp_url;
  return (
    <GroupedList title={translateUi("Connect existing clients")} footer={<>
      <p>{translateUi("Use the same NyxID HTTP MCP endpoint as your existing services. Sign in using the existing OAuth flow, then review the Machine selection. For an Agent Key, manage Machine access on its parent Key detail page; child login credentials inherit that shared grant. No separate principal registration is required.")}</p>
      <p>{translateUi("Authenticate, discover tools, and use ")}<code>nyx__machine_list</code>{" "}{translateUi("to inspect granted machines before execution. Tool availability still depends on the server’s external authority protocol; configuration alone does not grant access.")}</p>
      <p className="text-warning">{translateUi("Do not paste tokens, credentials or job environment values into these configuration examples or chat.")}</p>
    </>}>
      {!url ? (
        <GroupedRow role="status" title={translateUi("The server MCP URL is unavailable. Open Settings → MCP when configuration is available.")} />
      ) : (
        ([
          ["Claude Code", ".mcp.json", buildClaudeCodeConfig(url)],
          ["Codex", "~/.codex/config.toml", buildCodexConfig(url)],
        ] as const).map(([name, path, value]) => (
          <GroupedRow key={name} className="block space-y-1">
            <p className="type-secondary text-text-tertiary">{name} · {path}</p>
            <div className="relative">
              <pre className="overflow-x-auto whitespace-pre-wrap break-all pr-12 font-mono type-body">{value}</pre>
              <Button size="icon" variant="ghost" className="absolute right-0 top-0"
                aria-label={translateUi("Copy {{value1}} HTTP MCP config", { value1: name })}
                onClick={() =>
                  void copyToClipboard(value).then(
                    () => toast.success(translateUi("{{value1}} config copied", { value1: name })),
                    () => toast.error(translateErrorMessage("Could not copy config")),
                  )}>
                <Copy className="size-[1.125em]" />
              </Button>
            </div>
          </GroupedRow>
        ))
      )}
    </GroupedList>
  );
}
