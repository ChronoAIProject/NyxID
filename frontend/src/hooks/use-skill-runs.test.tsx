import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ApiError } from "@/lib/api-client";
import { transitionAssistantIdentity } from "@/lib/assistant/identity";
import { skillCard, skillRun } from "@/lib/assistant/__fixtures__/skill-records";
import { skillActionErrorMessage, useSkillCardAction, useSkillRunAction } from "./use-skill-runs";

const id = `nyxa-${"4".repeat(32)}`;
const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });

let keys: (string | undefined)[];
let revisions: (number | undefined)[];
let answers: (() => Response)[];

function wrapper({ children }: { readonly children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  return createElement(QueryClientProvider, { client }, children);
}

beforeEach(() => {
  transitionAssistantIdentity(null);
  transitionAssistantIdentity("owner");
  keys = [];
  revisions = [];
  answers = [];
  globalThis.__nyxidAssistantHttpMock = ({ init }) => {
    const body = init.body
      ? (JSON.parse(String(init.body)) as { idempotency_key?: string; revision?: number })
      : undefined;
    keys.push(body?.idempotency_key);
    revisions.push(body?.revision);
    const answer = answers.shift();
    if (!answer) throw new TypeError("Failed to fetch");
    return answer();
  };
});

afterEach(() => {
  globalThis.__nyxidAssistantHttpMock = undefined;
  transitionAssistantIdentity(null);
});

const error = (status: number, body: Record<string, unknown>) => new ApiError(status, {
  error: "conflict", error_code: 1004, message: "", ...body,
});

describe("skill action hooks", () => {
  it("reuses one click's key after a network error and starts a new one after an answer", async () => {
    const { result } = renderHook(() => useSkillCardAction(), { wrapper });
    // The network drops the first attempt: the retried click reuses its key.
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, cardId: "card-1", action: "start", revision: 1 }).catch(() => undefined);
    });
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(skillActionErrorMessage(result.current.error, "card")).toBe("Couldn't reach NyxID. Try again.");
    answers.push(() => json({ outcome: "queued", card: skillCard({ status: "starting", revision: 2 }) }));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, cardId: "card-1", action: "start", revision: 19 });
    });
    expect(keys[0]).toMatch(/^[0-9a-f-]{36}$/);
    expect(keys[1]).toBe(keys[0]);
    // Every keyed request carries the revision the owner pressed at.
    expect(revisions.slice(0, 2)).toEqual([1, 1]);
    // A later click is a new click.
    answers.push(() => json({ outcome: "already_started", card: skillCard({ status: "started", revision: 3 }) }));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, cardId: "card-1", action: "start", revision: 1 });
    });
    expect(keys[2]).not.toBe(keys[0]);
  });

  it("starts a new key after the server refused, and keys Resume and Retry the same way", async () => {
    const { result } = renderHook(() => useSkillRunAction(), { wrapper });
    answers.push(() => json({ error: "conflict", error_code: 1004, message: "Only a failed skill run can be retried" }, 409));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, runId: "run-1", action: "retry", revision: 3 }).catch(() => undefined);
    });
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(skillActionErrorMessage(result.current.error, "run")).toBe("This skill run changed. Check its latest state.");
    answers.push(() => json({ outcome: "queued", run: skillRun({ state: "failed", resume_pending: true, revision: 4 }) }));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, runId: "run-1", action: "retry", revision: 23 });
    });
    expect(keys[1]).toMatch(/^[0-9a-f-]{36}$/);
    expect(keys[1]).not.toBe(keys[0]);
    // Stop carries no key.
    answers.push(() => json({ outcome: "stopped", run: skillRun({ state: "cancelled", revision: 5 }) }));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, runId: "run-1", action: "stop", revision: 4 });
    });
    expect(keys[2]).toBeUndefined();
    expect(revisions).toEqual([3, 23, undefined]);
  });

  it.each(["resume", "retry"] as const)("retains the revision with a %s key through a network failure", async (action) => {
    const { result } = renderHook(() => useSkillRunAction(), { wrapper });
    answers.push(() => { throw new TypeError("offline"); });
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, runId: `network-${action}`, action, revision: 3 }).catch(() => undefined);
    });
    answers.push(() => json({ outcome: "changed", run: skillRun({ id: `network-${action}`, revision: 23 }) }));
    await act(async () => {
      await result.current.mutateAsync({ conversationId: id, runId: `network-${action}`, action, revision: 23 });
    });
    expect(keys[1]).toBe(keys[0]);
    expect(revisions).toEqual([3, 3]);
  });

  it.each([
    [error(403, { error: "forbidden", message: "Skill cards are not enabled for this account" }), "card", "Skill cards are not available for your account in this conversation."],
    [error(503, { error: "security_readiness_unavailable" }), "run", "NyxID is finishing an update. Try again in a minute."],
    [error(409, { message: "This skill card is closed" }), "card", "This skill card is closed."],
    // Never read from the message: any other refusal reads the same.
    [error(409, { message: "anything else" }), "card", "This skill card is closed."],
    [error(503, { error: "service_unavailable" }), "card", "Couldn't update the skill. Try again."],
    [new Error("boom"), "run", "Couldn't update the skill. Try again."],
  ] as const)("translates %o", (failure, target, text) => {
    expect(skillActionErrorMessage(failure, target)).toBe(text);
  });
});
