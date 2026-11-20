import type { NyxAgentAcknowledgement, NyxAgentHistory } from "@/schemas/assistant-nyxagent";
import type { SkillAction, SkillCard, SkillRun } from "@/schemas/assistant-skill-runs";
import restaurantOutline from "./__fixtures__/restaurant-front-desk-outline.json";

/**
 * Dev fixture only (`?mock=1`): skill cards and runs (#2331) as the server
 * keeps them, driven by a few owner messages in a NyxBot thread. Every
 * visible change raises the record's revision, and the live stream reports
 * it, like the server's change stream.
 *
 * - "Suggest a skill": a card with one alternative; Start runs it to done.
 * - "Suggest a skill that asks first": step 3 waits on an action card.
 * - "Suggest a slow skill": slow steps, to try Stop and then Resume.
 * - "Suggest an outdated skill": a stale card with Refresh.
 * - "Suggest a new skill": Add & start with its attach confirmation.
 * - "Use the Restaurant front desk template": rehearse the front desk with sample owner replies.
 */
export const SKILL_FIXTURE_PROMPTS = {
  restaurantFrontDesk: "Use the Restaurant front desk template",
  plain: "Suggest a skill",
  asks: "Suggest a skill that asks first",
  slow: "Suggest a slow skill",
  stale: "Suggest an outdated skill",
  attach: "Suggest a new skill",
} as const;

const EVENT_HEADER =
  "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):";

type Scenario = "plain" | "asks" | "slow";

interface RunPlan {
  scenario: Scenario;
  /** Details already shown on the current step. */
  detail: number;
  nextAt: number;
  /** The step's action card has been allowed and used. */
  approved: boolean;
}

/** A human action waiting for the thread to be free. */
interface QueuedAction {
  kind: SkillAction["kind"];
  cardId: string;
  runId?: string;
  at: number;
}

export interface SkillRowState {
  cards: SkillCard[];
  runs: SkillRun[];
  plans: Record<string, RunPlan>;
  queue: QueuedAction[];
  /** The attach confirmation card of an Add & start, by card. */
  attachAcks: Record<string, string>;
  /** How a started card's run is scripted, by card. */
  cardPlans: Record<string, Scenario>;
}

/** The parts of a fixture thread this module reads and writes. */
export interface SkillFixtureRow {
  history: NyxAgentHistory;
  skill?: SkillRowState;
  settleAt?: number;
}

export interface SkillFixtureHost {
  /** Start an event turn now with `text`; returns its turn ID. */
  startEventTurn(row: SkillFixtureRow, text: string): string;
  /** Settle the thread's live turn now with `reply`. */
  settleTurn(row: SkillFixtureRow, reply: string): void;
  /** End the thread's live turn as stopped. */
  stopTurn(row: SkillFixtureRow): void;
  save(): void;
}

const pin = (skill_id: string, name: string) => ({ skill_id, name, version: "1.0" });
// Local fixture ID. Live proposals resolve the published Ornn GUID and package hash.
const RESTAURANT_FRONT_DESK = {
  ...pin("6f4c1d3e-5555-4222-8333-944455556666", "restaurant-front-desk"),
  sha256: "b0f283e99a029d1631d807b916f896f000bc8b4039be5233afdb2ce8a3ffae88",
  dependencies: [],
};
const RESEARCH = {
  skill_id: "6f4c1d3e-1111-4222-8333-944455556666",
  name: "research-to-github-issue",
  version: "1.0",
  sha256: "a".repeat(64),
  dependencies: [],
};
const RESEARCH_NEXT = { ...RESEARCH, version: "1.1", sha256: "b".repeat(64) };
const FIRECRAWL = {
  skill_id: "6f4c1d3e-2222-4222-8333-944455556666",
  name: "firecrawl-research",
  version: "1.0",
  sha256: "c".repeat(64),
  dependencies: [pin("6f4c1d3e-3333-4222-8333-944455556666", "firecrawl-via-nyxid")],
};

