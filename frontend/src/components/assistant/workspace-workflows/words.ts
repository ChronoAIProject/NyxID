import { translateUi as t } from "@/i18n/use-ui-translation";
import { candidateName, isolate } from "@/lib/assistant/workspace-labels";
import type { Actor } from "@/schemas/assistant_workspaces";
import type { Candidate, Graph, Step, Version } from "@/schemas/workspace-contracts";

export { candidateName, isolate };

export function choiceLabel(choice: string, template?: boolean) {
  return isolate(template ? words(choice) : choice);
}

export function other(value: string) {
  return t("Another kind · {{name}}", { name: isolate(value) });
}

export function nameOf(people: Candidate[], actor?: Actor & { role?: string }) {
  if (!actor) return t("Unassigned");
  if (actor.type === "system") return t("System");
  const person = people.find(p => p.id === actor.id && p.type === actor.type);
  const name = person ? candidateName(person) : t("Name unavailable");
  return actor.type === "department" && actor.role !== undefined
    ? t("Department {{department}}, role {{role}}", { department: isolate(name), role: isolate(actor.role) })
    : name;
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

export function outcome(step: Step) {
  if (step.state === "failed") return "failed";
  const e = step.evidence;
  if ((e?.kind === "check" || e?.kind === "review") && step.state !== "done" && step.state !== "stale") return;
  if (step.outcome === "failed" || step.outcome === "canceled") return step.outcome;
  if (e?.kind === "check" && (e.timed_out || !e.passed || e.exit_code !== 0 ||
      (step.subject?.commit && step.subject.commit !== e.commit))) return "failed";
  if (e?.kind === "review" && !e.approved) return "changes";
  return step.outcome;
}

export function currentTemplate(graph: Graph, step: Step, template?: boolean) {
  return template && (step.version ?? graph.contract.version) === graph.contract.version;
}

export function stepName(g: Graph, s: Step, template?: boolean) {
  const name = currentTemplate(g, s, template) ? words(s.name) : s.name;
  return t("{{number}}. {{step}}", { number: s.number, step: isolate(name) });
}

export function resultLabel(step: Step, result: string) {
  return result === "failed" && step.evidence?.kind === "check" && step.evidence.timed_out ? t("Stopped at the time limit") : status(result);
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

export function summary(key?: string, v?: Version) {
  switch (key) {
    case "write-a-text":
    case "write_text": return t("Draft a text, review each revision and ask a person to approve the result.");
    case "chrono-harness-engineering-v2":
    case "chrono-harness-engineering": return t("Plan, build, test, review and merge a change, then confirm it where it runs.");
    default: return v?.outline.steps[0]
      ? t("Starts with {{step}}, then moves to the next step automatically.", { step: isolate(v.outline.steps[0].name) })
      : t("Open to see the steps.");
  }
}

export function labels(template?: boolean) {
  return template ? words : (value: string) => value;
}

// Translate only known, exact sentences. Never interpret server strings as i18n keys.
export function words(value: string) {
  switch (value) {
    case "Show me the plan before building starts? Choose Yes to build it, request another plan or stop after the independent review.": return t("Show me the plan before building starts? Choose Yes to build it, request another plan or stop after the independent review.");
    case "Ask me before every merge? With Yes, you decide on each commit. With No, two checks determine whether you or a judge must decide.": return t("Ask me before every merge? With Yes, you decide on each commit. With No, two checks determine whether you or a judge must decide.");
    case "May a judge decide on other risks? Possible data deletion always comes to you, even when a check cannot tell. With Yes, a stuck run stops and returns the open points to whoever started it.": return t("May a judge decide on other risks? Possible data deletion always comes to you, even when a check cannot tell. With Yes, a stuck run stops and returns the open points to whoever started it.");
    case "Explain the cause or goal, what must stay true, what you will prove, what you will only test and what you assume. Give one observation that would show the plan is wrong. Change nothing.": return t("Explain the cause or goal, what must stay true, what you will prove, what you will only test and what you assume. Give one observation that would show the plan is wrong. Change nothing.");
    case "challenger": return t("challenger");
    case "Try to disprove the plan with concrete counterexamples. Trace an input, a different order of events or an old record. Report what breaks. Approve only a plan that survives.": return t("Try to disprove the plan with concrete counterexamples. Trace an input, a different order of events or an old record. Report what breaks. Approve only a plan that survives.");
    case "Build from the accepted plan. Return the change, its commit and the evidence for it. In a repair, address all findings of the round together and show what changed.": return t("Build from the accepted plan. Return the change, its commit and the evidence for it. In a repair, address all findings of the round together and show what changed.");
    case "Check the change against the goal, the accepted plan and the documents. Does the evidence hold? Give specific findings. After a repair, confirm the difference.": return t("Check the change against the goal, the accepted plan and the documents. Does the evidence hold? Give specific findings. After a repair, confirm the difference.");
    case "breaker": return t("breaker");
    case "Find an input, an order of events, a second server, an old stored record or a lost answer that breaks the change. Give a concrete example. After a repair, confirm the difference.": return t("Find an input, an order of events, a second server, an old stored record or a lost answer that breaks the change. Give a concrete example. After a repair, confirm the difference.");
    case "When asked, decide whether to build the plan or request another one. Decide on the exact commit before a merge. If the run gets stuck, you may be asked who takes over.": return t("When asked, decide whether to build the plan or request another one. Decide on the exact commit before a merge. If the run gets stuck, you may be asked who takes over.");
    case "Use the merged change on the test system as a person would, from the first click to the result. Say whether it meets the goal and report what goes wrong.": return t("Use the merged change on the test system as a person would, from the first click to the result. Say whether it meets the goal and report what goes wrong.");
    case "judge": return t("judge");
    case "Read the accepted plan, the exact commit, both reviews and both risk reports. Explain whether the remaining risk is acceptable. Approve only this commit. A refusal stops the run.": return t("Read the accepted plan, the exact commit, both reviews and both risk reports. Explain whether the remaining risk is acceptable. Approve only this commit. A refusal stops the run.");
    case "The cause or goal and the proposed change.": return t("The cause or goal and the proposed change.");
    case "What must stay true throughout the change.": return t("What must stay true throughout the change.");
    case "What the proofs will establish.": return t("What the proofs will establish.");
    case "What the tests alone will cover.": return t("What the tests alone will cover.");
    case "What the proofs and tests will have to assume.": return t("What the proofs and tests will have to assume.");
    case "One observation that would show the plan is wrong.": return t("One observation that would show the plan is wrong.");
    case "Challenge the plan": return t("Challenge the plan");
    case "Which test or proof failed before the change and how.": return t("Which test or proof failed before the change and how.");
    case "What is now proven, what is only tested and what remains an assumption.": return t("What is now proven, what is only tested and what remains an assumption.");
    case "Run proofs and check their counterexamples": return t("Run proofs and check their counterexamples");
    case "Check repository rules": return t("Check repository rules");
    case "Try to break the change": return t("Try to break the change");
    case "Check the risks of merging this commit": return t("Check the risks of merging this commit");
    case "Run all tests on the merged commit": return t("Run all tests on the merged commit");
    case "Shall we build this plan?": return t("Shall we build this plan?");
    case "Build it": return t("Build it");
    case "Plan again": return t("Plan again");
    case "May this commit be merged despite the risk?": return t("May this commit be merged despite the risk?");
    case "Rule out data deletion on this commit": return t("Rule out data deletion on this commit");
    case "Challenging the plan": return t("Challenging the plan");
    case "Testing the change and checking proofs and rules": return t("Testing the change and checking proofs and rules");
    case "Reviewing the change": return t("Reviewing the change");
    case "Checking for data loss and other risks": return t("Checking for data loss and other risks");
    case "Checking the merged commit": return t("Checking the merged commit");
    case "Waiting for the remaining answers": return t("Waiting for the remaining answers");
    case "Waiting for someone to take over": return t("Waiting for someone to take over");
    case "Waiting for a decision on the plan": return t("Waiting for a decision on the plan");
    case "Waiting for the judge": return t("Waiting for the judge");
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
    case "planner": return t("planner");
    case "merger": return t("merger");
    case "tester": return t("tester");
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
    case "approver": return t("approver");
    case "writer": return t("writer");
    case "builder": return t("builder");
    case "second_reviewer": return t("Second reviewer");
    case "reviewer": return t("reviewer");
    case "Start": return t("Start");
    case "What should the text say?": return t("What should the text say?");
    case "About how many words?": return t("About how many words?");
    case "Facts and sources that must be right": return t("Facts and sources that must be right");
    case "Writes and revises the text": return t("Writes and revises the text");
    case "reader": return t("reader");
    case "Reads every version and checks the facts": return t("Reads every version and checks the facts");
    case "Approves the text": return t("Approves the text");
    case "text": return t("text");
    case "Read the draft": return t("Read the draft");
    case "Approve the text": return t("Approve the text");
    case "I continue by hand": return t("I continue by hand");
    case "Writing": return t("Writing");
    case "Draft ready": return t("Draft ready");
    case "Writer could not finish the draft": return t("Writer could not finish the draft");
    case "Reviewing": return t("Reviewing");
    case "First or second review did not pass": return t("First or second review did not pass");
    case "Reader approves": return t("Reader approves");
    case "Third review did not pass": return t("Third review did not pass");
    case "Revising": return t("Revising");
    case "Revision ready": return t("Revision ready");
    case "Writer could not finish the revision": return t("Writer could not finish the revision");
    case "Awaiting approval": return t("Awaiting approval");
    case "Person approves": return t("Person approves");
    case "Approval refused or failed": return t("Approval refused or failed");
    case "Asking what to do": return t("Asking what to do");
    case "Either answer or a failed decision": return t("Either answer or a failed decision");
    case "Chrono Harness Engineering": return t("Chrono Harness Engineering");
    case "Describe the change, the expected result and how to test it.": return t("Describe the change, the expected result and how to test it.");
    case "Choose Yes to require a person to approve every merge. With No, only a passing safe check can skip the vote.": return t("Choose Yes to require a person to approve every merge. With No, only a passing safe check can skip the vote.");
    case "Find the cause or clear up the goal. Say what to change and how to check that it worked. Change nothing yourself.": return t("Find the cause or clear up the goal. Say what to change and how to check that it worked. Change nothing yourself.");
    case "Build the change from the plan. In a repair, deal with all findings of the round together and return the new commit. If a check or a review could not run and nothing needs a repair, return the same link and commit. The checks then start again.": return t("Build the change from the plan. In a repair, deal with all findings of the round together and return the new commit. If a check or a review could not run and nothing needs a repair, return the same link and commit. The checks then start again.");
    case "The first of the two reviewers checks the change against the goal and the plan. The second tries to break it. Name the file, the place and what goes wrong.": return t("The first of the two reviewers checks the change against the goal and the plan. The second tries to break it. Name the file, the place and what goes wrong.");
    case "Decide whether this version may be merged. If the run has to stop, say who takes over the rest.": return t("Decide whether this version may be merged. If the run has to stop, say who takes over the rest.");
    case "Merge exactly the approved version and report the merged commit. If it can no longer be merged as it is, say so and change nothing.": return t("Merge exactly the approved version and report the merged commit. If it can no longer be merged as it is, say so and change nothing.");
    case "Use the merged change on the test system the way a person would. Say whether the goal is reached and name everything that does not work.": return t("Use the merged change on the test system the way a person would. Say whether the goal is reached and name everything that does not work.");
    case "HTTPS link to the change for review.": return t("HTTPS link to the change for review.");
    case "Full ID of the commit to check and review.": return t("Full ID of the commit to check and review.");
    case "Check whether a person must approve": return t("Check whether a person must approve");
    case "Review the change": return t("Review the change");
    case "Full ID of the commit to check and review. It is a new one if you changed anything.": return t("Full ID of the commit to check and review. It is a new one if you changed anything.");
    case "Merge this change? No ends the run.": return t("Merge this change? No ends the run.");
    case "No": return t("No");
    case "Yes": return t("Yes");
    case "Full ID of the merged commit to try on the test system.": return t("Full ID of the merged commit to try on the test system.");
    case "Check the merged commit on the test system": return t("Check the merged commit on the test system");
    case "The run stops here. Who takes over the rest?": return t("The run stops here. Who takes over the rest?");
    case "Nobody": return t("Nobody");
    case "I take over": return t("I take over");
    case "Planning failed": return t("Planning failed");
    case "Building": return t("Building");
    case "Build failed": return t("Build failed");
    case "Testing and reviewing": return t("Testing and reviewing");
    case "Waiting for tests or reviews": return t("Waiting for tests or reviews");
    case "Tests passed, both reviewers approved and a vote is optional": return t("Tests passed, both reviewers approved and a vote is optional");
    case "Changes needed and a repair remains": return t("Changes needed and a repair remains");
    case "Tests passed, both reviewers approved and a vote is required": return t("Tests passed, both reviewers approved and a vote is required");
    case "Changes needed and no repair remains": return t("Changes needed and no repair remains");
    case "Checking whether a person must approve": return t("Checking whether a person must approve");
    case "Safe check did not pass": return t("Safe check did not pass");
    case "Safe check passed": return t("Safe check passed");
    case "Repairing": return t("Repairing");
    case "Repair failed": return t("Repair failed");
    case "Waiting for approval": return t("Waiting for approval");
    case "No or failed": return t("No or failed");
    case "Merge failed": return t("Merge failed");
    case "Trying it on the test system": return t("Trying it on the test system");
    case "Deployment passed and a tester must try it": return t("Deployment passed and a tester must try it");
    case "Deployment or the tester found a problem and a repair remains": return t("Deployment or the tester found a problem and a repair remains");
    case "Confirmation failed to run or no repair remains": return t("Confirmation failed to run or no repair remains");
    case "Deployment passed and the tester approved": return t("Deployment passed and the tester approved");
    case "Waiting for a decision": return t("Waiting for a decision");
    default: return value;
  }
}

// The two built-ins share IDs but prove different statements. A changed
// statement keeps its original wording until its summary has been reviewed.
export function promiseHeading(p: Version["promises"][number]) {
  switch (p.text) {
    case "After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders.":
      return p.id === "outline" && t("Each phase follows the outline and uses only allowed steps and roles.");
    case "Build follows an independent review accepting the latest plan and, if requested, your ‘Build it’ for that plan. There are at most two replans. Every repair follows that build.":
      return p.id === "plan_accepted" && t("Building requires an accepted plan, with at most two replans.");
    case "Every merge needs three passes and two independent approvals on this commit. Unless you say Yes for it, approval before every merge must be off, the data check must pass and either the risk check passes or an authorized independent judge approves this commit.":
      return p.id === "all_required" && t("Merging requires three checks, two independent reviews and a decision on risks.");
    case "Each repair links its result and the issued answers of the group that failed. Both stages share three repairs.":
      return p.id === "repairs" && t("Both stages share three repairs, each tied to the failed round.");
    case "We wait for the group. A problem uses a replan or repair if available. Failure to run costs no repair. Possible data loss always needs you. Other risks follow your choice. A stuck run stops or asks who takes over. Refused merges stop.":
      return p.id === "on_red" && t("Possible data loss always needs your decision.");
    case "Done names the latest merge, after both checks on it passed and a tester who neither built nor merged approved exactly that result.":
      return p.id === "confirmed" && t("The latest merge must pass both checks and an independent trial.");
    case "Each answer brings the run closer to its end. There are at most 62 answers and 63 orders.":
      return p.id === "progress" && t("The run takes at most 62 answers and 63 orders.");
    case "Every change of phase follows the outline, even on the final turn. Each step is allowed at that point, goes to the named role and refers only to earlier answers.":
      return p.id === "outline" && t("Each step follows the plan.");
    case "The run asks for a first draft exactly once, at the start.":
      return p.id === "start_order" && t("The run asks for one first draft at the start.");
    case "Every finished draft gets its own review. Earlier approvals do not carry over.":
      return p.id === "fresh_gate" && t("Every finished draft gets a fresh review.");
    case "Each revision request links to the draft and its review outcome. The writer can revise twice.":
      return p.id === "repairs" && t("The writer can revise twice using the draft and its review result.");
    case "If the reader approves, the draft goes to the approver. Otherwise the run requests a revision or, if none remain, asks a person what to do. A refusal or any answer to that last question ends the run without a result.":
      return p.id === "on_red" && t("A draft that fails review goes back for revision or to a person for help.");
    case "A successful run needs approval from a reader who did not write or revise any draft.":
      return p.id === "independent_reviews" && t("A reader who never wrote or revised a draft must approve the text.");
    case "The last answer before the run returns a draft is a person choosing “Approve” for that draft.":
      return p.id === "person_said_yes" && t("A person must approve the draft before it is handed over.");
    case "A successful run returns the latest draft.":
      return p.id === "right_result" && t("Only the latest draft can be the result.");
    case "Until the run ends, a step awaits an answer. Afterward nothing is open and no new step starts.":
      return p.id === "frontier" && t("There is always an answer pending until the run ends.");
    case "Each answer brings the run closer to its end. There are at most seven answers and eight orders, including the final order.":
      return p.id === "progress" && t("The run takes at most seven answers.");
    case "Each turn after the first stays in the same phase or moves to a listed successor, even on the final turn. Each order has an allowed step and role and refers only to earlier answers.":
      return p.id === "outline" && t("Each step follows the plan.");
    case "The first turn orders a plan for code or a draft for text. Code builds once on a successful plan.":
      return p.id === "start_order" && t("Work starts with a plan for code or a draft for text.");
    case "Each successful version starts a fresh gate. While checking, it tracks answers for that latest version.":
      return p.id === "fresh_gate" && t("Each successful version gets its own checks.");
    case "Each repair uses all findings from its failed gate. Both gates share a limit of 3 repairs.":
      return p.id === "repairs" && t("All findings go into each repair, with three repairs at most.");
    case "The gate waits for all answers. A red gate repairs or asks for help. A green gate follows the vote policy. Refusal or escalation stops the run.":
      return p.id === "on_red" && t("A failed round leads to a repair or a request for help.");
    case "Each merge depends only on the latest version with a passing check by the bound runner on that result.":
      return p.id === "test_before_merge" && t("Only the latest version can be merged, and it must pass its own test.");
    case "Each merge needs two distinct eligible reviewers. Done needs a tester who is neither a maker, repairer nor merger. No reviewer whose approval counts made or repaired an earlier version.":
      return p.id === "independent_reviews" && t("Every merge needs two different reviewers.");
    case "Done names the last successful merge order referring to the latest change, or the latest draft.":
      return p.id === "right_result" && t("The result is the last successful merge of the latest change or the latest draft.");
    case "Each answer lowers a nonnegative rank. The run takes at most 38 answers and 39 orders.":
      return p.id === "progress" && t("The run takes at most 38 answers.");
    case "Open turns have pending work. A terminal turn emits just one end order with nothing pending or following.":
      return p.id === "frontier" && t("There is always work pending until the run ends.");
    case "For each merge a person chose “Yes” for the latest change, or no vote was required, its gate was green and every safe check on it passed.":
      return p.id === "person_where_needed" && t("A merge can skip an optional vote only if the safety checks pass.");
    case "Done names the latest successful merge. The deployment check passed and a tester approved that exact result. The tester cannot be a maker, repairer or merger.":
      return p.id === "confirmed" && t("To finish, the merged version must pass the deployment check and a tester must approve it.");
  }
}
