import { describe, expect, it } from "vitest";
import { parseNyxAgentLiveEvent } from "@/lib/assistant/nyxagent-live";
import { nyxAgentHistorySchema, nyxAgentMessageSchema } from "./assistant-nyxagent";
import {
  skillCardActionResponseSchema,
  skillCardSchema,
  skillRunActionResponseSchema,
  skillRunSchema,
} from "./assistant-skill-runs";
import { skillCard, skillRun } from "@/lib/assistant/__fixtures__/skill-records";

const conversation = {
  id: `nyxa-${"1".repeat(32)}`,
  title: "Question",
  model: "nyxagent/chat",
  created_at: "2026-11-16T10:00:00Z",
  last_message_at: "2026-11-16T10:00:00Z",
  message_count: 1,
  pending_acknowledgements: 0,
  active_turn: null,
  context_reset_at: null,
};
const message = {
  id: "m",
  seq: 1,
  turn_id: "turn",
  role: "event",
  text: "Started a suggested skill from its card.",
  status: "completed",
  error_code: null,
  created_at: "2026-11-16T10:00:00Z",
};

describe("skill card and run schemas", () => {
  it("reads the server's card and run responses", () => {
    expect(skillCardSchema.parse(skillCard()).actions).toEqual({ start: true, dismiss: true, refresh: false });
    const run = skillRunSchema.parse(skillRun());
    expect(run.steps.map((step) => step.state)).toEqual(["done", "running", "to_do"]);
    // `stale` is additive: older servers omit it.
    const legacy: Record<string, unknown> = { ...skillRun() };
    delete legacy.stale;
    expect(skillRunSchema.parse(legacy).stale).toBeUndefined();
  });

  it("tolerates unknown states, wait kinds, outcome and stale codes from a newer server", () => {
    const card = skillCardSchema.parse({ ...skillCard(), status: "archived", start_mode: "later", outcome: "brand_new_code" });
    expect(card.status).toBe("unknown");
    expect(card.start_mode).toBe("unknown");
    expect(card.outcome).toBe("brand_new_code");
    const run = skillRunSchema.parse({
      ...skillRun({ stale: "brand_new_stale" }),
      state: "hibernating",
      steps: [{
        id: "step-1", title: "T", state: "teleporting", detail: null, asks_you: false,
        outcome: { code: "brand_new_outcome", reason: "brand_new_reason" },
        wait: { kind: "telepathy", id: "x" },
      }],
    });
    expect(run.state).toBe("unknown");
    expect(run.stale).toBe("brand_new_stale");
    expect(run.steps[0]).toMatchObject({
      state: "unknown",
      outcome: { code: "brand_new_outcome", reason: "brand_new_reason" },
      wait: { kind: "unknown", id: "x" },
    });
  });

  it("isolates a malformed card or run instead of failing the transcript", () => {
    const history = nyxAgentHistorySchema.parse({
      conversation,
      messages: [message],
      before_seq: null,
      skill_cards: [skillCard(), { id: "broken" }],
      skill_runs: [skillRun(), { id: 7 }],
    });
    expect(history.skill_cards?.map((card) => card.id)).toEqual(["card-1"]);
    expect(history.skill_runs?.map((run) => run.id)).toEqual(["run-1"]);
    expect(history.unsupported_history_items).toBe(2);
  });

  it("leaves histories without skill activity exactly as before", () => {
    const history = nyxAgentHistorySchema.parse({ conversation, messages: [message], before_seq: null });
    expect(history.skill_cards).toBeUndefined();
    expect(history.skill_runs).toBeUndefined();
    expect(history.messages[0]?.skill_actions).toBeUndefined();
  });

  it("keeps the skill actions that parse and drops malformed ones", () => {
    const parsed = nyxAgentMessageSchema.parse({
      ...message,
      skill_actions: [
        { kind: "started", card_id: "card-1", run_id: "run-1" },
        { kind: "teleported", card_id: "card-2" },
        { card_id: 3 },
      ],
    });
    expect(parsed.skill_actions).toEqual([
      { kind: "started", card_id: "card-1", run_id: "run-1" },
      { kind: "unknown", card_id: "card-2" },
    ]);
  });

  it("reads the six route responses", () => {
    for (const outcome of ["queued", "dismissed", "attaching", "already_started", "already_queued", "stale", "run_open"]) {
      expect(skillCardActionResponseSchema.parse({ outcome, card: skillCard() }).outcome).toBe(outcome);
    }
    expect(skillCardActionResponseSchema.parse({ outcome: "queued", card: skillCard(), run: skillRun() }).run?.id).toBe("run-1");
    for (const outcome of ["stopped", "already_ended", "queued", "already_queued", "run_open"]) {
      expect(skillRunActionResponseSchema.parse({ outcome, run: skillRun() }).run.id).toBe("run-1");
    }
    expect(skillRunActionResponseSchema.parse({ outcome: "stale", reason: "pin_changed", run: skillRun() }).reason).toBe("pin_changed");
  });

  it("parses the live skill frame and refuses a malformed one", () => {
    expect(parseNyxAgentLiveEvent(JSON.stringify({
      type: "skill", conversation_id: conversation.id, kind: "run", id: "run-1", revision: 4,
    }))).toEqual({ type: "skill", conversation_id: conversation.id, kind: "run", id: "run-1", revision: 4 });
    expect(parseNyxAgentLiveEvent(JSON.stringify({ type: "skill", conversation_id: conversation.id }))).toBeUndefined();
  });
});
