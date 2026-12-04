import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../../lib/api/ApiError";
import { translate } from "../../i18n/translate";
import simplified from "../../i18n/locales/zh-CN";
import traditional from "../../i18n/locales/zh-TW";
import { historySchema, messageSchema, type AssistantHistory } from "./assistantTypes";
import {
  skillCardActionResponseSchema,
  skillCardSchema,
  skillRunActionResponseSchema,
  skillRunSchema,
} from "./assistantSkillTypes";
import { mergeAssistantHistory } from "./assistantState";
import { applySkillRecords, mergeByRevision, newerRecord } from "./assistantSkillRevisions";
import { placeSkillRows, skillActionLines } from "./assistantSkillPlacement";
import { SkillPressKeys, skillActionErrorText, skillAnswerText } from "./assistantSkillActions";
import {
  cardOutcomeText,
  formatElapsed,
  runStaleText,
  skillActionText,
  stepOutcomeText,
  waitText,
} from "./assistantSkillCopy";
import { currentStepIndex, runAnnouncement, runLabels } from "./assistantSkillRunModel";
import { skillCard, skillRun } from "./assistantSkillTestRecords";

const en = (phrase: string, values?: Record<string, string | number>) => translate("en", phrase, values);
const id = `nyxa-${"1".repeat(32)}`;
const conversation = {
  id, title: "Research", model: "nyxagent/chat", created_at: "2026-11-16T10:00:00Z",
  last_message_at: "2026-11-16T10:00:00Z", message_count: 2, pending_acknowledgements: 0,
  active_turn: null, context_reset_at: null,
};
const message = (seq: number, turn: string, role: string, fields: Record<string, unknown> = {}) => ({
  id: `m${seq}`, seq, turn_id: turn, role, text: "x", status: "completed", error_code: null,
  created_at: `2026-11-16T10:00:0${seq}Z`, ...fields,
});
const page = (fields: Record<string, unknown> = {}) =>
  historySchema.parse({ conversation, messages: [message(1, "turn", "user"), message(2, "turn", "assistant")], before_seq: null, ...fields }) as AssistantHistory;

test("cards and runs tolerate unknown states, wait kinds and codes from a newer server", () => {
  const card = skillCardSchema.parse({ ...skillCard(), status: "archived", start_mode: "later", outcome: "new_code", start_blocked: "new_block" });
  assert.equal(card.status, "unknown");
  assert.equal(card.start_mode, "unknown");
  assert.equal(card.outcome, "new_code");
  assert.equal(card.start_blocked, "new_block");
  const run = skillRunSchema.parse({
    ...skillRun({ stale: "new_stale" }), state: "hibernating",
    steps: [{ id: "s", title: "T", state: "teleporting", outcome: { code: "new", reason: "why" }, wait: { kind: "telepathy", id: "w" } }],
  });
  assert.equal(run.state, "unknown");
  assert.deepEqual([run.steps[0]!.state, run.steps[0]!.wait?.kind, run.steps[0]!.outcome?.code], ["unknown", "unknown", "new"]);
});

test("history isolates a malformed card or run, and older histories stay exactly as before", () => {
  const history = page({ skill_cards: [skillCard(), { id: "broken" }], skill_runs: [skillRun(), { id: 7 }] });
  assert.deepEqual(history.skill_cards?.map((row) => row.id), ["card-1"]);
  assert.deepEqual(history.skill_runs?.map((row) => row.id), ["run-1"]);
  assert.equal(history.unsupported_history_items, 2);
  const plain = page();
  assert.equal("skill_cards" in plain, false);
  assert.equal("skill_runs" in plain, false);
  assert.equal("skill_actions" in plain.messages[0]!, false);
  const merged = mergeAssistantHistory(plain, page());
  assert.equal("skill_cards" in merged, false);
});

test("a message keeps the skill actions that parse", () => {
  const parsed = messageSchema.parse(message(3, "t", "event", {
    skill_actions: [{ kind: "started", card_id: "c", run_id: "r" }, { kind: "teleported", card_id: "d" }, { card_id: 1 }],
  }));
  assert.deepEqual(parsed.skill_actions, [
    { kind: "started", card_id: "c", run_id: "r" },
    { kind: "unknown", card_id: "d" },
  ]);
});

test("the six route answers parse, including queue_full and stale", () => {
  for (const outcome of ["queued", "dismissed", "attaching", "already_started", "already_queued", "stale", "run_open", "queue_full"])
    assert.equal(skillCardActionResponseSchema.parse({ outcome, card: skillCard() }).outcome, outcome);
  for (const outcome of ["stopped", "already_ended", "queued", "already_queued", "run_open", "queue_full"])
    assert.equal(skillRunActionResponseSchema.parse({ outcome, run: skillRun() }).run.id, "run-1");
  assert.equal(skillRunActionResponseSchema.parse({ outcome: "stale", reason: "pin_changed", run: skillRun() }).reason, "pin_changed");
});