const RESEARCH_OUTLINE: SkillCard["outline"] = {
  overview:
    "Give me a topic and a repository; you get one GitHub issue that sums up what I found, with sources.\n\nIt is not for repositories you cannot write to.",
  steps: [
    { id: "step-1", title: "Agree the question", text: "I restate the topic and the repository, and you confirm.", asks_you: true },
    { id: "step-2", title: "Research it", text: "I read the most relevant pages and keep their links.", asks_you: false },
    {
      id: "step-3",
      title: "Open the issue",
      text: "I create it in your repository and send you the link.",
      uses: pin("6f4c1d3e-4444-4222-8333-944455556666", "github-issues"),
      asks_you: false,
    },
  ],
  needs: "a GitHub connection.",
  produces: "one GitHub issue link.",
};
const FIRECRAWL_OUTLINE: SkillCard["outline"] = {
  overview: "I crawl a site with Firecrawl and summarise the pages you care about.",
  steps: [
    { id: "step-1", title: "Pick the pages", text: "You name the site and what to look for.", asks_you: true },
    {
      id: "step-2",
      title: "Crawl them",
      text: "Firecrawl fetches the pages.",
      uses: pin("6f4c1d3e-3333-4222-8333-944455556666", "firecrawl-via-nyxid"),
      asks_you: false,
    },
    { id: "step-3", title: "Summarise", text: "I send a short summary with links.", asks_you: false },
  ],
  needs: "a Firecrawl connection.",
  produces: "a short summary with links.",
};

/** Per skill: live details per step, each step's final line, and the closing reply. */
const SCRIPTS: Record<string, { steps: readonly { live: readonly string[]; final: string }[]; done: string }> = {
  [RESTAURANT_FRONT_DESK.name]: {
    steps: [
      { live: ["Reading the sample owner’s answers"], final: "Menu and seating rules filled in" },
      { live: ["Drafting the greeting and booking read-back"], final: "Bilingual specialist role drafted" },
      { live: ["Trying a table for two", "Trying a sold-out dish"], final: "Both practice calls completed" },
      { live: ["Collecting the role and facts sheet"], final: "Template and practice results ready" },
    ],
    done: "The practice booking returned DEMO42 after the caller agreed. The second caller declined an alternative to a sold-out dish, so the order stayed empty. The sample front desk is ready for owner review.",
  },
  [RESEARCH.name]: {
    steps: [
      { live: ["Restating the topic", "Confirming the repository"], final: "Topic and repository agreed" },
      { live: ["Reading 1 of 5 pages", "Reading 3 of 5 pages", "Reading 5 of 5 pages"], final: "5 sources kept" },
      { live: ["Drafting the issue", "Creating the issue"], final: "Opened issue #42" },
    ],
    done: "Done: I opened issue #42 with five sources.",
  },
  [FIRECRAWL.name]: {
    steps: [
      { live: ["Reading your request"], final: "Site and topic agreed" },
      { live: ["Crawling 4 of 12 pages", "Crawling 12 of 12 pages"], final: "12 pages crawled" },
      { live: ["Writing the summary"], final: "Summary sent" },
    ],
    done: "Done: here is the summary of the 12 pages.",
  },
};
const PACE: Record<Scenario, number> = { plain: 1200, asks: 1200, slow: 3500 };
const NEUTRAL: Record<SkillAction["kind"], string> = {
  started: "Started a suggested skill from its card.",
  attach_requested: "Add & start: adding a suggested skill to this agent, then starting it.",
  refresh_requested: "Asked for a refreshed skill suggestion.",
  resumed: "Resumed a skill run.",
  retried: "Retried a skill run.",
  unknown: "Started a suggested skill from its card.",
};

const now = () => new Date().toISOString();

function state(row: SkillFixtureRow): SkillRowState {
  row.skill ??= { cards: [], runs: [], plans: {}, queue: [], attachAcks: {}, cardPlans: {} };
  return row.skill;
}

function cardActions(card: SkillCard): SkillCard["actions"] {
  const open = card.status === "open";
  return {
    start: open && Boolean(card.start_mode),
    dismiss: open || card.status === "stale",
    refresh: card.status === "stale" && !card.refresh_pending,
  };
}

