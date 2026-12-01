import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { assistantGroupSchema } from "@/schemas/assistant-nyxagent";
import type { GroupTask } from "@/schemas/group-task";
import { GroupDeadlineTasks } from "./group-deadline-tasks";

const calls = vi.hoisted(() => ({ create: vi.fn(), update: vi.fn(), data: [] as GroupTask[] }));
vi.mock("@/hooks/use-nyxbot-groups", () => ({
  useNyxBotGroupTasks: () => ({ data: calls.data }),
  useCreateGroupTask: () => ({ mutateAsync: calls.create }),
  useUpdateGroupTask: () => ({ mutate: calls.update, mutateAsync: calls.update }),
}));

const group = assistantGroupSchema.parse({
  id: "crew", name: "Editorial crew", lead_agent_id: "lead", created_at: "2026-11-29T00:00:00Z",
  members: [
    { id: "lead", name: "NyxBot", kind: "nyxbot" },
    { id: "editor", name: "Editor", kind: "specialist" },
  ],
});
const deadline = "2026-11-30T04:00:00Z";
const task: GroupTask = {
  id: "task", group_id: group.id, coordinator_agent_id: "lead", reviewer_agent_id: "lead",
  assignees: [{ agent_id: "editor", delivery_message_id: null }], deliverables: ["Brief"],
  completion_criteria: "Approved consolidated result", due_at: deadline, timezone: "Asia/Singapore",
  status: "assigned", source_message_id: "source", review_message_id: null,
  deadline_checked_at: null, deadline_disposition: null, updated_at: deadline,
  terminal_actor: null, terminal_message_id: null,
};

function show() {
  return render(<GroupDeadlineTasks group={group} eligibleMembers={group.members} onClose={() => {}} />);
}

beforeEach(() => { vi.clearAllMocks(); calls.data = []; });

it("sends a reviewed contract and retries the same creation after losing a response", async () => {
  calls.create.mockRejectedValueOnce(new Error("Response lost")).mockResolvedValueOnce(task);
  show();
  fireEvent.click(screen.getByRole("button", { name: "Create group task" }));
  fireEvent.change(screen.getByLabelText("Deliverables (one per line)"), { target: { value: "Brief\nSources" } });
  fireEvent.change(screen.getByLabelText("Completion criteria"), { target: { value: "Approve final brief" } });
  fireEvent.click(screen.getByRole("checkbox", { name: "Editor" }));
  expect(screen.queryByRole("option", { name: "Editor" })).toBeNull();
  fireEvent.change(screen.getByRole("combobox"), { target: { value: "lead" } });
  fireEvent.change(screen.getByLabelText(/^Deadline \(/), { target: { value: "2026-11-30T12:00" } });
  fireEvent.click(screen.getByRole("button", { name: "Create group task" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Response lost");
  fireEvent.click(screen.getByRole("button", { name: "Create group task" }));
  await waitFor(() => expect(calls.create).toHaveBeenCalledTimes(2));
  expect(calls.create.mock.calls[0]?.[0]).toMatchObject({
    assignee_agent_ids: ["editor"], reviewer_agent_id: "lead", deliverables: ["Brief", "Sources"],
    completion_criteria: "Approve final brief", request_id: expect.any(String),
  });
  expect(calls.create.mock.calls[0]).toEqual(calls.create.mock.calls[1]);
});

it("shows pending delivery, edit and cancellation while the group is quiet", async () => {
  calls.data = [task];
  show();
  expect(screen.getByText("Waiting for deliveries")).toBeVisible();
  expect(screen.getByText("Editor · Delivery pending")).toBeVisible();
  expect(screen.getByText("One deadline check scheduled")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Edit deadline" }));
  fireEvent.change(screen.getByLabelText("Deadline (Asia/Singapore)"), { target: { value: "2026-11-30T12:15" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(calls.update).toHaveBeenCalledWith({ due_at: "2026-11-30T04:15:00.000Z", timezone: "Asia/Singapore" }));
  fireEvent.click(screen.getByRole("button", { name: "Cancel task" }));
  expect(calls.update).toHaveBeenCalledWith({ action: "cancel" });
});

it("displays reviewed completion and a refused deadline wake distinctly", () => {
  calls.data = [{ ...task, status: "completed", terminal_actor: "reviewer", review_message_id: "approved" },
    { ...task, id: "stalled", status: "stalled", deadline_checked_at: deadline, deadline_disposition: "budget_exhausted" }];
  show();
  expect(screen.getByText("Open tasks · 1")).toBeVisible();
  expect(screen.getByText("Review approved")).toBeVisible();
  expect(screen.getByText("No further deadline check")).toBeVisible();
  expect(screen.getByText("Stalled")).toBeVisible();
  expect(screen.getByText("Deadline check reached the budget limit")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Edit deadline" })).toBeNull();
});
