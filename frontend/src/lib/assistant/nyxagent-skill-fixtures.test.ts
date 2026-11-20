import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { NyxAgentHttpFixtures } from "./nyxagent-http-fixtures";
import { SKILL_FIXTURE_PROMPTS } from "./nyxagent-skill-fixtures";
import { nyxAgentHistorySchema, type NyxAgentHistory } from "@/schemas/assistant-nyxagent";
import { skillCardActionResponseSchema, skillRunActionResponseSchema, type SkillRun } from "@/schemas/assistant-skill-runs";

const ROOT = "/assistant/nyxagent";
let fixture: NyxAgentHttpFixtures;
let now: number;

async function call(method: string, endpoint: string, body?: unknown) {
  const response = await fixture.handler({
    endpoint: `${ROOT}${endpoint}`,
    init: { method, ...(body === undefined ? {} : { body: JSON.stringify(body) }) },
  });
  if (!response) throw new Error(`No fixture route for ${method} ${endpoint}`);
  const text = await response.text();
  return { status: response.status, body: text ? (JSON.parse(text) as unknown) : undefined };
}

function later(ms: number) {
  now += ms;
  vi.setSystemTime(now);
}

async function thread(): Promise<string> {
  const { body } = await call("POST", "/drafts", {});
  return (body as { id: string }).id;
}

async function turn(id: string, text: string, acknowledgementId?: string) {
  const stream = await fixture.handler({
    endpoint: `${ROOT}/turns`,
    init: {
      method: "POST",
      body: JSON.stringify({ conversation_id: id, text, ...(acknowledgementId ? { acknowledgement_id: acknowledgementId } : {}) }),
    },
  });
  await stream?.body?.cancel();
}

async function history(id: string): Promise<NyxAgentHistory> {
  return nyxAgentHistorySchema.parse((await call("GET", `/conversations/${id}`)).body);
}

const key = () => ({ idempotency_key: crypto.randomUUID() });

/** Poll like the page does until `done` holds, keeping every run revision seen. */
async function until(id: string, done: (page: NyxAgentHistory) => boolean, seen: number[] = []) {
  for (let polls = 0; polls < 60; polls += 1) {
    const page = await history(id);
    const run = page.skill_runs?.at(-1);
    if (run) seen.push(run.revision);
    if (done(page)) return page;
    later(1300);
  }
  throw new Error("The fixture never got there.");
}

const lastRun = (page: NyxAgentHistory): SkillRun => page.skill_runs!.at(-1)!;

/** Propose with `prompt`, let the reply settle, then press Start on the main card. */
async function started(prompt: string) {
  const id = await thread();
  await turn(id, prompt);
  later(1500);
  const proposed = await history(id);
  const card = proposed.skill_cards!.find((candidate) => candidate.role === "main")!;
  const pressed = skillCardActionResponseSchema.parse(
    (await call("POST", `/conversations/${id}/skill-cards/${card.id}/start`, key())).body,
  );
  return { id, card, pressed, proposed };
}

beforeEach(() => {
  sessionStorage.clear();
  now = Date.parse("2026-11-16T10:00:00Z");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(now);
  fixture = new NyxAgentHttpFixtures();
});

afterEach(() => {
  globalThis.__nyxidAssistantHttpFaults = undefined;
  vi.useRealTimers();
  sessionStorage.clear();
});

