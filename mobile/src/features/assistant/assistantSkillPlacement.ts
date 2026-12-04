import type { AssistantHistory, AssistantMessage } from "./assistantTypes";
import type { SkillAction, SkillCard, SkillRun } from "./assistantSkillTypes";
import { proposalOrderOf } from "./assistantSkillOrder";

const OPEN_CARD = new Set<SkillCard["status"]>(["open", "starting", "attaching", "stale"]);
const OPEN_RUN = new Set<SkillRun["state"]>(["running", "waiting", "paused"]);

export interface SkillBlock {
  /** Proposals (main card first), each a group of cards. */
  readonly proposals: SkillCard[][];
  readonly runs: SkillRun[];
}

export interface SkillPlacement {
  /** By the ID of the last reply of the anchoring turn. */
  readonly byReply: ReadonlyMap<string, SkillBlock>;
  /** Open cards and runs whose turn is not loaded. */
  readonly tail: SkillBlock;
}

/**
 * Where skill rows render (#2331): a proposal under the last reply of the
 * turn that proposed it, a run under the last reply of the turn that started
 * it. Open ones whose turn is not loaded show after the transcript; closed
 * ones from turns not loaded wait until their page loads.
 */
export function placeSkillRows(
  history: AssistantHistory | undefined,
  messages: readonly AssistantMessage[],
): SkillPlacement {
  const replies = new Map<string, string>();
  for (const message of messages)
    if (message.role === "assistant") replies.set(message.turn_id, message.id);
  const byReply = new Map<string, { proposals: SkillCard[][]; runs: SkillRun[] }>();
  const tail = { proposals: [] as SkillCard[][], runs: [] as SkillRun[] };
  const slot = (turnId: string, open: boolean) => {
    const reply = replies.get(turnId);
    if (!reply) return open ? tail : undefined;
    let block = byReply.get(reply);
    if (!block) {
      block = { proposals: [], runs: [] };
      byReply.set(reply, block);
    }
    return block;
  };
  const groups = new Map<string, SkillCard[]>();
  for (const card of history?.skill_cards ?? [])
    groups.set(card.proposal_id, [...(groups.get(card.proposal_id) ?? []), card]);
  for (const group of groups.values()) {
    const ordered = proposalOrderOf(group);
    const first = ordered[0];
    if (!first) continue;
    slot(first.turn_id, ordered.some((card) => OPEN_CARD.has(card.status)))?.proposals.push(ordered);
  }
  for (const run of history?.skill_runs ?? [])
    slot(run.started_turn_id, OPEN_RUN.has(run.state) || run.resume_pending)?.runs.push(run);
  return { byReply, tail };
}

/** A message's skill actions as lines, named from the card or run record. */
export function skillActionLines(
  history: AssistantHistory | undefined,
  message: AssistantMessage,
): { kind: SkillAction["kind"]; name?: string }[] {
  return (message.skill_actions ?? []).map((action) => {
    const name =
      (action.run_id
        ? history?.skill_runs?.find((run) => run.id === action.run_id)?.skill.name
        : undefined) ??
      history?.skill_cards?.find((card) => card.id === action.card_id)?.skill.name;
    return name ? { kind: action.kind, name } : { kind: action.kind };
  });
}
