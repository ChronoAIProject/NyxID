import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { SkillRunChecklist, type SkillRunStep } from "./skill-run-checklist";

const first: SkillRunStep = { id: "step-1", title: "Get a number", status: "done", detail: "+65 6018 2245 reserved." };
const steps: SkillRunStep[] = [
  first,
  {
    id: "step-2",
    title: "Create the voice agent",
    status: "running",
    uses: { name: "voice-agent-telnyx", version: "1.0" },
    detail: "Writing its instructions.",
    substeps: [
      { id: "step-1", title: "Find or create the assistant", status: "done" },
      { id: "step-2", title: "Write its instructions", status: "running" },
    ],
  },
  { id: "step-3", title: "Choose the voice", status: "pending", substeps: [{ id: "step-1", title: "Hidden until started", status: "pending" }] },
];

describe("SkillRunChecklist", () => {
  it("marks the current step, its progress and the used skill's own steps", () => {
    const onStop = vi.fn();
    render(<SkillRunChecklist name="front-desk" version="1.0" kind="skillset" steps={steps} elapsed="0:42" onStop={onStop} />);
    expect(screen.getByText("Running skillset")).toBeInTheDocument();
    // The visible label carries the running step's elapsed time; the live
    // region announces the step only, never the ticking time.
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 0:42");
    expect(screen.getByRole("status")).toHaveTextContent("front-desk: Step 2 of 3, Create the voice agent. Running.");
    expect(screen.getByRole("status")).not.toHaveTextContent("0:42");
    expect(screen.getByRole("progressbar", { name: "Steps done" })).toHaveAttribute("aria-valuenow", "1");
    const list = screen.getByRole("list", { name: "Steps" });
    const current = within(list).getAllByRole("listitem").find((item) => item.getAttribute("aria-current") === "step");
    expect(current).toHaveTextContent("Create the voice agent");
    expect(within(current!).getAllByLabelText("Running")).toHaveLength(2);
    expect(within(current!).getByRole("list", { name: "voice-agent-telnyx steps" })).toHaveTextContent("Write its instructions");
    expect(screen.queryByText("Hidden until started")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(onStop).toHaveBeenCalledOnce();
  });

  it("asks for input on a waiting step", () => {
    render(
      <SkillRunChecklist
        name="front-desk"
        version="1.0"
        kind="skill"
        steps={[first, { id: "step-2", title: "Choose the voice", status: "needs_you", detail: "Pick a voice." }]}
      />,
    );
    expect(screen.getByText("Running skill")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Step 2 of 2");
    expect(screen.getByText("Needs you")).toBeInTheDocument();
    expect(screen.getByText("Pick a voice.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
  });

  it("finishes when every step is done or skipped", () => {
    render(
      <SkillRunChecklist
        name="front-desk"
        version="1.0"
        kind="skillset"
        steps={[first, { id: "step-2", title: "Payment links", status: "skipped" }]}
        onStop={vi.fn()}
      />,
    );
    expect(screen.getByText("Done")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Finished · 2 steps");
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "2");
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
  });

  it("reports a run that stopped at a failed step, and keeps going past a recovered one", () => {
    const failed: SkillRunStep = { id: "step-2", title: "Create the voice agent", status: "failed", detail: "Telnyx refused the request." };
    const { rerender } = render(
      <SkillRunChecklist
        name="front-desk"
        version="1.0"
        kind="skillset"
        steps={[first, failed, { id: "step-3", title: "Payment links", status: "skipped" }]}
        onStop={vi.fn()}
      />,
    );
    expect(screen.getByText("Stopped")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Step 2 of 3 failed");
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
    // Pending steps after a failure don't make the run look active.
    rerender(
      <SkillRunChecklist
        name="front-desk"
        version="1.0"
        kind="skillset"
        steps={[first, failed, { id: "step-3", title: "Payment links", status: "pending" }]}
        onStop={vi.fn()}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Step 2 of 3 failed");
    // A live step after a failure is the current one.
    rerender(
      <SkillRunChecklist
        name="front-desk"
        version="1.0"
        kind="skillset"
        steps={[first, failed, { id: "step-3", title: "Payment links", status: "running" }]}
        onStop={vi.fn()}
      />,
    );
    expect(screen.getByText("Running skillset")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Step 3 of 3");
    expect(screen.getByRole("button", { name: "Stop" })).toBeInTheDocument();
  });
});

const HOSTILE = '<img src=x onerror="alert(1)"> **bold** [link](https://evil.example)';

describe("SkillRunChecklist with the server's run state", () => {
  const done: SkillRunStep = { id: "step-1", title: "Agree the question", status: "done", detail: "Topic agreed" };

  it("pauses with Resume, and keeps a finished step's final line", () => {
    const onResume = vi.fn();
    render(
      <SkillRunChecklist
        name="research"
        version="1.0"
        kind="skill"
        state="paused"
        steps={[done, { id: "step-2", title: "Research it", status: "paused", detail: "Reading 3 of 5" }]}
        onResume={onResume}
      />,
    );
    expect(screen.getByText("Paused", { selector: "p" })).toBeInTheDocument();
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 2");
    expect(screen.getByText("Topic agreed")).toBeInTheDocument();
    expect(screen.getAllByLabelText("Paused").length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(onResume).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: "Stop" })).not.toBeInTheDocument();
  });

  it("shows a cancelled run, why its step ended, and why it cannot continue", () => {
    render(
      <SkillRunChecklist
        name="research"
        version="1.0"
        kind="skill"
        state="cancelled"
        steps={[
          done,
          { id: "step-2", title: "Research it", status: "cancelled", outcome: "This skill is turned off for the agent." },
          { id: "step-3", title: "Open the issue", status: "pending" },
        ]}
        notices={["This skill is turned off for the agent."]}
      />,
    );
    expect(screen.getByText("Stopped")).toBeInTheDocument();
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Stopped at step 2 of 3");
    expect(screen.getByLabelText("Cancelled")).toBeInTheDocument();
    expect(screen.getAllByText("This skill is turned off for the agent.")).toHaveLength(2);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("fails with Retry, the step outcome in words and the last action's error", () => {
    const onRetry = vi.fn();
    render(
      <SkillRunChecklist
        name="research"
        version="1.0"
        kind="skill"
        state="failed"
        steps={[done, { id: "step-2", title: "Research it", status: "failed", outcome: "You declined what this step needed." }]}
        onRetry={onRetry}
        error="Couldn't reach NyxID. Try again."
      />,
    );
    expect(screen.getByText("Failed", { selector: "p" })).toBeInTheDocument();
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 2 failed");
    expect(screen.getByText("You declined what this step needed.")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Couldn't reach NyxID. Try again.");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("points a waiting step at its action card", () => {
    const onShow = vi.fn();
    render(
      <SkillRunChecklist
        name="research"
        version="1.0"
        kind="skill"
        state="waiting"
        steps={[done, {
          id: "step-2", title: "Open the issue", status: "needs_you",
          wait: { text: "Waiting for you to decide the action card.", actionLabel: "Show the action card", onShow },
        }]}
        onStop={vi.fn()}
        busy
      />,
    );
    expect(screen.getByText("Waiting for you")).toBeInTheDocument();
    expect(screen.getByText("Needs you")).toBeInTheDocument();
    expect(screen.getByText("Waiting for you to decide the action card.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show the action card" }));
    expect(onShow).toHaveBeenCalledOnce();
    // In-flight actions are disabled.
    expect(screen.getByRole("button", { name: "Stop" })).toBeDisabled();
  });

  it("announces step changes once, politely, and never detail updates", () => {
    const steps = (detail: string, second: SkillRunStep["status"] = "running"): SkillRunStep[] => [
      { id: "step-1", title: "Agree the question", status: second === "running" ? "done" : "running", detail },
      { id: "step-2", title: "Research it", status: second === "running" ? "running" : "pending", detail: second === "running" ? detail : null },
    ];
    const { rerender } = render(
      <SkillRunChecklist name="research" version="1.0" kind="skill" state="running" steps={steps("Restating", "pending")} />,
    );
    const regions = screen.getAllByRole("status");
    expect(regions).toHaveLength(1);
    expect(regions[0]).toHaveAttribute("aria-live", "polite");
    expect(regions[0]).toHaveTextContent("research: Step 1 of 2, Agree the question. Running.");
    rerender(<SkillRunChecklist name="research" version="1.0" kind="skill" state="running" steps={steps("Confirming", "pending")} elapsed="0:05" />);
    expect(screen.getByRole("status")).toHaveTextContent("research: Step 1 of 2, Agree the question. Running.");
    expect(screen.getByRole("status")).not.toHaveTextContent("Confirming");
    rerender(<SkillRunChecklist name="research" version="1.0" kind="skill" state="running" steps={steps("Reading 1 of 5")} />);
    expect(screen.getByRole("status")).toHaveTextContent("research: Step 2 of 2, Research it. Running.");
    rerender(<SkillRunChecklist name="research" version="1.0" kind="skill" state="done" steps={[done, { ...done, id: "step-2" }]} />);
    expect(screen.getByRole("status")).toHaveTextContent("research: Finished · 2 steps.");
  });

  it("spins only when motion is allowed and never shows state by colour alone", () => {
    render(
      <SkillRunChecklist
        name="research"
        version="1.0"
        kind="skill"
        state="running"
        steps={[
          done,
          { id: "step-2", title: "Research it", status: "running" },
          { id: "step-3", title: "Paused one", status: "paused" },
          { id: "step-4", title: "Skipped one", status: "skipped" },
          { id: "step-5", title: "Cancelled one", status: "cancelled" },
          { id: "step-6", title: "Failed one", status: "failed" },
          { id: "step-7", title: "Later", status: "pending" },
        ]}
      />,
    );
    const spinner = screen.getByLabelText("Running");
    expect(spinner.getAttribute("class")).toContain("motion-safe:animate-spin");
    expect(spinner.getAttribute("class")).not.toMatch(/(^|\s)animate-spin/);
    for (const label of ["Done", "Running", "Paused", "Skipped", "Cancelled", "Failed", "Not started"]) {
      expect(screen.getAllByLabelText(label).length).toBeGreaterThan(0);
    }
    expect(screen.getByRole("progressbar").firstElementChild?.getAttribute("class")).toContain("motion-reduce:transition-none");
  });

  it("works from the keyboard with a visible focus ring", async () => {
    const user = userEvent.setup();
    const onStop = vi.fn();
    render(<SkillRunChecklist name="research" version="1.0" kind="skill" state="running" steps={[done, { id: "s2", title: "Research it", status: "running" }]} onStop={onStop} />);
    await user.tab();
    const stop = screen.getByRole("button", { name: "Stop" });
    expect(stop).toHaveFocus();
    expect(stop.className).toContain("focus-visible:ring-2");
    await user.keyboard("{Enter}");
    expect(onStop).toHaveBeenCalledOnce();
  });

  it("renders hostile titles and details as plain text only", () => {
    const { container } = render(
      <SkillRunChecklist
        name={HOSTILE}
        version="1.0"
        kind="skill"
        state="running"
        steps={[{ id: "s", title: HOSTILE, status: "running", detail: HOSTILE, outcome: null }]}
      />,
    );
    expect(container.querySelector("img, a, script, strong, em")).toBeNull();
    expect(screen.getAllByText((_, node) => node?.textContent === HOSTILE).length).toBeGreaterThan(0);
  });
});