describe("NyxAgent skill fixture scenarios", () => {
  it("shows the packaged restaurant front-desk outline and finishes both practice calls", async () => {
    const { id, card } = await started(SKILL_FIXTURE_PROMPTS.restaurantFrontDesk);
    expect(card.skill.name).toBe("restaurant-front-desk");
    const restaurantMarkdown = readFileSync(
      resolve(__dirname, "../../../../docs/examples/skill-templates/restaurant-front-desk/SKILL.md"), "utf8",
    );
    const { overview, steps, needs, produces } = card.outline;
    const approach = steps.map((step, index) =>
      `${index + 1}. **${step.title}.** ${step.text}${step.asks_you ? "\n   Asks you" : ""}`
    ).join("\n");
    expect(restaurantMarkdown).toContain(
      `## Overview\n${overview}\n\n## Approach\n${approach}\n\n## Needs and produces\nNeeds: ${needs}\nProduces: ${produces}\n`
    );
    const page = await until(id, (current) => lastRun(current)?.state === "done");
    expect(lastRun(page).steps.map((step) => step.state)).toEqual(["done", "done", "done", "done"]);
    expect(page.messages.at(-1)?.text).toContain("DEMO42");
  });

  it("proposes a card with one alternative and runs Start through to done with live details", async () => {
    const { id, card, pressed, proposed } = await started(SKILL_FIXTURE_PROMPTS.plain);
    expect(proposed.skill_cards!.map((row) => [row.role, row.start_mode, row.actions.start])).toEqual([
      ["main", "start", true],
      ["alternative", "add_and_start", true],
    ]);
    expect(proposed.messages.at(-1)?.text).toContain("This fits a skill");
    expect(pressed.outcome).toBe("queued");
    expect(pressed.card.status).toBe("starting");
    const seen: number[] = [];
    const finished = await until(id, (page) => lastRun(page)?.state === "done", seen);
    const run = lastRun(finished);
    expect(run.steps.map((step) => [step.state, step.detail])).toEqual([
      ["done", "Topic and repository agreed"],
      ["done", "5 sources kept"],
      ["done", "Opened issue #42"],
    ]);
    expect(finished.skill_cards!.find((row) => row.id === card.id)?.status).toBe("started");
    const event = finished.messages.find((message) => message.skill_actions?.length);
    expect(event?.skill_actions).toEqual([{ kind: "started", card_id: card.id, run_id: run.id }]);
    expect(finished.messages.at(-1)?.text).toBe("Done: I opened issue #42 with five sources.");
    // Revisions only grow, and a detail was visible on the way.
    expect(seen).toEqual([...seen].sort((a, b) => a - b));
    expect(new Set(seen).size).toBeGreaterThan(4);
  });

  it("withholds Start on the alternative while the main card's run is open, and times the running step", async () => {
    const { id, card } = await started(SKILL_FIXTURE_PROMPTS.plain);
    const running = await until(id, (page) => lastRun(page)?.state === "running");
    const alternative = running.skill_cards!.find((row) => row.id !== card.id)!;
    expect(alternative).toMatchObject({ status: "open", start_blocked: "run_open", actions: { start: false, dismiss: true } });
    const step = lastRun(running).steps.find((row) => row.state === "running")!;
    expect(Date.parse(step.running_since!)).toBeLessThanOrEqual(now);
    expect(lastRun(running).steps.filter((row) => row.state !== "running").every((row) => !row.running_since)).toBe(true);
    const done = await until(id, (page) => lastRun(page)?.state === "done");
    expect(done.skill_cards!.find((row) => row.id !== card.id)).toMatchObject({ start_blocked: null, actions: { start: true } });
  });

  it("holds a step on an action card, continues once allowed, and fails it when denied until Retry", async () => {
    const { id } = await started(SKILL_FIXTURE_PROMPTS.asks);
    let waiting = await until(id, (page) => lastRun(page)?.state === "waiting");
    let wait = lastRun(waiting).steps[2]?.wait;
    expect(wait?.kind).toBe("acknowledgement");
    expect(waiting.acknowledgements.find((ack) => ack.id === wait?.id)?.status).toBe("pending");
    // Deny: the step fails and the run offers Retry.
    await call("POST", `/conversations/${id}/acknowledgements/${wait!.id}`, { decision: "deny" });
    const failed = await history(id);
    expect(lastRun(failed).state).toBe("failed");
    expect(lastRun(failed).steps[2]?.outcome?.code).toBe("declined");
    expect(lastRun(failed).actions.retry).toBe(true);
    const retried = skillRunActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-runs/${lastRun(failed).id}/retry`, key())).body,
    );
    expect(retried.outcome).toBe("queued");
    expect(retried.run.resume_pending).toBe(true);
    waiting = await until(id, (page) => lastRun(page)?.state === "waiting");
    expect(lastRun(waiting).attempts).toBe(2);
    expect(waiting.messages.some((message) => message.skill_actions?.[0]?.kind === "retried")).toBe(true);
    wait = lastRun(waiting).steps[2]?.wait;
    // Allow: the browser's continuation carries the step on.
    await call("POST", `/conversations/${id}/acknowledgements/${wait!.id}`, { decision: "allow" });
    await turn(id, "Confirmed", wait!.id ?? undefined);
    const done = await until(id, (page) => lastRun(page)?.state === "done");
    expect(lastRun(done).steps[2]).toMatchObject({ state: "done", detail: "Opened issue #42", wait: null });
  });

  it("stops a slow run and resumes it at the first unfinished step", async () => {
    const { id } = await started(SKILL_FIXTURE_PROMPTS.slow);
    const running = await until(id, (page) => Boolean(lastRun(page)?.steps[0]?.detail));
    const stopped = skillRunActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-runs/${lastRun(running).id}/stop`)).body,
    );
    expect(stopped.outcome).toBe("stopped");
    expect(stopped.run.state).toBe("cancelled");
    expect(stopped.run.steps[0]?.outcome?.code).toBe("stopped");
    expect(stopped.run.actions).toEqual({ stop: false, resume: true, retry: false });
    expect((await history(id)).conversation.active_turn).toBeNull();
    const resumed = skillRunActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-runs/${stopped.run.id}/resume`, key())).body,
    );
    expect(resumed.outcome).toBe("queued");
    const done = await until(id, (page) => lastRun(page)?.state === "done");
    expect(lastRun(done).attempts).toBe(2);
    expect(done.messages.some((message) => message.skill_actions?.[0]?.kind === "resumed")).toBe(true);
  });

  it("shows a stale card whose Refresh replaces it with a current suggestion", async () => {
    const id = await thread();
    await turn(id, SKILL_FIXTURE_PROMPTS.stale);
    later(1500);
    const stale = (await history(id)).skill_cards![0]!;
    expect(stale).toMatchObject({ status: "stale", outcome: "pin_changed", actions: { start: false, dismiss: true, refresh: true } });
    const refreshed = skillCardActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-cards/${stale.id}/refresh`, key())).body,
    );
    expect(refreshed.card).toMatchObject({ refresh_pending: true, actions: { refresh: false } });
    const page = await until(id, (current) => (current.skill_cards?.length ?? 0) > 1 && !current.conversation.active_turn);
    expect(page.skill_cards!.map((card) => [card.status, card.skill.version])).toEqual([
      ["replaced", "1.0"],
      ["open", "1.1"],
    ]);
    expect(page.messages.some((message) => message.skill_actions?.[0]?.kind === "refresh_requested")).toBe(true);
  });

  it("asks to attach on Add & start and runs the skill once the attach card is allowed", async () => {
    const id = await thread();
    await turn(id, SKILL_FIXTURE_PROMPTS.attach);
    later(1500);
    const card = (await history(id)).skill_cards![0]!;
    expect(card.start_mode).toBe("add_and_start");
    const pressed = skillCardActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-cards/${card.id}/start`, key())).body,
    );
    expect(pressed.outcome).toBe("attaching");
    const asking = await until(id, (page) => page.acknowledgements.some((ack) => ack.status === "pending"));
    const ack = asking.acknowledgements.find((row) => row.status === "pending")!;
    expect(ack.summary).toBe("Add firecrawl-research 1.0 to NyxBot");
    expect(asking.skill_cards![0]?.status).toBe("attaching");
    expect(asking.messages.some((message) => message.skill_actions?.[0]?.kind === "attach_requested")).toBe(true);
    await call("POST", `/conversations/${id}/acknowledgements/${ack.id}`, { decision: "allow" });
    await turn(id, "Confirmed", ack.id);
    const done = await until(id, (page) => lastRun(page)?.state === "done");
    expect(done.skill_cards![0]?.status).toBe("started");
    expect(done.messages.at(-1)?.text).toBe("Done: here is the summary of the 12 pages.");
  });

  it("refuses a closed card and dismisses with Not now", async () => {
    const { id, proposed } = await started(SKILL_FIXTURE_PROMPTS.plain);
    const alternative = proposed.skill_cards!.find((card) => card.role === "alternative")!;
    const dismissed = skillCardActionResponseSchema.parse(
      (await call("POST", `/conversations/${id}/skill-cards/${alternative.id}/dismiss`)).body,
    );
    expect(dismissed.card.status).toBe("dismissed");
    const refused = await call("POST", `/conversations/${id}/skill-cards/${alternative.id}/start`, key());
    expect(refused.status).toBe(409);
    expect(refused.body).toMatchObject({ error: "conflict", message: "This skill card is closed" });
  });

  it("reports every visible change on the live stream as a skill frame", async () => {
    globalThis.__nyxidAssistantHttpFaults = { nyxagentLive: true };
    const id = await thread();
    await turn(id, SKILL_FIXTURE_PROMPTS.plain);
    later(1500);
    const card = (await history(id)).skill_cards![0]!;
    const live = await fixture.handler({ endpoint: `${ROOT}/live`, init: { method: "GET" } });
    const reader = live!.body!.getReader();
    const decoder = new TextDecoder();
    expect(decoder.decode((await reader.read()).value)).toContain('"type":"ready"');
    await call("POST", `/conversations/${id}/skill-cards/${card.id}/start`, key());
    const skillFrames: { type: string; conversation_id: string; kind: string; id: string; revision: number }[] = [];
    for (let reads = 0; reads < 10 && !skillFrames.some((frame) => frame.kind === "run"); reads += 1) {
      const chunk = decoder.decode((await reader.read()).value);
      for (const line of chunk.split("\n")) {
        if (!line.startsWith("data: ")) continue;
        const frame = JSON.parse(line.slice(6)) as (typeof skillFrames)[number];
        if (frame.type === "skill") skillFrames.push(frame);
      }
    }
    // Identifiers and revisions only: the pressed card moved on, and its run appeared.
    const cardFrame = skillFrames.find((frame) => frame.kind === "card" && frame.id === card.id);
    expect(cardFrame).toMatchObject({ conversation_id: id });
    expect(cardFrame!.revision).toBeGreaterThan(1);
    expect(Object.keys(cardFrame!).sort()).toEqual(["conversation_id", "id", "kind", "revision", "type"]);
    expect(skillFrames.some((frame) => frame.kind === "run" && frame.conversation_id === id)).toBe(true);
    await reader.cancel();
  });
});