test("an action answer only ever lands in the conversation it was pressed in", () => {
  const shown = page({ skill_cards: [skillCard()] });
  const late = { card: skillCard({ status: "starting", revision: 2 }) };
  // The owner pressed Start in another conversation and switched here.
  assert.equal(applySkillRecords(shown, late, `nyxa-${"9".repeat(32)}`), shown);
  // Pressed here, it applies by the revision rule.
  const here = applySkillRecords(shown, late, shown.conversation.id)!;
  assert.equal(here.skill_cards![0]!.status, "starting");
});

test("the revision rule: a slow poll never rewinds a card or run", () => {
  const current = skillRun({ revision: 5, state: "waiting" });
  assert.equal(newerRecord(current, skillRun({ revision: 4 })), current);
  assert.equal(newerRecord(current, skillRun({ revision: 5, state: "waiting" })), current);
  const derived = skillRun({ revision: 5, state: "waiting", stale: "pin_changed" });
  assert.equal(newerRecord(current, derived), derived);
  const kept = skillRun({ id: "older-page", revision: 3 });
  assert.deepEqual(
    mergeByRevision([kept, current], [skillRun({ revision: 4 }), skillRun({ id: "new", revision: 1 })]).map((row) => `${row.id}:${row.revision}`),
    ["older-page:3", "run-1:5", "new:1"],
  );
  // Through history merges and an action answer.
  let history = page({ skill_runs: [skillRun({ revision: 3 })] });
  history = applySkillRecords(history, { run: skillRun({ revision: 5, state: "cancelled" }) })!;
  history = mergeAssistantHistory(history, page({ skill_runs: [skillRun({ revision: 4, state: "running" })] }));
  assert.deepEqual([history.skill_runs![0]!.revision, history.skill_runs![0]!.state], [5, "cancelled"]);
  history = mergeAssistantHistory(history, page({ skill_runs: [skillRun({ revision: 6, state: "paused" })] }));
  assert.equal(history.skill_runs![0]!.state, "paused");
  // A card from an older page takes the latest page's later change.
  history = page({ skill_cards: [skillCard()] });
  history = mergeAssistantHistory(history, page({ skill_cards: [skillCard({ status: "replaced", revision: 2, actions: { start: false, dismiss: false, refresh: false } })] }));
  assert.deepEqual(history.skill_cards![0]!.actions, { start: false, dismiss: false, refresh: false });
});

test("proposals render under their proposing reply, runs under their starting reply, and open ones from unloaded turns at the end", () => {
  const history = page({
    messages: [message(1, "turn", "user"), message(2, "turn", "assistant"), message(3, "turn-2", "event"), message(4, "turn-2", "assistant")],
    skill_cards: [
      skillCard({ id: "alt", role: "alternative", position: 1 }),
      skillCard(),
      skillCard({ id: "far", proposal_id: "p-far", turn_id: "unloaded" }),
      skillCard({ id: "gone", proposal_id: "p-gone", turn_id: "unloaded", status: "dismissed" }),
    ],
    skill_runs: [
      skillRun({ started_turn_id: "turn-2" }),
      skillRun({ id: "far-run", started_turn_id: "unloaded", state: "paused" }),
      skillRun({ id: "ended", started_turn_id: "unloaded", state: "done" }),
    ],
  });
  const placed = placeSkillRows(history, history.messages);
  assert.deepEqual(placed.byReply.get("m2")?.proposals.map((group) => group.map((card) => card.id)), [["card-1", "alt"]]);
  assert.deepEqual(placed.byReply.get("m4")?.runs.map((run) => run.id), ["run-1"]);
  assert.deepEqual(placed.tail.proposals.map((group) => group[0]!.id), ["far"]);
  assert.deepEqual(placed.tail.runs.map((run) => run.id), ["far-run"]);
});

test("skill action lines are named from the card or run record", () => {
  const history = page({ skill_runs: [skillRun()] });
  const event = messageSchema.parse(message(3, "t", "event", { skill_actions: [{ kind: "started", card_id: "card-1", run_id: "run-1" }, { kind: "refresh_requested", card_id: "elsewhere" }] }));
  const lines = skillActionLines(history, event);
  assert.deepEqual(lines, [{ kind: "started", name: "research-to-github-issue" }, { kind: "refresh_requested" }]);
  assert.deepEqual(lines.map((line) => skillActionText(en, line)), ["You started research-to-github-issue.", "You asked for an updated skill suggestion."]);
  assert.equal(skillActionText((p, v) => translate("zh-CN", p, v), lines[0]!), "你启动了 research-to-github-issue。");
});

