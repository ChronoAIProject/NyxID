import { useMutation, useQueryClient } from "@tanstack/react-query";
import { translateUi } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-client";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { useAuthStore } from "@/stores/auth-store";
import type { SkillCardActionResponse, SkillRunActionResponse } from "@/schemas/assistant-skill-runs";

export type SkillCardActionKind = "start" | "dismiss" | "refresh";
export type SkillRunActionKind = "stop" | "resume" | "retry";

/**
 * Idempotency keys for skill clicks (#2331): one key per click. A click that
 * failed on the network keeps its key, so pressing the same button again
 * retries that same request; any answer from the server ends it. A keyed
 * click also carries the record's revision on screen: the server acts on a
 * new key only at that revision and otherwise answers `changed`.
 */
const retainedKeys = new Map<string, { key: string; revision: number }>();

export function clickKey(slot: string, revision: number): { key: string; revision: number } {
  const retained = retainedKeys.get(slot);
  if (retained) return retained;
  const press = { key: crypto.randomUUID(), revision };
  retainedKeys.set(slot, press);
  return press;
}

function settleKey(slot: string, error?: unknown) {
  if (!isNetworkError(error)) retainedKeys.delete(slot);
}

export function isNetworkError(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 0 || error.errorResponse.error === "network_error");
}

/** A translated message for a failed skill action. */
export function skillActionErrorMessage(error: unknown, target: "card" | "run"): string {
  if (isNetworkError(error)) return translateUi("Couldn't reach NyxID. Try again.");
  if (error instanceof ApiError) {
    if (error.status === 403) {
      return translateUi("Skill cards are not available for your account in this conversation.");
    }
    if (error.status === 503 && error.errorResponse.error === "security_readiness_unavailable") {
      return translateUi("NyxID is finishing an update. Try again in a minute.");
    }
    if (error.status === 409) {
      return target === "card"
        ? translateUi("This skill card is closed.")
        : translateUi("This skill run changed. Check its latest state.");
    }
  }
  return translateUi("Couldn't update the skill. Try again.");
}

function useInvalidateHistory() {
  const queryClient = useQueryClient();
  const userId = useAuthStore((state) => state.user?.id);
  return (conversationId: string | undefined) => {
    if (!conversationId) return;
    void queryClient.invalidateQueries({ queryKey: nyxBotQueryKeys.history(userId, conversationId) });
  };
}

/**
 * A click carries the conversation it was made in, so its request and the
 * history refresh after it stay with that conversation even if the view
 * switched to another one while the answer was on its way (#2331).
 */
export interface SkillCardClick {
  readonly conversationId: string | undefined;
  readonly cardId: string;
  readonly action: SkillCardActionKind;
  /** The card's revision on screen when pressed. */
  readonly revision: number;
}

export interface SkillRunClick {
  readonly conversationId: string | undefined;
  readonly runId: string;
  readonly action: SkillRunActionKind;
  /** The run's revision on screen when pressed. */
  readonly revision: number;
}

/** Start (or Add & start), Not now and Refresh on a skill card. */
export function useSkillCardAction() {
  const invalidate = useInvalidateHistory();
  return useMutation<SkillCardActionResponse, Error, SkillCardClick>({
    mutationFn: async ({ conversationId, cardId, action, revision }) => {
      if (!conversationId) throw new Error(translateUi("Couldn't update the skill. Try again."));
      // Not now carries no key: the server makes repeating it harmless.
      const slot = `${conversationId}:card:${cardId}:${action}`;
      const keyed = action === "dismiss" ? undefined : clickKey(slot, revision);
      try {
        const response = await nyxAgentTransport.skillCardAction(conversationId, cardId, action, keyed);
        settleKey(slot);
        return response;
      } catch (error) {
        settleKey(slot, error);
        throw error;
      }
    },
    onSettled: (_data, _error, click) => invalidate(click.conversationId),
  });
}

/** Stop, Resume and Retry on a skill run. */
export function useSkillRunAction() {
  const invalidate = useInvalidateHistory();
  return useMutation<SkillRunActionResponse, Error, SkillRunClick>({
    mutationFn: async ({ conversationId, runId, action, revision }) => {
      if (!conversationId) throw new Error(translateUi("Couldn't update the skill. Try again."));
      // Stop carries no key: stopping an ended run is already harmless.
      const slot = `${conversationId}:run:${runId}:${action}`;
      const keyed = action === "stop" ? undefined : clickKey(slot, revision);
      try {
        const response = await nyxAgentTransport.skillRunAction(conversationId, runId, action, keyed);
        settleKey(slot);
        return response;
      } catch (error) {
        settleKey(slot, error);
        throw error;
      }
    },
    onSettled: (_data, _error, click) => invalidate(click.conversationId),
  });
}
