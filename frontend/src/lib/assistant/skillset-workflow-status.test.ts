import { expect, it } from "vitest";
import type { ChatMessage } from "./chat-types";
import { skillsetWorkflowState } from "./skillset-workflow-status";
const opening: ChatMessage = { id: "event", role: "event", content: "- Started a skill from the NyxBot template gallery.", timestamp: 1, status: "complete", turnId: "opening" };
const reply: ChatMessage = { id: "reply", role: "assistant", content: "Please share the source", timestamp: 2, status: "complete", turnId: "opening" };
it("matches an opening cancellation by turn ID and ignores a later stopped reply", () => {
  expect(skillsetWorkflowState("admitted", [opening, { ...reply, status: "stopped", errorCode: "cancelled" }], false)).toBe("cancelled");
  expect(skillsetWorkflowState("admitted", [opening, reply, { ...reply, id: "later", turnId: "later", status: "stopped", errorCode: "cancelled" }], false)).toBe("waiting");
  expect(skillsetWorkflowState("admitted", [{ ...reply, turnId: undefined, status: "stopped" }], false)).toBe("waiting");
  expect(skillsetWorkflowState("admitted", [opening, reply, { ...reply, id: "later-error", turnId: "later", status: "error", errorCode: "cancelled" }], false)).toBe("waiting");
});
it("working takes precedence over old cancellation, queued or failed state", () => {
  for (const launch of ["cancelled", "queued", "admitted"]) expect(skillsetWorkflowState(launch, [opening, { ...reply, status: "stopped", errorCode: "cancelled" }], true)).toBe("working");
  expect(skillsetWorkflowState("cancelled", [], false)).toBe("cancelled");
  expect(skillsetWorkflowState("admitted", [opening, reply, { ...reply, id: "failed", turnId: "later", status: "error" }], false)).toBe("failed");
});
