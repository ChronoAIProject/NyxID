import { useCallback, useMemo, useRef, useState } from "react";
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

/**
 * Where a press started (#2331): the conversation on screen, its selection
 * generation and the signed-in account. An answer that arrives after any of
 * them changed belongs to nothing on screen and is dropped.
 */
export interface SkillActionOrigin {
  readonly conversationId: string;
  readonly epoch: number;
  readonly authEpoch: number;
}

/** How the screen captures and checks an origin (see `useAssistant`). */
export interface SkillActionScope {
  readonly begin: (conversationId: string) => SkillActionOrigin;
  readonly current: (origin: SkillActionOrigin) => boolean;
}

/** What the owner sees about the last press on one card or run. */
export interface SkillPressState {
  /** The card or run whose action is in flight, if any. */
  readonly busyId?: string;
  /** Translated answers and failures, by card or run ID. */
  readonly notices: Readonly<Record<string, string>>;
  readonly errors: Readonly<Record<string, string>>;
}

interface OwnedPressState extends SkillPressState {
  /** The conversation these presses belong to. */
  readonly conversationId?: string;
  /** The press that set `busyId`. */
  readonly press?: number;
}

const NO_PRESSES: SkillPressState = { notices: {}, errors: {} };

/**
 * Skill card and run actions in one conversation (#2331): one idempotency
 * key per press (kept for a retry after a network failure) sent with the
 * record's revision on screen, the answer's
 * card or run applied by the revision rule, then a history refresh. Press
 * state belongs to the conversation that pressed: switching conversations or
 * accounts hides it, and a late answer only clears its own busy mark.
 */
export function useAssistantSkillActions({
  conversationId,
  scope,
  apply,
  refresh,
}: {
  conversationId: string | undefined;
  scope: SkillActionScope;
  apply: (
    origin: SkillActionOrigin,
    records: { card?: SkillCard | null; run?: SkillRun | null },
  ) => void;
  refresh: (id: string) => Promise<unknown>;
}) {
  const { t } = useAppLanguage();
  const keys = useRef(new SkillPressKeys(randomUUID)).current;
  const presses = useRef(0);
  const [owned, setOwned] = useState<OwnedPressState>(NO_PRESSES);
  const begin = (origin: SkillActionOrigin, id: string, press: number) =>
    setOwned((previous) => {
      const same = previous.conversationId === origin.conversationId;
      return {
        conversationId: origin.conversationId,
        busyId: id,
        press,
        notices: same ? previous.notices : {},
        errors: same ? previous.errors : {},
      };
    });
  const settle = (
    origin: SkillActionOrigin,
    press: number,
    id: string,
    live: boolean,
    notice?: string,
    error?: string,
  ) =>
    setOwned((previous) => {
      if (previous.conversationId !== origin.conversationId) return previous;
      const busy =
        previous.press === press
          ? { busyId: undefined, press: undefined }
          : { busyId: previous.busyId, press: previous.press };
      // A late answer for a conversation or account no longer on screen only
      // clears its own busy mark: no notice or error reaches another view.
      if (!live) return { ...previous, ...busy };
      const notices = { ...previous.notices };
      const errors = { ...previous.errors };
      delete notices[id];
      delete errors[id];
      if (notice) notices[id] = notice;
      if (error) errors[id] = error;
      return { ...previous, ...busy, notices, errors };
    });

  const cardAction = useCallback(
    async (card: SkillCard, action: SkillCardActionKind) => {
      if (!conversationId) return;
      const origin = scope.begin(conversationId);
      const press = ++presses.current;
      // Not now carries no key: repeating it is harmless.
      const slot = `${conversationId}:card:${card.id}:${action}`;
      const keyed =
        action === "dismiss" ? undefined : { key: keys.claim(slot), revision: card.revision };
      begin(origin, card.id, press);
      try {
        const answer = await assistantApi.skillCardAction(conversationId, card.id, action, keyed);
        keys.settle(slot);
        const live = scope.current(origin);
        if (live) apply(origin, answer);
        settle(origin, press, card.id, live, skillAnswerText(t, "card", answer.outcome));
      } catch (error) {
        keys.settle(slot, error);
        settle(origin, press, card.id, scope.current(origin), undefined, skillActionErrorText(t, error, "card"));
      }
      if (scope.current(origin)) void refresh(conversationId).catch(() => undefined);
    },
    [conversationId, scope, apply, refresh, keys, t],
  );

  const runAction = useCallback(
    async (run: SkillRun, action: SkillRunActionKind) => {
      if (!conversationId) return;
      const origin = scope.begin(conversationId);
      const press = ++presses.current;
      // Stop carries no key: stopping an ended run is already harmless.
      const slot = `${conversationId}:run:${run.id}:${action}`;
      const keyed =
        action === "stop" ? undefined : { key: keys.claim(slot), revision: run.revision };
      begin(origin, run.id, press);
      try {
        const answer = await assistantApi.skillRunAction(conversationId, run.id, action, keyed);
        keys.settle(slot);
        const live = scope.current(origin);
        if (live) apply(origin, answer);
        settle(origin, press, run.id, live, skillAnswerText(t, "run", answer.outcome, answer.reason));
      } catch (error) {
        keys.settle(slot, error);
        settle(origin, press, run.id, scope.current(origin), undefined, skillActionErrorText(t, error, "run"));
      }
      if (scope.current(origin)) void refresh(conversationId).catch(() => undefined);
    },
    [conversationId, scope, apply, refresh, keys, t],
  );

  const state = useMemo<SkillPressState>(
    () =>
      owned.conversationId !== undefined && owned.conversationId === conversationId
        ? { busyId: owned.busyId, notices: owned.notices, errors: owned.errors }
        : NO_PRESSES,
    [owned, conversationId],
  );
  return { state, cardAction, runAction };
}
