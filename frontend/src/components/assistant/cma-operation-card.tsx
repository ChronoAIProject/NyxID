import { useCardTranslation } from "./card-language";
import { WaitingSandbox } from "./cma-consent";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useEffect, useId, useRef, useState, type RefObject } from "react";
import { Circle, Clock3, ExternalLink, Loader2 } from "lucide-react";
import { safeCmaUrl } from "@/lib/assistant/cma-url";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import {
  isCmaOperationPending,
  type CmaOperation,
} from "@/schemas/cma-operation";
import { useFeature } from "@/hooks/use-feature-flag";
import { useCmaInitialTaskOutcome } from "@/hooks/use-cma-session";
import { cmaInitialTaskOutcome } from "@/lib/assistant/cma-session-api";
import { useAuthStore } from "@/stores/auth-store";
import {
  cmaSessionKeySchema,
  type CmaInitialTaskOutcome,
  type CmaSessionReference,
} from "@/schemas/cma-session";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { AssistantButton } from "./ui/button";
import { CmaAgentPanel } from "./cma-agent-panel";
import { CmaCardDetails, CmaCardFrame } from "./cma-card-frame";

function presentation(operation: CmaOperation) {
  const { state, reason, status, kind } = operation;
  if (!["cma_response", "cma_agent", "cma_provisioning"].includes(kind))
    return { label: "Activity details unavailable in this app version.", tone: "muted" };
  if (state === "cancelled")
    return { label: "Tracking stopped", tone: "muted" };
  if (state === "cancelling")
    return { label: "Stopping tracking", tone: "muted" };
  if (reason === "timeout")
    return { label: "Tracking timed out", tone: "warning" };
  if (
    kind === "cma_provisioning" && status === "succeeded" && operation.first_task &&
    (!reason || ["completed", "operation_failed", "operation_cancelled"].includes(reason) ||
      reason.startsWith("result_"))
  ) {
    if (operation.first_task === "waiting_approval")
      return { label: "Needs approval", tone: "warning" };
    if (operation.first_task === "cancelled")
      return { label: "Cancelled", tone: "muted" };
    return initialTaskPresentation[operation.first_task];
  }
  if (
    kind === "cma_response" &&
    reason === "operation_cancelled" &&
    status === "incomplete"
  ) {
    return { label: "Cancelled", tone: "muted" };
  }
  if (reason === "submission_failed")
    return { label: "Submission failed", tone: "error" };
  if (reason === "submission_uncertain") {
    return { label: "Submission unconfirmed", tone: "warning" };
  }
  if (
    reason === "operation_failed" ||
    ["failed", "incomplete", "cancelled", "stopped", "deleted"].includes(
      status ?? "",
    )
  ) {
    const label =
      status === "incomplete"
        ? "Incomplete"
        : status === "cancelled" || status === "stopped"
          ? "Stopped"
          : status === "deleted"
            ? "Deleted"
            : kind === "cma_response"
              ? "Failed"
              : "Needs attention";
    return {
      label,
      tone: ["cancelled", "stopped", "deleted"].includes(status ?? "")
        ? "muted"
        : "error",
    };
  }
  const succeeded =
    status ===
    (kind === "cma_response"
      ? "completed"
      : kind === "cma_provisioning"
        ? "succeeded"
        : "ready");
  if (
    reason &&
    reason !== "completed" &&
    !(reason.startsWith("result_") && succeeded)
  ) {
    return { label: "Status unavailable", tone: "warning" };
  }
  if (succeeded) {
    return {
      label: kind === "cma_response" ? "Completed" : "Ready",
      tone:
        kind === "cma_agent" && isCmaOperationPending(operation)
          ? "neutral"
          : "success",
    };
  }
  if (
    reason === "completed" ||
    ["completed", "succeeded", "ready"].includes(status ?? "")
  ) {
    return { label: "Status unavailable", tone: "warning" };
  }
  if (
    [
      "waiting_approval",
      "connection_required",
      "awaiting_connection",
      "waiting_for_connection",
    ].includes(status ?? "")
  ) {
    return {
      label:
        status === "waiting_approval" ? "Needs approval" : "Needs connection",
      tone: "warning",
    };
  }
  if (status === "paused") return { label: "Paused", tone: "muted" };
  if (state === "submitting") return { label: "Submitting", tone: "active" };
  if (!status) return { label: "Awaiting status", tone: "active" };
  if (status === "queued") return { label: "Queued", tone: "active" };
  if (["starting", "provisioning"].includes(status))
    return { label: "Starting", tone: "active" };
  if (["working", "running", "in_progress"].includes(status))
    return {
      label: kind === "cma_provisioning" ? "Starting" : "Working",
      tone: "active",
    };
  return { label: "Status unavailable", tone: "warning" };
}
const tones: Record<string, string> = {
  active: "text-primary-text",
  success: "text-success",
  warning: "text-warning",
  error: "text-destructive",
  muted: "text-text-tertiary",
  neutral: "text-text-tertiary",
};

