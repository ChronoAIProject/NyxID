import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { transitionAssistantIdentity } from "@/lib/assistant/identity";
import { skillCard, skillRun } from "@/lib/assistant/__fixtures__/skill-records";
import type { ChatMessage } from "@/lib/assistant/chat-types";
import { NyxBotEventNotice } from "./nyxbot-messages";
import { SkillProposalView, SkillRunView } from "./skill-run-views";

const id = `nyxa-${"5".repeat(32)}`;
const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
let requests: { endpoint: string; body: unknown }[];
let answer: () => Response;

function view(element: ReactElement) {
  const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  return render(<QueryClientProvider client={client}>{element}</QueryClientProvider>);
}

beforeEach(() => {
  transitionAssistantIdentity(null);
  transitionAssistantIdentity("owner");
  requests = [];
  answer = () => json({ error: "not_found", error_code: 1003, message: "Not found" }, 404);
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    requests.push({ endpoint, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return answer();
  };
});

afterEach(() => {
  globalThis.__nyxidAssistantHttpMock = undefined;
  transitionAssistantIdentity(null);
  vi.useRealTimers();
});

describe("SkillProposalView", () => {
  it("shows the main card and at most two alternatives, each with the server's actions", async () => {
    view(
      <SkillProposalView
        conversationId={id}
        cards={[
          skillCard(),
          skillCard({ id: "alt-1", role: "alternative", position: 1, start_mode: "add_and_start", skill: { ...skillCard().skill, name: "firecrawl-research" } }),
          skillCard({ id: "alt-2", role: "alternative", position: 2, actions: { start: false, dismiss: true, refresh: false }, skill: { ...skillCard().skill, name: "second-option" } }),
          skillCard({ id: "alt-3", role: "alternative", position: 3, skill: { ...skillCard().skill, name: "never-shown" } }),
        ]}
      />,
    );
    expect(screen.getByRole("group", { name: "Suggested skills" })).toBeInTheDocument();
    expect(screen.getByText("Suggested skill")).toBeInTheDocument();
    expect(screen.getByText("Other options")).toBeInTheDocument();
    expect(screen.getAllByText("Another option")).toHaveLength(2);
    expect(screen.queryByText(/never-shown/)).not.toBeInTheDocument();
    // Alternatives are brief: only the main card lists its steps.
    expect(screen.getAllByRole("list", { name: "Steps" })).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Add & start" })).toBeEnabled();
    const starts = screen.getAllByRole("button", { name: "Start" });
    expect(starts[0]).toBeEnabled();
    expect(starts[1]).toBeDisabled();
    answer = () => json({ outcome: "queued", card: skillCard({ status: "starting", revision: 2 }) });
    fireEvent.click(starts[0]!);
    await waitFor(() => expect(requests).toHaveLength(1));
    expect(requests[0]?.endpoint).toBe(`/assistant/nyxagent/conversations/${id}/skill-cards/card-1/start`);
    expect((requests[0]?.body as { idempotency_key: string }).idempotency_key).toMatch(/^[0-9a-f-]{36}$/);
  });

  it("shows a refused action's translated error on that card only", async () => {
    view(<SkillProposalView conversationId={id} cards={[skillCard(), skillCard({ id: "alt", role: "alternative", position: 1 })]} />);
    answer = () => json({ error: "conflict", error_code: 1004, message: "This skill card is closed" }, 409);
    fireEvent.click(screen.getAllByRole("button", { name: "Not now" })[0]!);
    expect(await screen.findByRole("alert")).toHaveTextContent("This skill card is closed.");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("tells the owner when another run is already open", async () => {
    view(<SkillProposalView conversationId={id} cards={[skillCard()]} />);
    answer = () => json({ outcome: "run_open", card: skillCard({ revision: 2 }) });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    expect(await screen.findByText("Another skill run is already open in this chat.")).toBeInTheDocument();
  });
});

describe("SkillRunView", () => {
  it("points a waiting step at its action card or approval by ID, and says what a connection link needs", () => {
    const onShowWait = vi.fn();
    const waiting = (kind: string, waitId: string | null) => skillRun({
      state: "waiting",
      steps: [
        skillRun().steps[0]!,
        { ...skillRun().steps[1]!, state: "waiting", wait: { kind: kind as "acknowledgement", id: waitId } },
      ],
    });
    const { rerender } = view(<SkillRunView conversationId={id} run={waiting("acknowledgement", "ack-1")} onShowWait={onShowWait} />);
    fireEvent.click(screen.getByRole("button", { name: "Show the action card" }));
    expect(onShowWait).toHaveBeenLastCalledWith("acknowledgement", "ack-1");
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <SkillRunView conversationId={id} run={waiting("approval", "approval-1")} onShowWait={onShowWait} />
      </QueryClientProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Show the approval" }));
    expect(onShowWait).toHaveBeenLastCalledWith("approval", "approval-1");
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <SkillRunView conversationId={id} run={waiting("connect_link", "link-1")} onShowWait={onShowWait} />
      </QueryClientProvider>,
    );
    expect(screen.getByText("Waiting for you to finish the connection link.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Show the/ })).not.toBeInTheDocument();
  });

  it("translates step outcomes and why a run cannot continue, and offers only the server's actions", () => {
    view(
      <SkillRunView
        conversationId={id}
        run={skillRun({
          state: "failed",
          stale: "pin_changed",
          actions: { stop: false, resume: false, retry: false },
          steps: [
            skillRun().steps[0]!,
            { ...skillRun().steps[1]!, state: "failed", detail: "Could not open the repository", outcome: { code: "expired", reason: "approval_wait_timed_out" } },
            { ...skillRun().steps[2]!, state: "cancelled", outcome: { code: "a_code_from_the_future", reason: null } },
          ],
        })}
      />,
    );
    expect(screen.getByText("Could not open the repository")).toBeInTheDocument();
    expect(screen.getByText("What this step needed expired. The approval was still pending when the turn ended.")).toBeInTheDocument();
    expect(screen.getByText("This step ended.")).toBeInTheDocument();
    expect(screen.getByText("The agent now uses another version of this skill.")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("queues Resume with a key and shows the queued run", async () => {
    const { rerender } = view(
      <SkillRunView conversationId={id} run={skillRun({ state: "paused", actions: { stop: true, resume: true, retry: false }, steps: skillRun().steps.map((step) => step.state === "running" ? { ...step, state: "paused" as const } : step) })} />,
    );
    answer = () => json({ outcome: "queued", run: skillRun({ state: "paused", resume_pending: true, revision: 3 }) });
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(requests).toHaveLength(1));
    expect(requests[0]?.endpoint).toBe(`/assistant/nyxagent/conversations/${id}/skill-runs/run-1/resume`);
    expect((requests[0]?.body as { idempotency_key: string }).idempotency_key).toMatch(/^[0-9a-f-]{36}$/);
    rerender(
      <QueryClientProvider client={new QueryClient()}>
        <SkillRunView conversationId={id} run={skillRun({ state: "paused", resume_pending: true, actions: { stop: true, resume: false, retry: false } })} />
      </QueryClientProvider>,
    );
    expect(screen.getByText("Queued. It continues as soon as the agent is free.")).toBeInTheDocument();
  });

  it("counts the running step's elapsed time from when the page saw it start", () => {
    vi.useFakeTimers();
    view(<SkillRunView conversationId={id} run={skillRun()} />);
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 0:00");
    act(() => {
      vi.advanceTimersByTime(65_000);
    });
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 1:05");
  });
});

describe("skill actions in the transcript", () => {
  const event = (fields: Partial<ChatMessage>): ChatMessage => ({
    id: "e",
    role: "event",
    content: "NyxID events (authored by NyxID; only a quoted owner message is a request from the user):\n- Started a suggested skill from its card.",
    timestamp: 0,
    status: "complete",
    ...fields,
  });

  it("shows a translated line named from the record instead of the server's neutral line", () => {
    render(<NyxBotEventNotice message={event({ skillActions: [{ kind: "started", name: "research-to-github-issue" }] })} />);
    expect(screen.getByText("You started research-to-github-issue.")).toBeInTheDocument();
    expect(screen.queryByText(/Started a suggested skill from its card/)).not.toBeInTheDocument();
  });

  it.each([
    ["attach_requested", "You chose Add & start for a suggested skill."],
    ["refresh_requested", "You asked for an updated skill suggestion."],
    ["resumed", "You resumed a skill run."],
    ["retried", "You retried a skill run."],
    ["unknown", "You acted on a skill."],
  ] as const)("says %s without a loaded record", (kind, text) => {
    render(<NyxBotEventNotice message={event({ skillActions: [{ kind }] })} />);
    expect(screen.getByText(text)).toBeInTheDocument();
  });

  it("renders older events without skill actions exactly as before", () => {
    render(<NyxBotEventNotice message={event({})} />);
    expect(screen.getByText(/^Started a suggested skill from its card/)).toBeInTheDocument();
    expect(screen.queryByText(/^You /)).not.toBeInTheDocument();
  });
});
