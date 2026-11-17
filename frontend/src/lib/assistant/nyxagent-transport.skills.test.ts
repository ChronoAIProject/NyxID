import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { NyxAgentTransport } from "./nyxagent-transport";
import { transitionAssistantIdentity } from "./identity";
import { skillCard, skillRun } from "./__fixtures__/skill-records";
import type { NyxAgentHistory } from "@/schemas/assistant-nyxagent";

const id = `nyxa-${"3".repeat(32)}`;
const at = (second: number) => `2026-11-16T10:00:${String(second).padStart(2, "0")}Z`;

function message(seq: number, turn: string, role: "user" | "assistant" | "event", text: string, extra = {}) {
  return {
    id: `m${String(seq)}`, seq, turn_id: turn, role, text, status: "completed", error_code: null,
    created_at: at(seq), activities: [], attachments: [], ...extra,
  };
}

function page(extra: Record<string, unknown> = {}) {
  return {
    cma_operations: [],
    conversation: {
      id, title: "Research", model: "nyxagent/chat", role: "orchestrator", agent: null,
      pending_events: 0, channel: null, created_at: at(0), last_message_at: at(4),
      message_count: 4, pending_acknowledgements: 0, active_turn: null, context_reset_at: null,
    },
    messages: [
      message(1, "turn", "user", "Research this"),
      message(2, "turn", "assistant", "This fits a skill."),
      message(3, "turn-2", "event", "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):\n- Started a suggested skill from its card.", {
        skill_actions: [{ kind: "started", card_id: "card-1", run_id: "run-1" }],
      }),
      message(4, "turn-2", "assistant", "Working on it."),
    ],
    acknowledgements: [],
    approvals: [],
    waiting: [],
    before_seq: null,
    ...extra,
  };
}

const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });

let transport: NyxAgentTransport;
let served: unknown;
let requests: { endpoint: string; body: unknown }[];