const phases: Record<string, string> = {
  sandbox_creation: "Creating sandbox",
  sandbox_startup: "Starting sandbox",
  sandbox_ready: "Preparing sandbox",
  workspace_creation: "Preparing workspace",
  agent_creation: "Creating agent",
  agent_startup: "Starting agent",
  desktop_preparation: "Preparing desktop",
};

export function CmaOperationCard({
  operation,
  conversationId,
}: {
  readonly operation: CmaOperation;
  readonly conversationId?: string;
}) {
  useUiTranslation();
  const [collapsed, setCollapsed] = useState(false);
  const detailsId = useId();
  const scrollBody = useRef<HTMLDivElement>(null);
  const cmaUrl = setupRequirement(operation) ? undefined : safeCmaUrl(operation.cma_url);
  if (!["cma_response", "cma_agent", "cma_provisioning"].includes(operation.kind))
    return <p className="text-13 text-muted-foreground">{translateUi("Activity details unavailable in this app version.")}</p>;
  const title =
    operation.kind === "cma_provisioning" ? "CMA setup" : "CMA task";
  return (
    <CmaCardFrame
      title={title}
      ariaLabel={translateUi("CMA submission: {{value1}}", { value1: title })}
      controlSubject="CMA submission"
      operationId={operation.id}
      collapsed={collapsed}
      onToggle={() => setCollapsed((value) => !value)}
      detailsId={detailsId}
      scrollBody={scrollBody}
      controls={
        <>
          <CmaExecutionControl operations={[operation]} />
          {cmaUrl ? (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  asChild
                  variant="ghost"
                  size="icon"
                  className="text-foreground hover:bg-overlay-strong focus-visible:ring-2 focus-visible:ring-foreground focus-visible:ring-offset-2 focus-visible:ring-offset-card"
                >
                  <a
                    href={cmaUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    aria-label={translateUi("View in CMA")}
                  >
                    <ExternalLink aria-hidden="true" />
                  </a>
                </Button>
              </TooltipTrigger>
              <TooltipContent>{translateUi("View in CMA")}</TooltipContent>
            </Tooltip>
          ) : null}
        </>
      }
    >
      <CmaOperationProgress operation={operation} conversationId={conversationId} />
      <div id={detailsId} hidden={collapsed} className="space-y-2">
        <CmaOperationDetails
          operation={operation}
          scrollBody={scrollBody}
          visible={!collapsed}
        />
      </div>
    </CmaCardFrame>
  );
}

const LONG_REQUEST_MS = 10 * 60_000;

const initialTaskPresentation = {
  pending: { label: "Awaiting status", tone: "active" },
  completed: { label: "Completed", tone: "success" },
  failed: { label: "Failed", tone: "error" },
  needs_attention: { label: "Needs attention", tone: "warning" },
} satisfies Record<CmaInitialTaskOutcome, { label: string; tone: string }>;

/** Keep request status and notices when a live card replaces its receipt. */
export function CmaOperationProgress({
  operation,
  animate = true,
  conversationId,
  liveSession,
}: {
  readonly operation: CmaOperation;
  readonly animate?: boolean;
  readonly conversationId?: string;
  readonly liveSession?: CmaSessionReference;
}) {
  const ownerId = useAuthStore((state) => state.user?.id);
  const { service_id, agent_id, operation_id, kind, status } = operation;
  if (
    ownerId && conversationId && service_id && agent_id && operation_id &&
    kind === "cma_provisioning" && status === "succeeded" &&
    presentation(operation).label === "Ready" &&
    cmaSessionKeySchema.safeParse(`${service_id}:${agent_id}`).success
  ) {
    if (
      liveSession?.origin?.conversation_id === conversationId &&
      liveSession.connection.id === service_id && liveSession.agentId === agent_id
    ) {
      return <CmaRecordedProgress
        operation={operation}
        animate={animate}
        outcome={cmaInitialTaskOutcome(liveSession.initialTask, operation_id)}
      />;
    }
    return <CmaInitialTaskProgress
      operation={operation}
      animate={animate}
      ownerId={ownerId}
      conversationId={conversationId}
      receipt={{ connectionId: service_id, agentId: agent_id, operationId: operation_id }}
    />;
  }
  return <CmaRecordedProgress operation={operation} animate={animate} />;
}

function CmaInitialTaskProgress({
  operation, animate, ownerId, conversationId, receipt,
}: {
  readonly operation: CmaOperation;
  readonly animate: boolean;
  readonly ownerId: string;
  readonly conversationId: string;
  readonly receipt: { connectionId: string; agentId: string; operationId: string };
}) {
  const outcome = useCmaInitialTaskOutcome(ownerId, conversationId, operation.id, receipt);
  return <CmaRecordedProgress operation={operation} animate={animate} outcome={outcome} />;
}

function setupRequirement(operation: CmaOperation) {
  if (
    operation.kind !== "cma_provisioning" ||
    !((operation.state === "waiting" && !operation.reason) || operation.reason === "timeout") ||
    operation.status !== "waiting_for_connection" ||
    operation.agent_id
  ) return;
  return operation.setup_requirement;
}

function CmaRecordedProgress({
  operation, animate, outcome,
}: {
  readonly operation: CmaOperation;
  readonly animate: boolean;
  readonly outcome?: CmaInitialTaskOutcome | null;
}) {
  const { t: translateUi } = useCardTranslation();
  const observed = outcome ? initialTaskPresentation[outcome] : presentation(operation);
  const receiptPending = isCmaOperationPending(operation);
  const pending = receiptPending || outcome === "pending";
  const [now, setNow] = useState(Date.now);
  const running =
    pending &&
    operation.kind === "cma_response" &&
    observed.label === "Working";
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => {
      setNow(Date.now());
    }, 60_000);
    return () => {
      window.clearInterval(timer);
    };
  }, [running]);
  const requirement = setupRequirement(operation);
  if (requirement?.kind === "cma_consent") return <WaitingSandbox {...requirement} t={translateUi} />;
  const login = requirement?.login_url;
  if (login) {
    return (
      <>
        <p role="status" className="type-body text-foreground">
          {operation.reason === "timeout"
            ? translateUi("Tracking ended. Open the link, sign in to CMA once, then ask NyxBot for the result here.")
            : translateUi("Sign in to CMA once and your Sandbox will continue automatically.")}
        </p>
        <AssistantButton asChild>
          <a href={login} target="_blank" rel="noopener noreferrer">
            {translateUi("Sign in to CMA")}
            <ExternalLink aria-hidden="true" />
          </a>
        </AssistantButton>
      </>
    );
  }
  if (
    operation.kind === "cma_provisioning" &&
    operation.reason === "timeout" &&
    operation.status === "waiting_for_connection"
  ) {
    return (
      <p role="status" className="type-body text-foreground">
        {operation.setup_progress === "created"
          ? translateUi("Your Sandbox was created. Ask NyxBot for the result here.")
          : translateUi("Tracking ended. Ask NyxBot here to check your Sandbox and get the result.")}
      </p>
    );
  }
  // Elapsed request time never changes the persisted remote outcome.
  const createdAt = Date.parse(operation.created_at);
  const takingLonger =
    running && Number.isFinite(createdAt) && now - createdAt >= LONG_REQUEST_MS;
  const { label, tone } = takingLonger
    ? { label: "Taking longer than usual", tone: "warning" }
    : observed;
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span
          role="status"
          aria-live="polite"
          className="flex items-center gap-1.5 text-13 text-foreground"
        >
          {animate &&
          pending &&
          tone === "active" &&
          ["Submitting", "Starting", "Working"].includes(label) ? (
            <Loader2
              aria-hidden="true"
              className="h-3.5 w-3.5 animate-spin motion-reduce:animate-none text-primary-text"
            />
          ) : label === "Queued" ? (
            <Clock3
              aria-hidden="true"
              className="h-3.5 w-3.5 text-text-tertiary"
            />
          ) : (
            <Circle
              aria-hidden="true"
              className={cn("h-2 w-2 fill-current", tones[tone])}
            />
          )}
          {label === "Needs attention" ? translateUi("Needs attention") : label}
        </span>
        <span aria-hidden="true" className="text-text-tertiary">
          ·
        </span>
        <span className="text-13 text-muted-foreground">
          {pending ? translateUi("Tracking progress") : translateUi("Status recorded")}
        </span>
      </div>
      {takingLonger ? (
        <p className="text-13 text-warning">{translateUi("This request has been open for at least 10 minutes. CMA still reports it as running. View its progress, or ask NyxBot to cancel this task.")}</p>
      ) : null}
      {operation.reason === "timeout" ? (
        <p className="text-13 text-warning">{translateUi("Automatic tracking reached its time limit. CMA may still be running. Check its status before submitting it again.")}</p>
      ) : null}
      {tone === "warning" && !pending && operation.reason !== "timeout" ? (
        <p className="text-13 text-muted-foreground">{translateUi("CMA’s final outcome could not be confirmed. Check the operation before submitting it again.")}</p>
      ) : null}
      {operation.phase && phases[operation.phase] && receiptPending ? (
        <p className="text-13 text-muted-foreground">
          {phases[operation.phase]}
        </p>
      ) : null}
      {tone === "success" && operation.reason?.startsWith("result_") ? (
        <p className="text-13 text-muted-foreground">{translateUi("CMA finished, but its final result is unavailable here.")}</p>
      ) : null}
      {operation.state === "cancelled" && operation.status !== "waiting_for_connection" ? (
        <p className="text-13 text-muted-foreground">{translateUi("Tracking ended. CMA may still be running.")}</p>
      ) : null}
    </>
  );
}