/** Why an open card cannot start while its thread is busy (the server's `start_blocked`). */
function startBlocked(skill: SkillRowState, card: SkillCard): string | null {
  if (card.status !== "open" || !card.start_mode) return null;
  if (skill.runs.some((run) => ["running", "waiting", "paused"].includes(run.state) || run.resume_pending)) {
    return "run_open";
  }
  if (skill.cards.some((other) => other.id !== card.id && (other.status === "starting" || other.status === "attaching"))) {
    return "start_in_progress";
  }
  return null;
}

/** A card as the server answers it: Start withheld while the thread is busy. */
function present(skill: SkillRowState, card: SkillCard): SkillCard {
  const blocked = startBlocked(skill, card);
  return {
    ...card,
    start_blocked: blocked,
    actions: { ...card.actions, start: card.actions.start && !blocked },
  };
}

function runActions(run: SkillRun): SkillRun["actions"] {
  const free = !run.resume_pending;
  return {
    stop: ["running", "waiting", "paused"].includes(run.state) || run.resume_pending,
    resume: free && (run.state === "paused" || run.state === "cancelled"),
    retry: free && run.state === "failed",
  };
}

function bumpCard(card: SkillCard, fields: Partial<SkillCard>) {
  Object.assign(card, fields);
  card.revision += 1;
  card.updated_at = now();
  card.actions = cardActions(card);
}

function bumpRun(run: SkillRun) {
  // Like the server: a step shows when it last became running only while it runs.
  for (const step of run.steps) if (step.state !== "running") step.running_since = null;
  const states = run.steps.map((step) => step.state);
  if (run.state !== "cancelled") {
    run.state = states.every((value) => value === "done" || value === "skipped")
      ? "done"
      : states.includes("failed")
        ? "failed"
        : states.includes("waiting")
          ? "waiting"
          : states.includes("running")
            ? "running"
            : "paused";
  }
  if (["done", "failed", "cancelled"].includes(run.state)) run.ended_at ??= now();
  else run.ended_at = null;
  run.revision += 1;
  run.updated_at = now();
  run.actions = runActions(run);
}

function newCard(
  turnId: string,
  proposal: string,
  skill: SkillCard["skill"],
  outline: SkillCard["outline"],
  fields: Partial<SkillCard>,
): SkillCard {
  const card: SkillCard = {
    id: crypto.randomUUID(),
    proposal_id: proposal,
    agent_id: "nyxbot",
    turn_id: turnId,
    role: "main",
    position: 0,
    skill,
    outline,
    reason: "",
    status: "open",
    start_mode: "start",
    outcome: null,
    run_id: null,
    refresh_pending: false,
    revision: 1,
    actions: { start: false, dismiss: false, refresh: false },
    created_at: now(),
    updated_at: now(),
    ...fields,
  };
  card.actions = cardActions(card);
  return card;
}

export class SkillFixtureScenarios {
  private readonly host: SkillFixtureHost;

  constructor(host: SkillFixtureHost) {
    this.host = host;
  }

  /** History's `skill_cards` and `skill_runs` (absent in threads without them). */
  history(row: SkillFixtureRow): Partial<Pick<NyxAgentHistory, "skill_cards" | "skill_runs">> {
    if (!row.skill) return {};
    const skill = row.skill;
    return { skill_cards: skill.cards.map((card) => present(skill, card)), skill_runs: skill.runs };
  }

  /** Revisions the live stream reports, keyed `{conversation}:{kind}:{id}`. */
  signatures(conversationId: string, row: SkillFixtureRow, into: Map<string, string>) {
    for (const card of row.skill?.cards ?? []) {
      into.set(`skill:${conversationId}:card:${card.id}`, String(card.revision));
    }
    for (const run of row.skill?.runs ?? []) {
      into.set(`skill:${conversationId}:run:${run.id}`, String(run.revision));
    }
  }

