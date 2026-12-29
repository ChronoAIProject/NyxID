import { expect, it } from "vitest";
import "@/i18n";
import { agentAskLine, workspaceDate } from "./workspace-question";

const ask = {
  kind: "question", created_at: "2026-12-24T00:00:00Z", escalates_at: "2026-12-24T00:30:00Z",
  from: { type: "member", id: "sender" },
};
const contact = { id: "contact", name: "Taylor" };
const since = "Asked a question about KSF-7 · since " + workspaceDate(ask.created_at);
const at = workspaceDate(ask.escalates_at);
const after = (minutes: number) => Date.parse(ask.created_at) + minutes * 60_000;

it("shows the next step only after ten minutes and before the deadline", () => {
  for (const minutes of [9, 10, 30, 31]) {
    expect(agentAskLine(ask, "KSF-7", contact, after(minutes))).toBe(since);
  }
  expect(agentAskLine({ ...ask, escalates_at: undefined }, "KSF-7", contact, after(11))).toBe(since);
  expect(agentAskLine(ask, "KSF-7", contact, after(11))).toBe(since + " · Moves to Taylor at " + at);
  expect(agentAskLine(ask, "KSF-7", undefined, after(11))).toBe(since + " · Moves on at " + at);
  expect(agentAskLine(ask, "KSF-7", { id: "sender" }, after(11))).toBe(since + " · Ends at " + at + " if nobody answers");
});

it.each([
  ["review", "Asked to review a work item"],
  ["question", "Asked a question about a work item"],
  ["routing", "Asked about a work item"],
  ["unfamiliar", "Asked about a work item"],
])("keeps the %s request readable without a loaded item or times", (kind, expected) => {
  expect(agentAskLine({ kind }, undefined, undefined, after(11))).toBe(expected);
});
