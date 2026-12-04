import { fireEvent, render, screen } from "@testing-library/react-native";
import { AssistantSkillCard } from "./AssistantSkillCard";
import { AssistantSkillProposal } from "./AssistantSkillProposal";
import { skillCard } from "./assistantSkillTestRecords";

jest.mock("@react-native-async-storage/async-storage", () =>
  require("@react-native-async-storage/async-storage/jest/async-storage-mock"),
);
jest.mock("../../theme/ThemeContext", () => {
  const { lightColors } = jest.requireActual("../../theme/mobileTheme");
  return { useTheme: () => ({ colors: lightColors, mode: "light" }) };
});

const HOSTILE = '<img src=x onerror="alert(1)"> **bold** [link](https://evil.example)';
const noPress = { notices: {}, errors: {} };

describe("AssistantSkillCard", () => {
  it("shows the outline as written and starts or dismisses from the card", async () => {
    const onAction = jest.fn();
    await render(<AssistantSkillCard card={skillCard()} label="Suggested skill" onAction={onAction} />);
    expect(screen.getByText("Give me a topic; you get one issue.")).toBeTruthy();
    expect(screen.getByLabelText("1. Agree the question. I restate it. Asks you")).toBeTruthy();
    expect(screen.getByLabelText("2. Research it. I read pages. Uses github-issues")).toBeTruthy();
    expect(screen.getByText("Needs: a GitHub connection.")).toBeTruthy();
    await fireEvent.press(screen.getByRole("button", { name: "Start" }));
    await fireEvent.press(screen.getByRole("button", { name: "Not now" }));
    expect(onAction.mock.calls).toEqual([["start"], ["dismiss"]]);
  });

  it("offers Add & start for a skill that is not attached yet", async () => {
    await render(<AssistantSkillCard card={skillCard({ start_mode: "add_and_start" })} label="Suggested skill" onAction={jest.fn()} />);
    expect(screen.getByRole("button", { name: "Add & start" })).toBeTruthy();
  });

  it("withholds Start while another skill starts or runs, and says why", async () => {
    await render(
      <AssistantSkillCard
        card={skillCard({ start_blocked: "run_open", actions: { start: false, dismiss: true, refresh: false } })}
        label="Suggested skill"
        onAction={jest.fn()}
      />,
    );
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
    expect(screen.getByText("Finish or stop the current skill first.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Not now" })).toBeEnabled();
  });

  it.each([
    ["starting", "Starting. It begins as soon as the agent is free."],
    ["attaching", "Adding the skill to the agent. Decide its action card in this chat to start."],
    ["started", "Started. Progress continues below."],
    ["dismissed", "Dismissed."],
    ["replaced", "Replaced by a newer suggestion."],
    ["unknown", "This suggestion can't be used in this version of NyxID."],
  ] as const)("shows a %s card without actions", async (status, line) => {
    await render(<AssistantSkillCard card={skillCard({ status, actions: { start: false, dismiss: false, refresh: false } })} label="Suggested skill" onAction={jest.fn()} />);
    expect(screen.getByText(line)).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("explains a stale card and offers Refresh until it was asked for", async () => {
    const onAction = jest.fn();
    const stale = skillCard({ status: "stale", outcome: "pin_changed", start_mode: null, actions: { start: false, dismiss: true, refresh: true } });
    const view = await render(<AssistantSkillCard card={stale} label="Suggested skill" onAction={onAction} />);
    expect(screen.getByText("This suggestion is out of date. The agent now uses another version of this skill.")).toBeTruthy();
    await fireEvent.press(screen.getByRole("button", { name: "Refresh" }));
    expect(onAction).toHaveBeenCalledWith("refresh");
    await view.rerender(
      <AssistantSkillCard card={{ ...stale, refresh_pending: true, actions: { ...stale.actions, refresh: false } }} label="Suggested skill" onAction={onAction} />,
    );
    expect(screen.getByText("You asked the agent for an updated suggestion.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });

  it("shows why an attempt ended, the last answer and a failure as an alert, and disables while busy", async () => {
    await render(
      <AssistantSkillCard
        card={skillCard({ outcome: "attach_declined" })}
        label="Suggested skill"
        busy
        notice="This chat has too much queued work right now. Try again once the agent has caught up."
        error="This skill card is closed."
        onAction={jest.fn()}
      />,
    );
    expect(screen.getByText("Adding the skill was declined.")).toBeTruthy();
    expect(screen.getByText("This chat has too much queued work right now. Try again once the agent has caught up.")).toBeTruthy();
    expect(screen.getByRole("alert")).toHaveTextContent("This skill card is closed.");
    expect(screen.getByRole("button", { name: "Not now" })).toBeDisabled();
  });

  it("renders hostile skill text as plain text", async () => {
    await render(
      <AssistantSkillCard
        card={skillCard({
          reason: HOSTILE,
          skill: { ...skillCard().skill, name: HOSTILE },
          outline: { overview: HOSTILE, steps: [{ id: "s", title: HOSTILE, text: HOSTILE, uses: null, asks_you: false }], needs: null, produces: null },
        })}
        label="Suggested skill"
        onAction={jest.fn()}
      />,
    );
    expect(screen.getAllByText(HOSTILE).length).toBeGreaterThan(1);
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.queryByRole("image")).toBeNull();
  });
});

describe("AssistantSkillProposal", () => {
  it("shows the main card in full and at most two alternatives that expand to their outline", async () => {
    const onAction = jest.fn();
    await render(
      <AssistantSkillProposal
        cards={[
          skillCard({ id: "alt-2", role: "alternative", position: 2, skill: { ...skillCard().skill, name: "second-option" } }),
          skillCard(),
          skillCard({ id: "alt-1", role: "alternative", position: 1, skill: { ...skillCard().skill, name: "first-option" } }),
          skillCard({ id: "alt-3", role: "alternative", position: 3, skill: { ...skillCard().skill, name: "never-shown" } }),
        ]}
        press={noPress}
        onAction={onAction}
      />,
    );
    expect(screen.getByText("Suggested skill")).toBeTruthy();
    expect(screen.getAllByText("Another option")).toHaveLength(2);
    expect(screen.queryByText(/never-shown/)).toBeNull();
    expect(screen.getAllByLabelText("Steps")).toHaveLength(1);
    const toggles = screen.getAllByRole("button", { name: "Show what it does" });
    expect(toggles).toHaveLength(2);
    expect(toggles[0]).toHaveProp("accessibilityState", { expanded: false });
    await fireEvent.press(toggles[0]!);
    expect(screen.getByRole("button", { name: "Hide what it does" })).toHaveProp("accessibilityState", { expanded: true });
    expect(screen.getAllByLabelText("Steps")).toHaveLength(2);
    await fireEvent.press(screen.getAllByRole("button", { name: "Start" })[1]!);
    expect(onAction).toHaveBeenCalledWith(expect.objectContaining({ id: "alt-1" }), "start");
  });

  it("shows a press's answer and failure on its own card, and holds the others while one runs", async () => {
    await render(
      <AssistantSkillProposal
        cards={[skillCard(), skillCard({ id: "alt", role: "alternative", position: 1 })]}
        press={{ busyId: "card-1", notices: {}, errors: { alt: "This skill card is closed." } }}
        onAction={jest.fn()}
      />,
    );
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    for (const button of screen.getAllByRole("button", { name: "Not now" })) expect(button).toBeDisabled();
  });
});