beforeEach(() => {
  transitionAssistantIdentity(null);
  transitionAssistantIdentity("owner");
  transport = new NyxAgentTransport();
  requests = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    requests.push({ endpoint, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return json(served);
  };
});

afterEach(() => {
  globalThis.__nyxidAssistantHttpMock = undefined;
  transitionAssistantIdentity(null);
});

const ids = () => transport.session(id).messages.map((row) => row.id);

describe("NyxAgent transport skill rows", () => {
  it("puts a proposal under its proposing reply and a run under its starting reply", async () => {
    served = page({
      skill_cards: [
        skillCard({ id: "alt", role: "alternative", position: 1 }),
        skillCard({ status: "started", run_id: "run-1", actions: { start: false, dismiss: false, refresh: false } }),
      ],
      skill_runs: [skillRun({ started_turn_id: "turn-2" })],
    });
    await transport.history(id);
    expect(ids()).toEqual(["m1", "m2", "nyxagent-skill-cards:proposal-1", "m3", "m4", "nyxagent-skill-run:run-1"]);
    const proposal = transport.session(id).messages[2];
    // The main card leads, then alternatives by position.
    expect(proposal?.skillCards?.map((card) => card.id)).toEqual(["card-1", "alt"]);
    expect(transport.session(id).messages[5]?.skillRun?.id).toBe("run-1");
  });

  it("still shows open cards and runs whose turn is not loaded, and hides closed ones", async () => {
    served = page({
      skill_cards: [
        skillCard({ id: "open", proposal_id: "p-open", turn_id: "unloaded" }),
        skillCard({ id: "gone", proposal_id: "p-gone", turn_id: "unloaded", status: "dismissed" }),
      ],
      skill_runs: [
        skillRun({ id: "open-run", started_turn_id: "unloaded", state: "paused" }),
        skillRun({ id: "ended", started_turn_id: "unloaded", state: "done" }),
      ],
    });
    await transport.history(id);
    expect(ids()).toEqual(["m1", "m2", "m3", "m4", "nyxagent-skill-cards:p-open", "nyxagent-skill-run:open-run"]);
  });

  it("names skill actions from the card or run record, and without one says a suggested skill", async () => {
    served = page({ skill_runs: [skillRun({ started_turn_id: "turn-2" })] });
    await transport.history(id);
    const event = transport.session(id).messages.find((row) => row.id === "m3");
    expect(event?.skillActions).toEqual([{ kind: "started", name: "research-to-github-issue" }]);
    served = page();
    const other = new NyxAgentTransport();
    await other.history(id);
    expect(other.session(id).messages.find((row) => row.id === "m3")?.skillActions).toEqual([{ kind: "started" }]);
  });

  it("keeps the highest revision across polls and route responses", async () => {
    served = page({ skill_runs: [skillRun({ started_turn_id: "turn-2", revision: 3 })] });
    await transport.history(id);
    served = { outcome: "stopped", run: skillRun({ started_turn_id: "turn-2", revision: 5, state: "cancelled" }) };
    await transport.skillRunAction(id, "run-1", "stop");
    expect(transport.getHistory(id)?.skill_runs?.[0]?.revision).toBe(5);
    // A poll that started before the Stop answered never brings back the older state.
    served = page({ skill_runs: [skillRun({ started_turn_id: "turn-2", revision: 4, state: "running" })] });
    await transport.history(id);
    expect(transport.getHistory(id)?.skill_runs?.[0]).toMatchObject({ revision: 5, state: "cancelled" });
    served = page({ skill_runs: [skillRun({ started_turn_id: "turn-2", revision: 6, state: "paused" })] });
    await transport.history(id);
    expect(transport.getHistory(id)?.skill_runs?.[0]).toMatchObject({ revision: 6, state: "paused" });
    // An older route response is ignored too.
    transport.applySkill(id, { run: skillRun({ started_turn_id: "turn-2", revision: 2, state: "failed" }) });
    expect(transport.getHistory(id)?.skill_runs?.[0]?.revision).toBe(6);
  });

  it("sends one idempotency key and the pressed revision with card actions and none with Not now or Stop", async () => {
    served = page({ skill_cards: [skillCard()] });
    await transport.history(id);
    served = { outcome: "queued", card: skillCard({ status: "starting", revision: 2 }) };
    await transport.skillCardAction(id, "card-1", "start", { key: "11111111-1111-4111-8111-111111111111", revision: 1 });
    served = { outcome: "dismissed", card: skillCard({ status: "dismissed", revision: 3 }) };
    await transport.skillCardAction(id, "card-1", "dismiss");
    served = { outcome: "stopped", run: skillRun({ revision: 9 }) };
    await transport.skillRunAction(id, "run-1", "stop");
    expect(requests.slice(1)).toEqual([
      { endpoint: `/assistant/nyxagent/conversations/${id}/skill-cards/card-1/start`, body: { idempotency_key: "11111111-1111-4111-8111-111111111111", revision: 1 } },
      { endpoint: `/assistant/nyxagent/conversations/${id}/skill-cards/card-1/dismiss`, body: undefined },
      { endpoint: `/assistant/nyxagent/conversations/${id}/skill-runs/run-1/stop`, body: undefined },
    ]);
    expect(transport.getHistory(id)?.skill_cards?.[0]?.status).toBe("dismissed");
  });

  it("updates a card from an older page when the latest page carries its later change", async () => {
    const [m1, m2, m3, m4] = page().messages;
    const open = skillCard({ turn_id: "turn" });
    served = page({ messages: [m3, m4], before_seq: 3, skill_cards: [open] });
    await transport.history(id);
    served = page({ messages: [m1, m2], skill_cards: [open] });
    await transport.history(id, 3);
    const before = transport.session(id).messages.find((row) => row.id === "nyxagent-skill-cards:proposal-1");
    expect(before?.skillCards?.[0]).toMatchObject({ status: "open", actions: { start: true } });
    // Replaced on a later turn: only the latest page carries it now.
    served = page({
      messages: [m3, m4],
      before_seq: 3,
      skill_cards: [
        skillCard({ turn_id: "turn", status: "replaced", revision: 2, actions: { start: false, dismiss: false, refresh: false } }),
        skillCard({ id: "card-2", proposal_id: "proposal-2", turn_id: "turn-2" }),
      ],
    });
    await transport.history(id);
    const rows = transport.session(id).messages;
    expect(rows.map((row) => row.id)).toEqual([
      "m1", "m2", "nyxagent-skill-cards:proposal-1", "m3", "m4", "nyxagent-skill-cards:proposal-2",
    ]);
    expect(rows[2]?.skillCards?.[0]).toMatchObject({
      status: "replaced",
      actions: { start: false, dismiss: false, refresh: false },
    });
  });

  it("reuses unchanged skill rows across sessions", async () => {
    served = page({ skill_cards: [skillCard()], skill_runs: [skillRun({ started_turn_id: "turn-2" })] });
    await transport.history(id);
    const first = transport.session(id).messages;
    await transport.history(id);
    const second = transport.session(id).messages;
    for (const rowId of ["nyxagent-skill-cards:proposal-1", "nyxagent-skill-run:run-1", "m3"]) {
      expect(second.find((row) => row.id === rowId)).toBe(first.find((row) => row.id === rowId));
    }
  });

  it("renders a history without skill activity exactly as before", async () => {
    const plain = page();
    for (const row of plain.messages as Record<string, unknown>[]) delete row.skill_actions;
    served = plain;
    await transport.history(id);
    const messages = transport.session(id).messages;
    expect(messages.map((row) => row.id)).toEqual(["m1", "m2", "m3", "m4"]);
    for (const row of messages) {
      expect(row).not.toHaveProperty("skillActions");
      expect(row).not.toHaveProperty("skillCards");
      expect(row).not.toHaveProperty("skillRun");
    }
    const history = transport.getHistory(id) as NyxAgentHistory;
    expect(history.skill_cards).toEqual([]);
    expect(history.skill_runs).toEqual([]);
  });
});