export function CmaOperationDetails({
  operation,
  scrollBody,
  visible,
}: {
  readonly operation: CmaOperation;
  readonly scrollBody: RefObject<HTMLDivElement | null>;
  readonly visible: boolean;
}) {
  useUiTranslation();
  return (
    <CmaCardDetails
      label={translateUi("Submission details")}
      scrollBody={scrollBody}
      visible={visible}
    >
      <dl className="space-y-2">
        <CmaOperationMetadata operation={operation} />
      </dl>
    </CmaCardDetails>
  );
}

function CmaOperationMetadata({
  operation,
}: {
  readonly operation: CmaOperation;
}) {
  useUiTranslation();
  const lastChecked = operation.checked_at
    ? new Date(operation.checked_at)
    : null;
  return (
    <>
      <div>
        <dt>{translateUi("Monitored by")}</dt>
        <dd className="mt-0.5 break-words text-muted-foreground">
          {operation.monitor_name}
        </dd>
      </div>
      {operation.agent_id ? (
        <div>
          <dt>{translateUi("Session ID")}</dt>
          <dd className="mt-0.5 break-all font-mono text-muted-foreground">
            {operation.agent_id}
          </dd>
        </div>
      ) : null}
      {operation.operation_id &&
      operation.operation_id !== operation.agent_id ? (
        <div>
          <dt>{translateUi("Operation ID")}</dt>
          <dd className="mt-0.5 break-all font-mono text-muted-foreground">
            {operation.operation_id}
          </dd>
        </div>
      ) : null}
      {operation.idempotency_key ? (
        <div>
          <dt>{translateUi("Idempotency key")}</dt>
          <dd className="mt-0.5 break-all font-mono text-muted-foreground">
            {operation.idempotency_key}
          </dd>
        </div>
      ) : null}
      {lastChecked && Number.isFinite(lastChecked.getTime()) ? (
        <div>
          <dt>{translateUi("Last checked")}</dt>
          <dd className="mt-0.5 text-muted-foreground">
            <time dateTime={operation.checked_at!}>
              {lastChecked.toLocaleString(getFormattingLocale())}
            </time>
          </dd>
        </div>
      ) : null}
    </>
  );
}