  /** NyxBot proposes a card in the live turn for one of the scripted prompts. */
  propose(row: SkillFixtureRow, text: string): string | undefined {
    const turnId = row.history.conversation.active_turn?.turn_id;
    if (!turnId) return undefined;
    const proposal = crypto.randomUUID();
    const cards = state(row).cards;
    switch (text) {
      case SKILL_FIXTURE_PROMPTS.restaurantFrontDesk:
        cards.push(newCard(turnId, proposal, RESTAURANT_FRONT_DESK, restaurantOutline, {
          reason: "You can rehearse your restaurant’s booking and takeaway workflow.",
        }));
        return "Press Start to try the Restaurant front desk template with sample owner replies and two practice calls.";
      case SKILL_FIXTURE_PROMPTS.plain:
      case SKILL_FIXTURE_PROMPTS.asks:
      case SKILL_FIXTURE_PROMPTS.slow: {
        const main = newCard(turnId, proposal, RESEARCH, RESEARCH_OUTLINE, {
          reason: "You asked for one issue that sums up the research, and this skill does exactly that.",
        });
        cards.push(main);
        state(row).cardPlans[main.id] =
          text === SKILL_FIXTURE_PROMPTS.asks ? "asks" : text === SKILL_FIXTURE_PROMPTS.slow ? "slow" : "plain";
        if (text === SKILL_FIXTURE_PROMPTS.plain) {
          cards.push(newCard(turnId, proposal, FIRECRAWL, FIRECRAWL_OUTLINE, {
            role: "alternative",
            position: 1,
            start_mode: "add_and_start",
            reason: "If the sources are on one site, a crawl is faster.",
          }));
        }
        return "This fits a skill. Start it from the card below, or tell me to go ahead.";
      }
      case SKILL_FIXTURE_PROMPTS.stale:
        cards.push(newCard(turnId, proposal, RESEARCH, RESEARCH_OUTLINE, {
          status: "stale",
          start_mode: null,
          outcome: "pin_changed",
          reason: "This is the skill you used last week.",
        }));
        return "I found the skill you used before, but its version changed since.";
      case SKILL_FIXTURE_PROMPTS.attach:
        cards.push(newCard(turnId, proposal, FIRECRAWL, FIRECRAWL_OUTLINE, {
          start_mode: "add_and_start",
          reason: "NyxBot does not have this skill yet; Add & start adds it first.",
        }));
        return "There is a skill for this. Add & start adds it to me and then runs it.";
      default:
        return undefined;
    }
  }

  /** `/skill-cards/{id}/{action}` and `/skill-runs/{id}/{action}`. */
  route(
    pathname: string,
    method: string,
    row: (id: string) => SkillFixtureRow | undefined,
  ): Response | undefined {
    const match = /\/conversations\/(nyxa-[a-f0-9]{32})\/skill-(cards|runs)\/([\w-]+)\/(start|dismiss|refresh|stop|resume|retry)$/.exec(pathname);
    if (!match || method !== "POST") return undefined;
    const [, conversationId, kind, id, action] = match as unknown as [string, string, string, string, string];
    const thread = row(conversationId);
    if (!thread?.skill) return notFound({ message: "Not found" });
    const skill = thread.skill;
    if (kind === "cards") {
      const card = skill.cards.find((candidate) => candidate.id === id);
      if (!card) return notFound({ message: "Skill card not found" });
      const outcome = this.cardAction(thread, card, action);
      if (typeof outcome !== "string") return outcome;
      this.host.save();
      return respond(200, {
        outcome,
        card: present(skill, card),
        run: card.run_id ? skill.runs.find((run) => run.id === card.run_id) : null,
      });
    }
    const run = skill.runs.find((candidate) => candidate.id === id);
    if (!run) return notFound({ message: "Skill run not found" });
    const outcome = this.runAction(thread, run, action);
    if (typeof outcome !== "string") return outcome;
    this.host.save();
    return respond(200, { outcome, run });
  }

