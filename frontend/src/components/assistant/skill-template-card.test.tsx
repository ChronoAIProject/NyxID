import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { SkillTemplateCard, type SkillTemplateOutline } from "./skill-template-card";

const outline: SkillTemplateOutline = {
  overview: "I send one text message.\nThen I check delivery.\n\nIt is not for marketing blasts.",
  steps: [
    { id: "step-1", title: "Check the number", text: "International format only.", asks_you: true },
    { id: "step-2", title: "Send it", text: "From your Twilio number.", uses: { name: "sms-send-twilio", version: "1.0" } },
  ],
  needs: "a Twilio connection.",
  produces: "one SMS.",
};

describe("SkillTemplateCard", () => {
  it("renders the outline as written, with step tags and Needs and produces", () => {
    render(<SkillTemplateCard name="text-a-customer" version="1.2" kind="skill" outline={outline} onStart={vi.fn()} onDismiss={vi.fn()} />);
    expect(screen.getByText("I send one text message. Then I check delivery.")).toBeInTheDocument();
    expect(screen.getByText("It is not for marketing blasts.")).toBeInTheDocument();
    const steps = screen.getByRole("list", { name: "Steps" });
    expect(steps).toHaveTextContent("Check the number. International format only.");
    expect(steps).toHaveTextContent("Asks you");
    expect(steps).toHaveTextContent("Uses sms-send-twilio1.0");
    expect(screen.getByText("a Twilio connection.")).toBeInTheDocument();
    expect(screen.getByText("one SMS.")).toBeInTheDocument();
  });

  it("starts or dismisses from the card, and attaches first when needed", () => {
    const onStart = vi.fn();
    const onDismiss = vi.fn();
    render(<SkillTemplateCard name="front-desk" version="1.0" kind="skillset" members={["a", "b"]} outline={outline} needsAttach onStart={onStart} onDismiss={onDismiss} />);
    expect(screen.getByText("Skillset · 2 skills")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Add & start" }));
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(onStart).toHaveBeenCalledOnce();
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("cannot start a skill without an outline", () => {
    render(<SkillTemplateCard name="legacy" version="1.0" kind="skill" outline={null} onStart={vi.fn()} />);
    expect(screen.getByText(/has no NYX template outline/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
  });

  it.each([
    [{ kind: "person", name: "Ada Example" }, "By Ada Example", null],
    [{ kind: "organization", name: "Example Org" }, "By Example Org", null],
    [{ kind: "platform", name: "Platform Skills" }, "By Platform Skills", null],
    [{ kind: "platform", name: "Platform Skills", service: "cma", system_skill: true }, "By Platform Skills", "System skill for cma"],
    [{ kind: "agent", name: "NyxBot", agent: { id: "nyxbot", name: "NyxBot", kind: "nyxbot" } }, "Drafted by NyxBot", null],
  ] as const)("shows who wrote the skill (%o)", (author, line, badge) => {
    render(<SkillTemplateCard name="s" version="1.0" kind="skill" outline={outline} author={author} />);
    expect(screen.getByText(line)).toBeInTheDocument();
    if (badge) expect(screen.getByText(badge)).toBeInTheDocument();
    else expect(screen.queryByText(/System skill/)).not.toBeInTheDocument();
  });

  it("shows no author line without an author", () => {
    render(<SkillTemplateCard name="s" version="1.0" kind="skill" outline={outline} />);
    expect(screen.queryByText(/^By |^Drafted by /)).not.toBeInTheDocument();
  });

  it("replaces the buttons once started", () => {
    render(<SkillTemplateCard name="text-a-customer" version="1.2" kind="skill" outline={outline} started onStart={vi.fn()} />);
    expect(screen.getByRole("status")).toHaveTextContent("Started. Progress continues below.");
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});

const HOSTILE = '<img src=x onerror="alert(1)"> **bold** [link](https://evil.example) <script>alert(2)</script>';

describe("SkillTemplateCard states", () => {
  const base = { name: "research", version: "1.0", kind: "skill" as const, outline };

  it("shows a queued start and an attach waiting for its action card, without buttons", () => {
    const { rerender } = render(<SkillTemplateCard {...base} state="starting" onStart={vi.fn()} onDismiss={vi.fn()} />);
    expect(screen.getByText("Starting. It begins as soon as the agent is free.")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    rerender(<SkillTemplateCard {...base} state="attaching" needsAttach onStart={vi.fn()} />);
    expect(screen.getByText("Adding the skill to the agent. Decide its action card in this chat to start.")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("explains a stale card and offers Refresh and Not now until a refresh is asked for", () => {
    const onRefresh = vi.fn();
    const onDismiss = vi.fn();
    const { rerender } = render(
      <SkillTemplateCard {...base} state="stale" outcome="pin_changed" onRefresh={onRefresh} onDismiss={onDismiss} />,
    );
    expect(screen.getByText(/This suggestion is out of date\./)).toHaveTextContent(
      "This suggestion is out of date. The agent now uses another version of this skill.",
    );
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(onRefresh).toHaveBeenCalledOnce();
    expect(onDismiss).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
    rerender(<SkillTemplateCard {...base} state="stale" outcome="pin_removed" refreshPending onRefresh={onRefresh} />);
    expect(screen.getByText("You asked the agent for an updated suggestion.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Refresh" })).not.toBeInTheDocument();
    rerender(<SkillTemplateCard {...base} state="stale" outcome="never_heard_of_it" />);
    expect(screen.getByText(/out of date/)).toHaveTextContent("This suggestion can no longer start.");
  });

  it.each([
    ["dismissed", "Dismissed."],
    ["replaced", "Replaced by a newer suggestion."],
    ["unknown", "This suggestion can't be used in this version of NyxID."],
  ] as const)("shows a %s card briefly, without its steps", (state, line) => {
    render(<SkillTemplateCard {...base} state={state} compact={state !== "unknown" ? undefined : true} />);
    expect(screen.getByText(line)).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Steps" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("shows why an attempt ended on an open card, its reason, and the last answer or failure", () => {
    render(
      <SkillTemplateCard
        {...base}
        outcome="attach_declined"
        reason="You asked for one issue."
        notice="Another skill run is already open in this chat."
        error="This skill card is closed."
        onStart={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );
    expect(screen.getByText("Adding the skill was declined.")).toBeInTheDocument();
    expect(screen.getByText("You asked for one issue.")).toBeInTheDocument();
    expect(screen.getByText("Another skill run is already open in this chat.")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("This skill card is closed.");
  });

  it("disables its actions while one is in flight", () => {
    render(<SkillTemplateCard {...base} busy onStart={vi.fn()} onDismiss={vi.fn()} />);
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Not now" })).toBeDisabled();
  });

  it("works from the keyboard with a visible focus ring", async () => {
    const user = userEvent.setup();
    const onStart = vi.fn();
    const onDismiss = vi.fn();
    render(<SkillTemplateCard {...base} onStart={onStart} onDismiss={onDismiss} />);
    await user.tab();
    expect(screen.getByRole("button", { name: "Not now" })).toHaveFocus();
    await user.tab();
    const start = screen.getByRole("button", { name: "Start" });
    expect(start).toHaveFocus();
    expect(start.className).toContain("focus-visible:ring-2");
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    expect(onStart).toHaveBeenCalledTimes(2);
    expect(onDismiss).not.toHaveBeenCalled();
  });

  it("renders hostile skill text as plain text only", () => {
    const { container } = render(
      <SkillTemplateCard
        name={HOSTILE}
        version="1.0"
        kind="skill"
        reason={HOSTILE}
        outline={{ overview: HOSTILE, steps: [{ id: "s", title: HOSTILE, text: HOSTILE }], needs: HOSTILE, produces: HOSTILE }}
        onStart={vi.fn()}
      />,
    );
    expect(container.querySelector("img, a, script, strong, em")).toBeNull();
    expect(screen.getAllByText((_, node) => node?.textContent === HOSTILE).length).toBeGreaterThan(0);
  });
});
