import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Actor } from "@/schemas/assistant_workspaces";
import type { Candidate, Workflow, Version } from "@/schemas/workspace-contracts";

// Isolate interpolated labels and remove embedded direction controls from display text only.
export function isolate(value: string) {
  return "\u2068" + value.replace(/\p{Bidi_Control}/gu, "") + "\u2069";
}

export function choiceLabel(choice: string, template?: boolean) {
  return isolate(template ? words(choice) : choice);
}

export function other(value: string) {
  return t("Another kind · {{name}}", { name: isolate(value) });
}

export function nameOf(people: Candidate[], actor?: Actor) {
  if (!actor) return t("Unassigned");
  if (actor.type === "system") return t("System");
  const person = people.find(p => p.id === actor.id && p.type === actor.type);
  if (!person) return t("Name unavailable");
  return person.owner ? t("{{agent}}, owned by {{owner}}", { agent: isolate(person.name), owner: isolate(person.owner) }) : person.name;
}

export function status(value: string) {
  switch (value) {
    case "archived": return t("Archived");
    case "stale": return t("Superseded");
    case "working": return t("In progress");
    case "planned": return t("Planned");
    case "pending": return t("Pending");
    case "queued": return t("Queued");
    case "in_review": return t("Workflow in review");
    case "running": return t("Running");
    case "waiting": return t("Waiting");
    case "done": return t("Done");
    case "stopped": return t("Stopped");
    case "canceled": return t("Canceled");
    case "failed": return t("Failed");
    case "passed": return t("Passed");
    case "approved": return t("Approved");
    case "changes": return t("Workflow changes requested");
    case "chosen": return t("Decision made");
    case "submitted": return t("Submitted");
    case "refused": return t("Needs fixes before approval");
    case "built": return t("Ready for approval");
    default: return other(value);
  }
}

export function waiting(reason: string) {
  switch (reason) {
    case "blocked": return t("Another step must finish first.");
    case "capacity": return t("Waiting for capacity");
    case "limit": return t("A limit was reached.");
    case "unrouted": return t("Waiting for an assignment");
    case "not_before": return t("Waiting for the scheduled time");
    case "stopped": return t("Work is stopped.");
    case "person": return t("Waiting for a person");
    case "decision": return t("Waiting for a decision");
    case "place": return t("Waiting for a free place");
    default: return other(reason);
  }
}

export function summary(c: Pick<Workflow, "built_in">, v?: Version) {
  switch (c.built_in) {
    case "write_text": return t("Draft a text, review each revision and ask a person to approve the result.");
    case "chrono-harness-engineering": return t("Plan, build, test, review and merge a change, then confirm it where it runs.");
    default: return v?.outline.steps[0]
      ? t("Starts with {{step}}, then moves to the next step automatically.", { step: isolate(words(v.outline.steps[0].name)) })
      : t("Open to see the steps.");
  }
}

// Translate only known, exact sentences. Never interpret server strings as i18n keys.
export function words(value: string) {
  switch (value) {
    case "Write a text": return t("Write a text");
    case "Each new draft gets a fresh review.": return t("Each new draft gets a fresh review.");
    case "The writer cannot review their own draft.": return t("The writer cannot review their own draft.");
    case "Only the draft approved by a person can be the final text.": return t("Only the draft approved by a person can be the final text.");
    case "Tests must pass on the latest change before it can be merged.": return t("Tests must pass on the latest change before it can be merged.");
    case "Two independent reviews must approve that same change.": return t("Two independent reviews must approve that same change.");
    case "Each merge needs a person’s approval unless the safety check passes and approval was not requested.": return t("Each merge needs a person’s approval unless the safety check passes and approval was not requested.");
    case "The final checks and review must pass on the merged result.": return t("The final checks and review must pass on the merged result.");
    case "Ask before every merge?": return t("Ask before every merge?");
    case "Define the goal and plan the checks": return t("Define the goal and plan the checks");
    case "Merge the reviewed change": return t("Merge the reviewed change");
    case "Try the change on the test system": return t("Try the change on the test system");
    case "Build": return t("Build");
    case "Safe to merge alone?": return t("Safe to merge alone?");
    case "Repair": return t("Repair");
    case "Merge this change?": return t("Merge this change?");
    case "Check where it runs": return t("Check where it runs");
    case "Try it": return t("Try it");
    case "Ask what to do": return t("Ask what to do");
    case "If a person is needed or requested": return t("If a person is needed or requested");
    case "If safe to merge automatically": return t("If safe to merge automatically");
    case "Confirming": return t("Confirming");
    case "If both pass": return t("If both pass");
    case "If either fails": return t("If either fails");
    case "planner": return t("Planner");
    case "merger": return t("Merger");
    case "tester": return t("Tester");
    case "Make and revise the change": return t("Make and revise the change");
    case "Write and revise the text": return t("Write and revise the text");
    case "Review each new version": return t("Review each new version");
    case "Make the final decision": return t("Make the final decision");
    case "Repository address": return t("Repository address");
    case "Starting commit": return t("Starting commit");
    case "What should change?": return t("What should change?");
    case "What should the text cover?": return t("What should the text cover?");
    case "Who will read it?": return t("Who will read it?");
    case "Target word count": return t("Target word count");
    case "Include a short summary?": return t("Include a short summary?");
    case "Everyone": return t("Everyone");
    case "Team members": return t("Team members");
    case "Plan": return t("Workflow plan");
    case "Make the change": return t("Make the change");
    case "Write a draft": return t("Write a draft");
    case "Run tests": return t("Run tests");
    case "First review": return t("First review");
    case "Review the draft": return t("Review the draft");
    case "Second review": return t("Second review");
    case "Repair the change": return t("Repair the change");
    case "Revise the draft": return t("Revise the draft");
    case "Decide": return t("Decide");
    case "Approve": return t("Approve");
    case "Stop": return t("Stop");
    case "Merge": return t("Merge");
    case "Ask for help": return t("Ask for help");
    case "Planning": return t("Planning");
    case "Making the change": return t("Making the change");
    case "Drafting": return t("Drafting");
    case "Review": return t("Workflow review");
    case "If approved": return t("If approved");
    case "If changes are requested": return t("If changes are requested");
    case "At the revision limit": return t("At the revision limit");
    case "Revision": return t("Workflow revision");
    case "Decision": return t("Decision");
    case "If declined": return t("If declined");
    case "Merging": return t("Merging");
    case "Done": return t("Done");
    case "Stopped": return t("Stopped");
    case "approver": return t("Approver");
    case "writer": return t("Writer");
    case "builder": return t("Builder");
    case "second_reviewer": return t("Second reviewer");
    case "reviewer": return t("Workflow reviewer");
    default: return value;
  }
}