  private cardAction(row: SkillFixtureRow, card: SkillCard, action: string): string | Response {
    const skill = state(row);
    if (action === "dismiss") {
      if (card.status !== "open" && card.status !== "stale") return "dismissed";
      bumpCard(card, { status: "dismissed" });
      return "dismissed";
    }
    if (action === "refresh") {
      if (card.status !== "stale") return conflict({ message: "This skill card is not stale" });
      if (card.refresh_pending) return "queued";
      bumpCard(card, { refresh_pending: true });
      skill.queue.push({ kind: "refresh_requested", cardId: card.id, at: Date.now() });
      return "queued";
    }
    if (card.status === "dismissed" || card.status === "replaced") {
      return conflict({ message: "This skill card is closed" });
    }
    if (card.status !== "open") return "already_started";
    if (skill.runs.some((run) => ["running", "waiting", "paused"].includes(run.state) || run.resume_pending)) {
      return "run_open";
    }
    const attach = card.start_mode === "add_and_start";
    bumpCard(card, { status: attach ? "attaching" : "starting" });
    skill.queue.push({ kind: attach ? "attach_requested" : "started", cardId: card.id, at: Date.now() });
    return attach ? "attaching" : "queued";
  }

  private runAction(row: SkillFixtureRow, run: SkillRun, action: string): string | Response {
    const skill = state(row);
    if (action === "stop") {
      if (!runActions(run).stop) return "already_ended";
      skill.queue = skill.queue.filter((queued) => queued.runId !== run.id);
      run.resume_pending = false;
      run.state = "cancelled";
      for (const step of run.steps) {
        if (["running", "waiting", "paused"].includes(step.state)) {
          step.state = "cancelled";
          step.outcome = { code: "stopped", reason: null };
          step.wait = null;
        }
      }
      bumpRun(run);
      if (row.history.conversation.active_turn) this.host.stopTurn(row);
      return "stopped";
    }
    if (run.resume_pending) return "already_queued";
    const allowed = action === "resume"
      ? run.state === "paused" || run.state === "cancelled"
      : run.state === "failed";
    if (!allowed) {
      return respond(409, {
        message: action === "resume" ? "Only a paused or stopped skill run can be resumed" : "Only a failed skill run can be retried",
      });
    }
    run.resume_pending = true;
    bumpRun(run);
    skill.queue.push({ kind: action === "resume" ? "resumed" : "retried", cardId: run.card_id, runId: run.id, at: Date.now() });
    return "queued";
  }

  /** The owner decided an action card; a skill step or attach that waits for it reacts. */
  decided(row: SkillFixtureRow, acknowledgement: NyxAgentAcknowledgement, allow: boolean) {
    const skill = row.skill;
    if (!skill) return;
    const cardId = Object.keys(skill.attachAcks).find((id) => skill.attachAcks[id] === acknowledgement.id);
    const card = cardId ? skill.cards.find((candidate) => candidate.id === cardId) : undefined;
    if (card && !allow) {
      delete skill.attachAcks[card.id];
      bumpCard(card, { status: "open", outcome: "attach_declined" });
      return;
    }
    for (const run of skill.runs) {
      const step = run.steps.find((candidate) => candidate.wait?.id === acknowledgement.id);
      if (!step || allow) continue;
      // What the server sees wins: a denied card fails the step and the run.
      step.state = "failed";
      step.wait = null;
      step.outcome = { code: "declined", reason: null };
      bumpRun(run);
    }
  }

  /** The browser's continuation after an allowed card: the waiting work goes on in it. */
  continued(row: SkillFixtureRow, acknowledgementId: string): boolean {
    const skill = row.skill;
    const turnId = row.history.conversation.active_turn?.turn_id;
    if (!skill || !turnId) return false;
    const cardId = Object.keys(skill.attachAcks).find((id) => skill.attachAcks[id] === acknowledgementId);
    const card = cardId ? skill.cards.find((candidate) => candidate.id === cardId) : undefined;
    if (card) {
      delete skill.attachAcks[card.id];
      this.startRun(row, card, turnId, "plain");
      delete row.settleAt;
      return true;
    }
    for (const run of skill.runs) {
      const step = run.steps.find((candidate) => candidate.wait?.id === acknowledgementId);
      const plan = skill.plans[run.id];
      if (!step || !plan || step.state !== "waiting") continue;
      step.state = "running";
      step.running_since = now();
      step.wait = null;
      plan.approved = true;
      plan.nextAt = Date.now() + PACE[plan.scenario];
      bumpRun(run);
      delete row.settleAt;
      return true;
    }
    return false;
  }