test("one key per press, reused only after a network failure", () => {
  let n = 0;
  const keys = new SkillPressKeys(() => `key-${++n}`);
  const network = new ApiError({ errorKey: "network_error", errorCode: -1, statusCode: 0, message: "offline" });
  const refused = new ApiError({ errorKey: "conflict", errorCode: 1004, statusCode: 409, message: "closed" });
  assert.deepEqual(keys.claim("start:c", 1), { key: "key-1", revision: 1 });
  keys.settle("start:c", network);
  assert.deepEqual(keys.claim("start:c", 19), { key: "key-1", revision: 1 });
  keys.settle("start:c");
  assert.deepEqual(keys.claim("start:c", 19), { key: "key-2", revision: 19 });
  keys.settle("start:c", refused);
  assert.deepEqual(keys.claim("start:c", 19), { key: "key-3", revision: 19 });
  assert.deepEqual(keys.claim("resume:r", 8), { key: "key-4", revision: 8 });
});

test("action failures and answers are translated, never read from the server's message", () => {
  const error = (statusCode: number, errorKey: string, message = "anything") =>
    new ApiError({ errorKey, errorCode: 0, statusCode, message });
  assert.equal(skillActionErrorText(en, error(0, "network_error"), "card"), "Couldn't reach NyxID. Try again.");
  assert.equal(skillActionErrorText(en, error(403, "forbidden"), "card"), "Skill cards are not available for your account in this conversation.");
  assert.equal(skillActionErrorText(en, error(503, "security_readiness_unavailable"), "run"), "NyxID is finishing an update. Try again in a minute.");
  assert.equal(skillActionErrorText(en, error(409, "conflict", "too much queued work"), "card"), "This skill card is closed.");
  assert.equal(skillActionErrorText(en, error(409, "conflict"), "run"), "This skill run changed. Check its latest state.");
  assert.equal(skillActionErrorText(en, new Error("boom"), "run"), "Couldn't update the skill. Try again.");
  assert.equal(skillAnswerText(en, "card", "queue_full"), "This chat has too much queued work right now. Try again once the agent has caught up.");
  assert.equal(skillAnswerText(en, "run", "queue_full"), "This chat has too much queued work right now. Try again once the agent has caught up.");
  assert.equal(skillAnswerText(en, "card", "run_open"), "Another skill run is already open in this chat.");
  assert.equal(skillAnswerText(en, "card", "changed"), "This changed. Check the latest state and try again.");
  assert.equal(skillAnswerText(en, "run", "changed"), "This changed. Check the latest state and try again.");
  assert.equal(skillAnswerText(en, "run", "stale", "pin_disabled"), "This skill is turned off for the agent.");
  // A card that answers stale explains itself; no run wording under it.
  assert.equal(skillAnswerText(en, "card", "stale"), undefined);
  assert.equal(skillAnswerText(en, "card", "queued"), undefined);
});

test("every outcome, stale and wait code has words, and unknown ones a neutral sentence", () => {
  assert.equal(cardOutcomeText(en, "attach_declined"), "Adding the skill was declined.");
  assert.equal(cardOutcomeText(en, "from_the_future"), "This suggestion can no longer start.");
  assert.equal(cardOutcomeText(en, null), undefined);
  assert.equal(runStaleText(en, "agent_unavailable"), "This agent is no longer available.");
  assert.equal(runStaleText(en, "from_the_future"), "This run can no longer continue as it was.");
  assert.equal(stepOutcomeText(en, { code: "expired", reason: "approval_wait_timed_out" }), "What this step needed expired. The approval was still pending when the turn ended.");
  assert.equal(stepOutcomeText(en, { code: "from_the_future" }), "This step ended.");
  assert.equal(waitText(en, "connect_link"), "Waiting for you to finish the connection link.");
  assert.equal(waitText(en, "telepathy"), "Waiting for you.");
  assert.equal(formatElapsed(65_000), "1:05");
  assert.equal(formatElapsed(3_725_000), "1:02:05");
});

test("run labels and the announcement follow the step, never its detail", () => {
  const run = skillRun();
  assert.equal(currentStepIndex(run), 1);
  assert.deepEqual(runLabels(en, run), { heading: "Running skill", label: "Step 2 of 3" });
  const spoken = runAnnouncement(en, run);
  assert.equal(spoken, "research-to-github-issue: Step 2 of 3, Research it. Running.");
  const detail = skillRun({ steps: run.steps.map((step) => step.id === "step-2" ? { ...step, detail: "Reading 4 of 5" } : step) });
  assert.equal(runAnnouncement(en, detail), spoken);
  assert.deepEqual(runLabels(en, skillRun({ state: "cancelled", steps: run.steps.map((step) => step.id === "step-2" ? { ...step, state: "cancelled" } : step) })), { heading: "Stopped", label: "Stopped at step 2 of 3" });
  assert.deepEqual(runLabels(en, skillRun({ state: "failed", steps: run.steps.map((step) => step.id === "step-2" ? { ...step, state: "failed" } : step) })), { heading: "Failed", label: "Step 2 of 3 failed" });
  assert.deepEqual(runLabels(en, skillRun({ state: "done", steps: run.steps.map((step) => ({ ...step, state: "done" })) })), { heading: "Done", label: "Finished · 3 steps" });
  assert.equal(runAnnouncement(en, skillRun({ state: "done", steps: run.steps.map((step) => ({ ...step, state: "done" })) })), "research-to-github-issue: Finished · 3 steps.");
});

