import { useCallback, useRef, useState } from "react";
import { randomUUID } from "expo-crypto";
import { assistantApi } from "../../lib/api/assistantApi";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import {
  SkillPressKeys,
  skillActionErrorText,
  skillAnswerText,
} from "./assistantSkillActions";
import type {
  SkillCard,
  SkillCardActionKind,
  SkillRun,
  SkillRunActionKind,
} from "./assistantSkillTypes";

/** What the owner sees about the last press on one card or run. */
export interface SkillPressState {
  /** The card or run whose action is in flight, if any. */
  readonly busyId?: string;
  /** Translated answers and failures, by card or run ID. */
  readonly notices: Readonly<Record<string, string>>;
  readonly errors: Readonly<Record<string, string>>;
}

/**
 * Skill card and run actions in one conversation (#2331): one idempotency
 * key per press (kept for a retry after a network failure), the answer's
 * card or run applied by the revision rule, then a history refresh.
 */
export function useAssistantSkillActions({
  conversationId,
  apply,
  refresh,
}: {
  conversationId: string | undefined;
  apply: (records: { card?: SkillCard | null; run?: SkillRun | null }) => void;
  refresh: (id: string) => Promise<unknown>;
}) {
  const { t } = useAppLanguage();
  const keys = useRef(new SkillPressKeys(randomUUID)).current;
  const [state, setState] = useState<SkillPressState>({ notices: {}, errors: {} });
  const settle = (id: string, notice?: string, error?: string) =>
    setState((previous) => {
      const notices = { ...previous.notices };
      const errors = { ...previous.errors };
      delete notices[id];
      delete errors[id];
      if (notice) notices[id] = notice;
      if (error) errors[id] = error;
      return { busyId: undefined, notices, errors };
    });
  const begin = (id: string) =>
    setState((previous) => ({ ...previous, busyId: id }));

  const cardAction = useCallback(
    async (card: SkillCard, action: SkillCardActionKind) => {
      if (!conversationId) return;
      // Not now carries no key: repeating it is harmless.
      const slot = `${conversationId}:card:${card.id}:${action}`;
      const key = action === "dismiss" ? undefined : keys.claim(slot);
      begin(card.id);
      try {
        const answer = await assistantApi.skillCardAction(conversationId, card.id, action, key);
        keys.settle(slot);
        apply(answer);
        settle(card.id, skillAnswerText(t, "card", answer.outcome));
      } catch (error) {
        keys.settle(slot, error);
        settle(card.id, undefined, skillActionErrorText(t, error, "card"));
      }
      void refresh(conversationId).catch(() => undefined);
    },
    [conversationId, apply, refresh, keys, t],
  );

  const runAction = useCallback(
    async (run: SkillRun, action: SkillRunActionKind) => {
      if (!conversationId) return;
      // Stop carries no key: stopping an ended run is already harmless.
      const slot = `${conversationId}:run:${run.id}:${action}`;
      const key = action === "stop" ? undefined : keys.claim(slot);
      begin(run.id);
      try {
        const answer = await assistantApi.skillRunAction(conversationId, run.id, action, key);
        keys.settle(slot);
        apply(answer);
        settle(run.id, skillAnswerText(t, "run", answer.outcome, answer.reason));
      } catch (error) {
        keys.settle(slot, error);
        settle(run.id, undefined, skillActionErrorText(t, error, "run"));
      }
      void refresh(conversationId).catch(() => undefined);
    },
    [conversationId, apply, refresh, keys, t],
  );

  return { state, cardAction, runAction };
}