  /** The chat's own Stop ended the bound turn: its run is cancelled, like the server. */
  turnStopped(row: SkillFixtureRow) {
    for (const run of row.skill?.runs ?? []) {
      if (run.state !== "running") continue;
      run.state = "cancelled";
      for (const step of run.steps) {
        if (step.state === "running" || step.state === "paused" || step.state === "waiting") {
          step.state = "cancelled";
          step.outcome = { code: "stopped", reason: null };
          step.wait = null;
        }
      }
      bumpRun(run);
    }
  }

  /** The server's side: queued actions start event turns, runs make progress. */
  tick(rows: Iterable<SkillFixtureRow>) {
    let changed = false;
    for (const row of rows) {
      const skill = row.skill;
      if (!skill) continue;
      const due = skill.queue[0];
      if (due && due.at <= Date.now() && !row.history.conversation.active_turn) {
        skill.queue.shift();
        this.admit(row, due);
        changed = true;
      }
      for (const run of skill.runs) {
        if (this.advance(row, run)) changed = true;
      }
    }
    if (changed) this.host.save();
  }

  private admit(row: SkillFixtureRow, action: QueuedAction) {
    const skill = state(row);
    const turnId = this.host.startEventTurn(row, `${EVENT_HEADER}\n- ${NEUTRAL[action.kind]}`);
    const event = row.history.messages.at(-1);
    const card = skill.cards.find((candidate) => candidate.id === action.cardId);
    if (event) event.skill_actions = [{ kind: action.kind, card_id: action.cardId, run_id: action.runId ?? null }];
    delete row.settleAt;
    if (action.kind === "started" && card) {
      const run = this.startRun(row, card, turnId, skill.cardPlans[card.id] ?? "plain");
      if (event) event.skill_actions = [{ kind: "started", card_id: card.id, run_id: run.id }];
      return;
    }
    if (action.kind === "attach_requested" && card) {
      const ack = crypto.randomUUID();
      skill.attachAcks[card.id] = ack;
      row.history.acknowledgements.push({
        id: ack,
        kind: "action",
        status: "pending",
        summary: `Add ${card.skill.name} ${card.skill.version} to NyxBot`,
        decider: "user",
        decided_by: null,
        reason: null,
        service_slug: null,
        service_name: null,
        tool_name: "nyxid__set_agent_skills",
        creation_turn_id: turnId,
        created_at: now(),
        decided_at: null,
        expires_at: new Date(Date.now() + 900_000).toISOString(),
        confirmation: { risk: "change", access_mode: "nyxmode", reason: "access_mode" },
      });
      this.host.settleTurn(row, `Confirm the action card to add ${card.skill.name}; it starts right after.`);
      return;
    }
    if (action.kind === "refresh_requested" && card) {
      const fresh = newCard(turnId, crypto.randomUUID(), RESEARCH_NEXT, RESEARCH_OUTLINE, {
        reason: "The same skill at its current version.",
      });
      skill.cards.push(fresh);
      bumpCard(card, { status: "replaced", refresh_pending: false });
      this.host.settleTurn(row, "Here is the current version of that skill.");
      return;
    }
    const run = skill.runs.find((candidate) => candidate.id === action.runId);
    const plan = run ? skill.plans[run.id] : undefined;
    if (!run || !plan) {
      this.host.settleTurn(row, "That skill run can no longer continue.");
      return;
    }
    // Resume or Retry: the first unfinished step runs again, later ones wait.
    const first = run.steps.findIndex((step) => step.state !== "done" && step.state !== "skipped");
    run.steps.forEach((step, index) => {
      if (index < first || step.state === "done" || step.state === "skipped") return;
      step.state = index === first ? "running" : "to_do";
      step.running_since = index === first ? now() : null;
      step.outcome = null;
      step.wait = null;
      step.detail = null;
    });
    run.state = "running";
    run.resume_pending = false;
    run.attempts += 1;
    plan.detail = 0;
    plan.approved = false;
    plan.nextAt = Date.now() + PACE[plan.scenario];
    bumpRun(run);
  }

