import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { RotateCcw, SkipForward, StopCircle } from "lucide-react";
import { ActionCard } from "@/components/assistant/blocks/action-card";
import { ApprovalCard } from "@/components/assistant/blocks/approval-card";
import { InputCard } from "@/components/assistant/blocks/input-card";
import { TaskPlanCard } from "@/components/assistant/blocks/task-plan-card";
import { Button } from "@/components/ui/button";
import { actionSummaryBlock } from "@/lib/assistant/chat-action-presentation";
import type {
  ChatActorProjection,
  ChatActorStep,
  ChatPendingInput,
} from "@/lib/assistant/chat-actor-state";
import type { ChatInputAnswer } from "@/lib/assistant/chat-api";
import type { ChatPlanGate } from "@/lib/assistant/chat-task-plan";
import type { ActionReport } from "@/schemas/assistant-actions";
import type { InputCardContentBlock } from "@/types/assistant";

function inputBlock(input: ChatPendingInput, stateVersion: number): InputCardContentBlock {
  return {
    type: "input_card",
    block_id: `current-input:${input.requestId}`,
    request_id: input.requestId,
    prompt: input.prompt,
    options: input.options.map((option) => ({
      option_id: option.optionId,
      label: option.label,
      description: option.description,
    })),
    allow_free_text: input.allowFreeText,
    multi_select: input.multiSelect,
    state_version: stateVersion,
    status: "pending",
  };
}

export function ChatActorControls({
  projection,
  disabled,
  actionOverrides,
  onResolveInput,
  onResolveApproval,
  onResolvePlan,
  onStop,
  onControlStep,
  onActionProgress,
  onBlockAction,
  onResolveAction,
}: {
  readonly projection: ChatActorProjection | null;
  readonly disabled: boolean;
  readonly actionOverrides: ReadonlyMap<
    string,
    { readonly status?: string; readonly note?: string }
  >;
  readonly onResolveInput: (
    answer: ChatInputAnswer,
    input: ChatPendingInput,
  ) => Promise<void>;
  readonly onResolveApproval: (
    requestId: string,
    approved: boolean,
  ) => Promise<void>;
  readonly onResolvePlan: (
    confirmed: boolean,
    gate: ChatPlanGate,
  ) => Promise<void>;
  readonly onStop: () => Promise<void>;
  readonly onControlStep: (
    type: "step.retry" | "step.skip",
    step: ChatActorStep,
  ) => Promise<void>;
  readonly onActionProgress: (actionRequestId: string, active: boolean) => void;
  readonly onBlockAction: (actionRequestId: string, note: string) => void;
  readonly onResolveAction: (report: ActionReport) => Promise<void>;
}) {
  useUiTranslation();
  if (!projection) return null;
  const actions = [...projection.actions.values()];
  const controllableSteps = [...projection.steps.values()].filter(
    (step) => step.availableActions.retry || step.availableActions.skip,
  );
  // Only undecided approval cards stay in the pinned controls footer; once
  // committed, decided approvals leave the stack instead of accumulating.
  const approvalCards = [...projection.approvalCards.values()].filter(
    (block) => block.decision === null,
  );
  const hasControls = Boolean(
    projection.task ||
      projection.pendingInput ||
      approvalCards.length ||
      actions.length ||
      controllableSteps.length,
  );
  if (!hasControls) return null;

  return (
    <section aria-label={translateUi("Actor controls")} className="space-y-3">
      {disabled ? (
        <p role="status" className="text-13 text-muted-foreground">{translateUi("Waiting for current state before controls can be used.")}</p>
      ) : null}
      {projection.task ? (
        <TaskPlanCard
          block={{
            type: "task_plan",
            block_id: `current-task:${projection.task.taskId}`,
            state_version: projection.stateVersion,
            progress_sequence: projection.progressSequence,
            plan: projection.task,
          }}
          disabled={disabled}
          onStop={onStop}
          onRetry={(stepId) => {
            const step = projection.steps.get(stepId);
            return step ? onControlStep("step.retry", step) : Promise.resolve();
          }}
          onSkip={(stepId) => {
            const step = projection.steps.get(stepId);
            return step ? onControlStep("step.skip", step) : Promise.resolve();
          }}
          onResolve={(confirmed) => {
            const gate = projection.task?.gate;
            return gate ? onResolvePlan(confirmed, gate) : Promise.resolve();
          }}
        />
      ) : null}

      {projection.pendingInput ? (
        <InputCard
          block={inputBlock(projection.pendingInput, projection.stateVersion)}
          disabled={disabled}
          onResolve={(answer) =>
            onResolveInput(answer, projection.pendingInput as ChatPendingInput)
          }
        />
      ) : null}

      {approvalCards.map((block) => (
        <ApprovalCard
          key={block.approval_request_id}
          block={block}
          disabled={disabled}
          onDecide={(approved) =>
            onResolveApproval(block.approval_request_id, approved)
          }
        />
      ))}

      {controllableSteps.map((step) => (
        <section key={step.stepId} className="rounded-lg border border-border bg-card px-3 py-2.5">
          <div className="type-row-title text-foreground">
            {step.description || step.stepId}
          </div>
          <div className="mt-2 flex gap-2">
            {step.availableActions.retry ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={disabled}
                onClick={() => void onControlStep("step.retry", step)}
              >
                <RotateCcw />{translateUi(" Retry")}</Button>
            ) : null}
            {step.availableActions.skip ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={disabled}
                onClick={() => void onControlStep("step.skip", step)}
              >
                <SkipForward />{translateUi(" Skip")}</Button>
            ) : null}
            {step.availableActions.stop ? (
              <Button
                type="button"
                size="sm"
                variant="destructive"
                disabled={disabled}
                onClick={() => void onStop()}
              >
                <StopCircle />{translateUi(" Stop")}</Button>
            ) : null}
          </div>
        </section>
      ))}

      {actions.map((summary) => {
        const block = actionSummaryBlock(
          summary,
          actionOverrides.get(summary.actionRequestId),
        );
        return (
          <ActionCard
            key={summary.actionRequestId}
            block={block}
            disabled={disabled}
            onProgress={(_, active) => onActionProgress(summary.actionRequestId, active)}
            onBlock={(_, note) => onBlockAction(summary.actionRequestId, note)}
            onResolve={onResolveAction}
          />
        );
      })}
    </section>
  );
}
