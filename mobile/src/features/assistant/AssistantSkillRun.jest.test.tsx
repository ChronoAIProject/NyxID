import { act, fireEvent, render, screen } from "@testing-library/react-native";
import { AccessibilityInfo, Platform } from "react-native";
import { AssistantSkillRun } from "./AssistantSkillRun";
import { skillRun } from "./assistantSkillTestRecords";
import type { SkillRun } from "./assistantSkillTypes";

jest.mock("@react-native-async-storage/async-storage", () =>
  require("@react-native-async-storage/async-storage/jest/async-storage-mock"),
);
jest.mock("../../theme/ThemeContext", () => {
  const { lightColors } = jest.requireActual("../../theme/mobileTheme");
  return { useTheme: () => ({ colors: lightColors, mode: "light" }) };
});
let mockReduced = false;
jest.mock("../../lib/accessibility/useReducedMotion", () => ({
  useReducedMotion: () => mockReduced,
}));

const HOSTILE = '<img src=x onerror="alert(1)"> **bold** [link](https://evil.example)';
const step = (run: SkillRun, id: string, fields: Partial<SkillRun["steps"][number]>) =>
  run.steps.map((row) => (row.id === id ? { ...row, ...fields } : row));

afterEach(() => {
  mockReduced = false;
  jest.useRealTimers();
});

