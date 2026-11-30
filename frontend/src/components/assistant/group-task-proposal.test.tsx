import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { groupTaskProposalSchema } from "@/schemas/group-task";
import { GroupTaskProposalCard } from "./group-task-proposal";

const mutation = vi.hoisted(() => ({ decide: vi.fn() }));
vi.mock("@/hooks/use-nyxbot-groups", () => ({
  useDecideGroupTaskProposal: () => ({ mutateAsync: mutation.decide, isPending: false, error: null }),
}));
const proposal = groupTaskProposalSchema.parse({
  id: "proposal", intent_digest: "immutable-intent", can_approve: true, unavailable_reason: null,
  assignees: [{ id: "writer", name: "Writer" }, { id: "researcher", name: "Researcher" }],
  reviewer: { id: "reviewer", name: "Independent reviewer" },
  deliverables: ["Full draft\nincluding the source appendix", "Rollout and rollback checklist"],
  completion_criteria: "Independently verify every source and all three release checks.",
  due_at: "2026-12-04T04:00:00Z", timezone: "Asia/Singapore",
  status: "pending", task_id: null, created_at: "2026-11-30T00:00:00Z", decided_at: null,
});
beforeEach(() => vi.clearAllMocks());

it("shows the full actionable contract immediately and starts with the exact stored identity", async () => {
  mutation.decide.mockResolvedValue({ ...proposal, status: "approved", task_id: "task", can_approve: false });
  render(<GroupTaskProposalCard groupId="group" sourceMessageId="source" proposal={proposal} />);
  expect(screen.getByText("Writer")).toBeVisible();
  expect(screen.getByText("Researcher")).toBeVisible();
  expect(screen.getByText("Independent reviewer")).toBeVisible();
  expect(screen.getByText(/Full draft/)).toHaveTextContent("including the source appendix");
  expect(screen.getByText(proposal.completion_criteria)).toBeVisible();
  expect(screen.getByText(/Asia\/Singapore/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Dismiss" })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Approve and start" }));
  await waitFor(() => expect(mutation.decide).toHaveBeenCalledWith({ proposal_id: "proposal", intent_digest: "immutable-intent", action: "approve" }));
  expect(await screen.findByRole("status")).toHaveTextContent("Task started");
  expect(screen.queryByText("One deadline check scheduled")).toBeNull();
  expect(screen.queryByRole("button", { name: "Approve and start" })).toBeNull();
});

it("dismisses without starting and keeps that persisted decision on reload", async () => {
  const dismissed = { ...proposal, status: "dismissed" as const, can_approve: false };
  mutation.decide.mockResolvedValue(dismissed);
  const view = render(<GroupTaskProposalCard groupId="group" sourceMessageId="source" proposal={proposal} />);
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(await screen.findByRole("status")).toHaveTextContent("Dismissed · No task started");
  expect(mutation.decide).toHaveBeenCalledWith({ proposal_id: proposal.id, intent_digest: proposal.intent_digest, action: "dismiss" });
  view.unmount();
  render(<GroupTaskProposalCard groupId="group" sourceMessageId="source" proposal={dismissed} />);
  expect(screen.queryByRole("button")).toBeNull();
});

it("uses server stale-deadline facts to withhold approval while allowing dismissal", () => {
  render(<GroupTaskProposalCard groupId="group" sourceMessageId="source" proposal={{ ...proposal, can_approve: false, unavailable_reason: "deadline_passed" }} />);
  expect(screen.getByText("This deadline has passed. Dismiss this proposal and request a new deadline.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Approve and start" })).toBeNull();
  expect(screen.getByRole("button", { name: "Dismiss" })).toBeVisible();
  expect(mutation.decide).not.toHaveBeenCalled();
});