  private startRun(row: SkillFixtureRow, card: SkillCard, turnId: string, scenario: Scenario): SkillRun {
    const skill = state(row);
    const run: SkillRun = {
      id: crypto.randomUUID(),
      card_id: card.id,
      agent_id: card.agent_id,
      skill: card.skill,
      state: "running",
      steps: card.outline.steps.map((step, index) => ({
        id: step.id,
        title: step.title,
        state: index === 0 ? "running" : "to_do",
        running_since: index === 0 ? now() : null,
        detail: null,
        uses: step.uses ?? null,
        asks_you: step.asks_you,
        outcome: null,
        wait: null,
      })),
      started_turn_id: turnId,
      attempts: 1,
      resume_pending: false,
      revision: 1,
      actions: { stop: true, resume: false, retry: false },
      stale: null,
      created_at: now(),
      updated_at: now(),
      ended_at: null,
    };
    skill.runs.push(run);
    skill.plans[run.id] = { scenario, detail: 0, nextAt: Date.now() + PACE[scenario], approved: false };
    bumpCard(card, { status: "started", run_id: run.id });
    return run;
  }

  /** One scripted change on a running run, when it is due. */
  private advance(row: SkillFixtureRow, run: SkillRun): boolean {
    const plan = row.skill?.plans[run.id];
    if (!plan || run.state !== "running" || plan.nextAt > Date.now()) return false;
    const index = run.steps.findIndex((step) => step.state === "running");
    const step = run.steps[index];
    const script = SCRIPTS[run.skill.name]?.steps[index];
    if (!step || !script) return false;
    plan.nextAt = Date.now() + PACE[plan.scenario];
    if (plan.detail < script.live.length) {
      step.detail = script.live[plan.detail] ?? null;
      plan.detail += 1;
      if (plan.scenario === "asks" && index === 2 && plan.detail === 1 && !plan.approved) {
        const ack = crypto.randomUUID();
        row.history.acknowledgements.push({
          id: ack,
          kind: "action",
          status: "pending",
          summary: "Create a GitHub issue in nyxid/nyxid",
          decider: "user",
          decided_by: null,
          reason: null,
          service_slug: "api-github",
          service_name: "GitHub",
          tool_name: "github__create_issue",
          creation_turn_id: row.history.conversation.active_turn?.turn_id ?? run.started_turn_id,
          created_at: now(),
          decided_at: null,
          expires_at: new Date(Date.now() + 900_000).toISOString(),
          confirmation: { risk: "change", access_mode: "nyxmode", reason: "access_mode" },
        });
        step.state = "waiting";
        step.wait = { kind: "acknowledgement", id: ack };
        bumpRun(run);
        this.host.settleTurn(row, "Confirm the action card and I will open the issue.");
        return true;
      }
      bumpRun(run);
      return true;
    }
    step.state = "done";
    step.detail = script.final;
    plan.detail = 0;
    const next = run.steps[index + 1];
    if (next) {
      next.state = "running";
      next.running_since = now();
    }
    bumpRun(run);
    // `bumpRun` derived the new state from the steps.
    if ((run.state as SkillRun["state"]) === "done") {
      this.host.settleTurn(row, SCRIPTS[run.skill.name]?.done ?? "Done.");
    }
    return true;
  }
}

const conflict = (body: { message: string }) =>
  respond(409, { error: "conflict", error_code: 1004, ...body });
const notFound = (body: { message: string }) =>
  respond(404, { error: "not_found", error_code: 1003, ...body });

function respond(status: number, data: unknown): Response {
  return new Response(JSON.stringify(data), { status, headers: { "content-type": "application/json" } });
}