describe("AssistantSkillRun", () => {
  it("marks the running step, keeps a finished step's final line and offers Stop", async () => {
    const onAction = jest.fn();
    await render(<AssistantSkillRun run={skillRun()} onAction={onAction} />);
    expect(screen.getByText("Running skill")).toBeTruthy();
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent(/^Step 2 of 3/);
    expect(screen.getByLabelText("Agree the question. Done. Agreed")).toBeTruthy();
    expect(screen.getByLabelText("Research it. Running. Reading 1 of 5")).toBeTruthy();
    expect(screen.getByLabelText("Open the issue. Not started")).toBeTruthy();
    expect(screen.getByRole("progressbar")).toHaveProp("accessibilityValue", { min: 0, max: 3, now: 1 });
    await fireEvent.press(screen.getByRole("button", { name: "Stop" }));
    expect(onAction).toHaveBeenCalledWith("stop");
    expect(screen.queryByRole("button", { name: "Resume" })).toBeNull();
  });

  it("points a waiting step at its action card or approval, and says what a connection link needs", async () => {
    const onShowWait = jest.fn();
    const waiting = (kind: string, id: string) => skillRun({
      state: "waiting",
      steps: step(skillRun(), "step-2", { state: "waiting", wait: { kind: kind as "acknowledgement", id } }),
    });
    const view = await render(<AssistantSkillRun run={waiting("acknowledgement", "ack-1")} onAction={jest.fn()} onShowWait={onShowWait} />);
    expect(screen.getByText("Waiting for you")).toBeTruthy();
    expect(screen.getByText("Waiting for you to decide the action card.")).toBeTruthy();
    await fireEvent.press(screen.getByRole("button", { name: "Show the action card" }));
    expect(onShowWait).toHaveBeenLastCalledWith("acknowledgement", "ack-1");
    await view.rerender(<AssistantSkillRun run={waiting("approval", "approval-1")} onAction={jest.fn()} onShowWait={onShowWait} />);
    await fireEvent.press(screen.getByRole("button", { name: "Show the approval" }));
    expect(onShowWait).toHaveBeenLastCalledWith("approval", "approval-1");
    await view.rerender(<AssistantSkillRun run={waiting("connect_link", "link-1")} onAction={jest.fn()} onShowWait={onShowWait} />);
    expect(screen.getByText("Waiting for you to finish the connection link.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Show the/ })).toBeNull();
  });

  it("shows paused, cancelled and failed runs with their outcome and the server's actions", async () => {
    const onAction = jest.fn();
    const view = await render(
      <AssistantSkillRun
        run={skillRun({ state: "paused", actions: { stop: true, resume: true, retry: false }, steps: step(skillRun(), "step-2", { state: "paused" }) })}
        onAction={onAction}
      />,
    );
    expect(screen.getByText("Paused")).toBeTruthy();
    await fireEvent.press(screen.getByRole("button", { name: "Resume" }));
    expect(onAction).toHaveBeenLastCalledWith("resume");
    await view.rerender(
      <AssistantSkillRun
        run={skillRun({
          state: "cancelled",
          actions: { stop: false, resume: false, retry: false },
          stale: "pin_changed",
          steps: step(skillRun(), "step-2", { state: "cancelled", outcome: { code: "pin_changed" } }),
        })}
        onAction={onAction}
      />,
    );
    expect(screen.getByText("Stopped")).toBeTruthy();
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Stopped at step 2 of 3");
    expect(screen.getAllByText("The agent now uses another version of this skill.")).toHaveLength(2);
    expect(screen.queryByRole("button")).toBeNull();
    await view.rerender(
      <AssistantSkillRun
        run={skillRun({
          state: "failed",
          actions: { stop: false, resume: false, retry: true },
          steps: step(skillRun(), "step-2", { state: "failed", detail: "Repository is archived", outcome: { code: "declined" } }),
        })}
        error="Couldn't reach NyxID. Try again."
        onAction={onAction}
      />,
    );
    expect(screen.getByText("Failed")).toBeTruthy();
    expect(screen.getByText("Repository is archived")).toBeTruthy();
    expect(screen.getByText("You declined what this step needed.")).toBeTruthy();
    expect(screen.getByRole("alert")).toHaveTextContent("Couldn't reach NyxID. Try again.");
    await fireEvent.press(screen.getByRole("button", { name: "Retry" }));
    expect(onAction).toHaveBeenLastCalledWith("retry");
  });

  it("says a queued Resume and disables actions while one is in flight", async () => {
    await render(
      <AssistantSkillRun
        run={skillRun({ state: "paused", resume_pending: true, actions: { stop: true, resume: false, retry: false }, steps: step(skillRun(), "step-2", { state: "paused" }) })}
        busy
        onAction={jest.fn()}
      />,
    );
    expect(screen.getByText("Queued. It continues as soon as the agent is free.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Stop" })).toBeDisabled();
  });

  it("announces step changes, never detail updates", async () => {
    const announce = jest.spyOn(AccessibilityInfo, "announceForAccessibility").mockImplementation(() => {});
    // The preset's shared mock keeps calls from earlier renders.
    announce.mockClear();
    const original = Platform.OS;
    Object.defineProperty(Platform, "OS", { configurable: true, get: () => "ios" });
    try {
      const view = await render(<AssistantSkillRun run={skillRun()} onAction={jest.fn()} />);
      expect(screen.getByTestId("skill-run-announcement", { includeHiddenElements: true })).toHaveTextContent(
        "research-to-github-issue: Step 2 of 3, Research it. Running.",
      );
      expect(announce).not.toHaveBeenCalled();
      await view.rerender(<AssistantSkillRun run={skillRun({ revision: 3, steps: step(skillRun(), "step-2", { detail: "Reading 4 of 5" }) })} onAction={jest.fn()} />);
      expect(announce).not.toHaveBeenCalled();
      const next = skillRun({ revision: 4, steps: skillRun().steps.map((row) => ({ ...row, state: row.id === "step-3" ? "running" : "done" })) });
      await view.rerender(<AssistantSkillRun run={next} onAction={jest.fn()} />);
      expect(announce).toHaveBeenCalledTimes(1);
      expect(announce).toHaveBeenLastCalledWith("research-to-github-issue: Step 3 of 3, Open the issue. Running.");
    } finally {
      Object.defineProperty(Platform, "OS", { configurable: true, get: () => original });
      announce.mockRestore();
    }
  });

  it("uses a still spinner when motion is reduced", async () => {
    const view = await render(<AssistantSkillRun run={skillRun()} onAction={jest.fn()} />);
    expect(screen.getByTestId("skill-step-spinner")).toBeTruthy();
    mockReduced = true;
    await view.rerender(<AssistantSkillRun run={skillRun({ revision: 3 })} onAction={jest.fn()} />);
    expect(screen.queryByTestId("skill-step-spinner")).toBeNull();
    expect(screen.getByTestId("skill-step-still")).toBeTruthy();
  });

  it("counts elapsed time from when the step last became running", async () => {
    jest.useFakeTimers({ now: Date.parse("2026-11-16T10:05:00Z") });
    const running = (since: string | null) => skillRun({ steps: step(skillRun(), "step-2", { running_since: since }) });
    const view = await render(<AssistantSkillRun run={running("2026-11-16T10:03:55Z")} onAction={jest.fn()} />);
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 1:05");
    await act(async () => {
      jest.advanceTimersByTime(2000);
    });
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 1:07");
    // After Resume the step became running again just now.
    await view.rerender(<AssistantSkillRun run={running("2026-11-16T10:05:01Z")} onAction={jest.fn()} />);
    expect(screen.getByTestId("skill-run-label")).toHaveTextContent("Step 2 of 3 · 0:01");
  });

  it("names the skill a step uses, visibly and in its label", async () => {
    await render(
      <AssistantSkillRun
        run={skillRun({ steps: step(skillRun(), "step-3", { uses: { skill_id: "g", name: "github-issues", version: "1.0" } }) })}
        onAction={jest.fn()}
      />,
    );
    expect(screen.getByText("github-issues")).toBeTruthy();
    expect(screen.getByLabelText("Open the issue. Not started. Uses github-issues")).toBeTruthy();
  });

  it("renders hostile titles and details as plain text", async () => {
    await render(
      <AssistantSkillRun
        run={skillRun({ skill: { ...skillRun().skill, name: HOSTILE }, steps: step(skillRun(), "step-2", { title: HOSTILE, detail: HOSTILE }) })}
        onAction={jest.fn()}
      />,
    );
    expect(screen.getAllByText(HOSTILE).length).toBeGreaterThan(1);
    expect(screen.queryByRole("link")).toBeNull();
  });
});
