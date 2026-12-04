import type { SkillCard, SkillRun } from "./assistantSkillTypes";

/** Test records shaped like the server's skill card and run responses (#2331). */
export const SKILL = {
  skill_id: "6f4c1d3e-1111-4222-8333-944455556666",
  name: "research-to-github-issue",
  version: "1.0",
  sha256: "a".repeat(64),
  dependencies: [],
};

export function skillCard(fields: Partial<SkillCard> = {}): SkillCard {
  return {
    id: "card-1",
    proposal_id: "proposal-1",
    agent_id: "agent-1",
    turn_id: "turn",
    role: "main",
    position: 0,
    skill: SKILL,
    outline: {
      overview: "Give me a topic; you get one issue.",
      steps: [
        { id: "step-1", title: "Agree the question", text: "I restate it.", uses: null, asks_you: true },
        { id: "step-2", title: "Research it", text: "I read pages.", uses: { skill_id: "g", name: "github-issues", version: "1.0" }, asks_you: false },
      ],
      needs: "a GitHub connection.",
      produces: "one issue.",
    },
    reason: "It fits.",
    status: "open",
    start_mode: "start",
    outcome: null,
    start_blocked: null,
    run_id: null,
    refresh_pending: false,
    revision: 1,
    actions: { start: true, dismiss: true, refresh: false },
    created_at: "2026-11-16T10:00:00Z",
    updated_at: "2026-11-16T10:00:00Z",
    ...fields,
  };
}

export function skillRun(fields: Partial<SkillRun> = {}): SkillRun {
  return {
    id: "run-1",
    card_id: "card-1",
    agent_id: "agent-1",
    skill: SKILL,
    state: "running",
    steps: [
      { id: "step-1", title: "Agree the question", state: "done", detail: "Agreed", uses: null, asks_you: true, outcome: null, wait: null, running_since: null },
      { id: "step-2", title: "Research it", state: "running", detail: "Reading 1 of 5", uses: null, asks_you: false, outcome: null, wait: null, running_since: null },
      { id: "step-3", title: "Open the issue", state: "to_do", detail: null, uses: null, asks_you: false, outcome: null, wait: null, running_since: null },
    ],
    started_turn_id: "turn",
    attempts: 1,
    resume_pending: false,
    revision: 2,
    actions: { stop: true, resume: false, retry: false },
    stale: null,
    created_at: "2026-11-16T10:00:01Z",
    updated_at: "2026-11-16T10:00:02Z",
    ended_at: null,
    ...fields,
  };
}
