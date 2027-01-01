import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { isSpecialistRequest, workspaceRequest } from "@/schemas/workspace-request";
import { RequestEntry } from "./workspace-request-entry";
import { localStart } from "./workspace-recurrence";

afterEach(cleanup);

function show(entry: Record<string, unknown>) {
  const review = workspaceRequest.parse({
    id: "approval", status: "waiting", expires_at: "2030-01-01T00:00:00Z",
    requester: { kind: "agent_key", id: "key", name: "Planner" },
    requests: [{ status: "not_sent", workspace_id: "office", workspace_name: "Office", ...entry }],
  });
  const [entryToShow] = review.requests;
  if (!entryToShow || isSpecialistRequest(entryToShow)) throw new Error("Expected a setup entry");
  return render(<RequestEntry entry={entryToShow} number={1} />);
}

it("explains the coordinator’s access, replacement and default limits", () => {
  show({
    operation: "updateWorkspace", coordinator_name: "Reporter", current_coordinator: "old", current_coordinator_name: "Editor",
    current_limits: { max_depth: 4, max_children: 10 }, default_limits: ["max_depth"],
    body: { coordinator: "new", coordinator_reads_all: true, limits: { max_depth: 2, max_children: 5 } },
  });
  expect(screen.getByText(/Reporter replaces Editor/)).toBeVisible();
  expect(screen.getByText("The coordinator and the service that runs it can read all work in this workspace.")).toBeVisible();
  expect(screen.getByText("From 4 (default) to 2")).toBeVisible();
  expect(screen.getByText("From 10 to 5")).toBeVisible();
});

it("states when the workspace will have no coordinator", () => {
  show({ operation: "updateWorkspace", body: { coordinator: null } });
  expect(screen.getByText("The workspace will have no coordinator.")).toBeVisible();
});

const source = { type: "schedule", cron: "0 9 * * *", time_zone: "Asia/Singapore" };
const template = { title: "Report", goal: "Summarize the day", assignee: { type: "agent", id: "reporter" } };

it("shows what starts, who gets it and the server instant in local time", () => {
  const next = "2030-01-01T01:00:00Z";
  show({
    operation: "createTrigger", assignee_name: "Reporter", next_start: next,
    body: { name: "Daily report", source, template },
  });
  for (const text of ["Report", "Summarize the day", "Reporter", "Asia/Singapore", localStart(next)]) {
    expect(screen.getByText(text)).toBeVisible();
  }
  expect(screen.getByText(/Every day at 09:00/)).toBeVisible();
});

it("compares schedule changes and keeps unfamiliar template values visible", () => {
  show({
    operation: "updateTrigger", trigger_id: "weekly", trigger_name: "Weekly",
    current: { enabled: true, source: { ...source, cron: "0 8 * * *" }, template },
    body: { name: "Daily", enabled: false, source, template: { ...template, title: "Summary", future: "extra" } },
  });
  for (const text of ["From Weekly to Daily", "From On to Off", "Report", "Summary", "future"]) {
    expect(screen.getByText(text)).toBeVisible();
  }
  expect(screen.getByText(/Every day at 08:00/)).toBeVisible();
  expect(screen.getByText(/Every day at 09:00/)).toBeVisible();
  expect(screen.getByText(/extra/)).toBeVisible();
});

it("names the sign-in key, assignment access and permissions", () => {
  show({
    operation: "createAgent", key_name: "Report key",
    body: { key_id: "key", agent: { name: "Reporter", description: "Writes reports", owner: { type: "person", id: "me" },
      access: "workspace", scopes: ["work_perform", "work_create"] } },
  });
  for (const text of ["Reporter", "Writes reports", "Signs in with this agent key", "Report key",
    "Everyone in this workspace", "Create top-level work."]) {
    expect(screen.getByText(text)).toBeVisible();
  }
});
