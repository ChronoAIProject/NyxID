import type { AssistantHistory } from "./assistantTypes";
import type { SkillCard, SkillRun } from "./assistantSkillTypes";

/**
 * The revision rule for skill cards and runs (#2331), as on the web: per ID
 * the highest revision seen across history polls, live refreshes and action
 * answers wins, so a slow poll never rewinds a card or run. An equal revision
 * takes the latest observation (derived fields such as `actions` can change
 * without a stored change) but keeps the previous object when nothing
 * differs.
 */
interface Revisioned {
  readonly id: string;
  readonly revision: number;
}

export function newerRecord<T extends Revisioned>(
  current: T | undefined,
  incoming: T,
): T {
  if (!current) return incoming;
  if (incoming.revision < current.revision) return current;
  if (
    incoming.revision === current.revision &&
    JSON.stringify(current) === JSON.stringify(incoming)
  )
    return current;
  return incoming;
}

/** Merge `incoming` into `existing`; records only `existing` has stay. */
export function mergeByRevision<T extends Revisioned>(
  existing: readonly T[],
  incoming: readonly T[],
): T[] {
  const merged = new Map(existing.map((record) => [record.id, record]));
  for (const record of incoming)
    merged.set(record.id, newerRecord(merged.get(record.id), record));
  return [...merged.values()];
}

/**
 * Apply a card or run from an action answer by the revision rule. With
 * `conversationId` (where the press started), a history of any other
 * conversation is returned unchanged.
 */
export function applySkillRecords(
  history: AssistantHistory | undefined,
  records: { card?: SkillCard | null; run?: SkillRun | null },
  conversationId?: string,
): AssistantHistory | undefined {
  if (!history || (!records.card && !records.run)) return history;
  if (conversationId !== undefined && history.conversation.id !== conversationId)
    return history;
  return {
    ...history,
    skill_cards: records.card
      ? mergeByRevision(history.skill_cards ?? [], [records.card])
      : history.skill_cards,
    skill_runs: records.run
      ? mergeByRevision(history.skill_runs ?? [], [records.run])
      : history.skill_runs,
  };
}