const SKILL_PHRASES: readonly string[] = [
  "The start was stopped.",
  "The start was interrupted before it began.",
  "Skill cards are not available here right now.",
  "This agent is no longer available.",
  "The turn that was starting this skill failed.",
  "The turn that was starting this skill was interrupted.",
  "The agent now uses another version of this skill.",
  "This skill is no longer attached to the agent.",
  "This skill is turned off for the agent.",
  "This skill's package could not be read.",
  "You no longer have access to this skill.",
  "This skill's steps changed since it was suggested.",
  "Adding the skill was declined.",
  "The request to add the skill expired.",
  "The agent did not ask to add the skill.",
  "The agent asked to add a different set of skills.",
  "Adding the skill failed.",
  "Another skill run is already open in this chat.",
  "This suggestion can no longer start.",
  "This run can no longer continue as it was.",
  "You declined what this step needed.",
  "What this step needed expired.",
  "The agent's turn failed during this step.",
  "The agent's turn was interrupted during this step.",
  "Stopped.",
  "The agent reported that this step failed.",
  "This step ended.",
  "{{outcome}} The approval was still pending when the turn ended.",
  "Waiting for you to decide the action card.",
  "Waiting for your approval.",
  "Waiting for you to finish the connection link.",
  "Waiting for your answer.",
  "Waiting for you.",
  "Running",
  "Needs you",
  "Paused",
  "Done",
  "Skipped",
  "Failed",
  "Cancelled",
  "Not started",
  "You started {{name}}.",
  "You started a suggested skill.",
  "You chose Add & start for {{name}}.",
  "You chose Add & start for a suggested skill.",
  "You asked for an updated suggestion for {{name}}.",
  "You asked for an updated skill suggestion.",
  "You resumed {{name}}.",
  "You resumed a skill run.",
  "You retried {{name}}.",
  "You retried a skill run.",
  "You acted on a skill.",
  "Couldn't reach NyxID. Try again.",
  "Skill cards are not available for your account in this conversation.",
  "NyxID is finishing an update. Try again in a minute.",
  "This skill card is closed.",
  "This skill run changed. Check its latest state.",
  "Couldn't update the skill. Try again.",
  "This chat has too much queued work right now. Try again once the agent has caught up.",
  "Finish or stop the current skill first.",
  "Started. Progress continues below.",
  "Starting. It begins as soon as the agent is free.",
  "Adding the skill to the agent. Decide its action card in this chat to start.",
  "Dismissed.",
  "Replaced by a newer suggestion.",
  "This suggestion is out of date.",
  "You asked the agent for an updated suggestion.",
  "Not now",
  "Refresh",
  "Add & start",
  "Start",
  "This suggestion can't be used in this version of NyxID.",
  "{{name}} skill",
  "Hide what it does",
  "Show what it does",
  "Steps",
  "Uses {{name}}",
  "Asks you",
  "Needs: {{value}}",
  "Produces: {{value}}",
  "Running skill",
  "Waiting for you",
  "Stopped",
  "Skill run",
  "Finished · {{count}} steps",
  "Step {{current}} of {{total}} failed",
  "Stopped at step {{current}} of {{total}}",
  "Step {{current}} of {{total}}",
  "{{count}} steps",
  "{{name}}: {{label}}, {{title}}. {{state}}.",
  "{{name}}: {{label}}.",
  "Queued. It continues as soon as the agent is free.",
  "{{name}} run",
  "Steps done",
  "Show the action card",
  "Show the approval",
  "Stop",
  "Resume",
  "Retry",
  "Another option",
  "Suggested skill",
  "Suggested skills",
  "Other options"
];

test("every skill phrase is in both Chinese catalogs, with the same placeholders", () => {
  const placeholders = (text: string) => text.match(/\{\{\w+\}\}/g)?.sort() ?? [];
  for (const phrase of SKILL_PHRASES) {
    for (const catalog of [simplified, traditional] as Record<string, string>[]) {
      const translated = catalog[phrase];
      assert.ok(translated, phrase);
      assert.deepEqual(placeholders(translated), placeholders(phrase), phrase);
    }
  }
});