function hasExecutionReference(operation: CmaOperation) {
  return Boolean(
    operation.agent_ref_id && /^[0-9a-f-]{36}$/i.test(operation.agent_ref_id),
  );
}

function orderedRequests(operations: readonly CmaOperation[]) {
  return [...operations].sort(
    (a, b) =>
      Number(isCmaOperationPending(b)) - Number(isCmaOperationPending(a)) ||
      Date.parse(b.created_at) - Date.parse(a.created_at),
  );
}

export function CmaExecutionControl({
  operations,
}: {
  readonly operations: readonly CmaOperation[];
}) {
  useUiTranslation();
  const enabled = useFeature(FEATURE_FLAG.ASSISTANT_CMA_SANDBOXES);
  const operation = orderedRequests(operations).find(hasExecutionReference);
  if (!enabled || !operation) return null;
  return (
    <CmaAgentPanel
      key={`${operation.agent_ref_id}:${operation.response_id ?? ""}`}
      agentId={operation.agent_ref_id!}
      responseId={operation.response_id ?? undefined}
    />
  );
}

export function CmaSessionRequests({
  operations,
  scrollBody,
  visible,
  conversationId,
  session,
}: {
  readonly operations: readonly CmaOperation[];
  readonly scrollBody: RefObject<HTMLDivElement | null>;
  readonly visible: boolean;
  readonly conversationId?: string;
  readonly session: CmaSessionReference;
}) {
  useUiTranslation();
  const [limit, setLimit] = useState(3);
  const ordered = orderedRequests(operations);
  if (!ordered.length) return null;
  return (
    <CmaCardDetails
      label={translateUi("Submission details")}
      scrollBody={scrollBody}
      visible={visible}
    >
      <section aria-label={translateUi("CMA requests")} className="space-y-3">
        <h4 className="type-group-label text-text-tertiary">{translateUi("Request status")}</h4>
        {ordered.slice(0, limit).map((operation) => (
          <section
            key={operation.id}
            aria-label={translateUi("CMA request: {{value1}}, {{value2}}", { value1: operation.monitor_name, value2: operation.created_at })}
            data-cma-request={operation.id}
            className="space-y-1"
          >
            <p className="text-13 text-muted-foreground">
              {operation.monitor_name} ·{" "}
              <time dateTime={operation.created_at}>
                {Number.isFinite(Date.parse(operation.created_at))
                  ? new Date(operation.created_at).toLocaleString(getFormattingLocale())
                  : translateUi("Time unavailable")}
              </time>
            </p>
            <CmaOperationProgress operation={operation} animate={false} conversationId={conversationId} liveSession={session} />
            <dl className="space-y-2 pt-1">
              <CmaOperationMetadata operation={operation} />
            </dl>
          </section>
        ))}
        {ordered.length > limit ? (
          <Button
            variant="ghost"
            size="sm"
            onClick={() => setLimit((value) => value + 3)}
          >{translateUi("Show older requests (")}{ordered.length - limit})
          </Button>
        ) : null}
      </section>
    </CmaCardDetails>
  );
}
