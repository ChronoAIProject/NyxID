# Engineering Delivery & Agent Workflow

## 1. Purpose

GitHub Projects is the shared source of truth for tracking engineering issues across development, staging QA, production release, and final acceptance.

This specification defines the delivery contract for NyxID contributors, agents, and the dispatcher. Configuring the live Project, implementing the runner, and connecting CI/CD handovers are separate rollout tasks; this document does not establish that those integrations are deployed.

The board uses six permanent lanes to show the delivery milestone reached by each issue. Operational activities and agent handovers are tracked through a separate **Workflow State** field, rather than additional lanes.

- **Status:** Where the issue is in the delivery lifecycle.
- **Workflow State:** What is happening now or what needs to happen next.
- **QA and UAT fields:** Verification and acceptance outcomes.
- **Rework fields:** High-level visibility into rework frequency and root cause.
- **Labels:** Issue classification, routing, and exceptions.

### NyxID Integration

Feature and fix PRs target `dev`. A merge into `dev` is followed by staging deployment and verification; an authorised release promotes a reviewed staging snapshot into `main`. Follow [Contributing](../CONTRIBUTING.md#development-workflow) for branch and review conventions and [Releasing to production](DEPLOYMENT.md#releasing-to-production) for the release procedure and required checks. The board records evidence from those processes and does not grant merge or deployment permission.

The field and option names below are the exact vocabulary for this workflow. Resolve live Project field and option IDs from the configured Project; do not assume that another board's names or IDs are interchangeable.

---

## 2. Kanban Board

`Todo` → `In Progress` → `Ready for Stg QA` → `Ready for Release` → `Ready for Prod QA` → `Done`

| Status (lane) | Meaning | Entry criteria |
| :--- | :--- | :--- |
| **Todo** | Main bucket of outstanding work. | Issue created or queued for development. |
| **In Progress** | Development, rework, code review, merging, and staging deployment are underway. | Developer or agent has claimed the issue. |
| **Ready for Stg QA** | Development is complete and the changes are available for staging acceptance testing. | Relevant PRs merged, staging deployment successful, and deployment health checks passed. |
| **Ready for Release** | Changes are cleared for production release and constitute a release candidate. | Staging QA passed or an authorised bypass was recorded. |
| **Ready for Prod QA** | Changes are deployed to production and require production verification and, where applicable, UAT. | Relevant changes successfully deployed to production. |
| **Done** | All required engineering and user acceptance activities are complete. | Production QA passed and UAT passed or is not required. |

A lane represents the last delivery milestone reached, not every activity performed within it. An issue remains in its lane until the next entry criteria are satisfied.

---

## 3. Workflow States

`Workflow State` is a single-select field. It provides a visible sub-status on each card and a machine-readable signal for agent dispatch.

| Status | Workflow State | Meaning / next action |
| :--- | :--- | :--- |
| Todo | `Needs Clarification` | Requirements or acceptance criteria need clarification. |
| Todo | `Ready for Pickup` | Issue is eligible for development. |
| In Progress | `Rework Needed` | Issue failed review, QA, or UAT and requires fixes before re-entering the pipeline. |
| In Progress | `Developing` | Developer or coding agent is implementing or fixing the changes. |
| In Progress | `PR Ready` | Pull request is available for code review. |
| In Progress | `PR Reviewing` | Code review is underway. |
| In Progress | `Merging` | Approved PR is awaiting or undergoing merge. |
| In Progress | `Deploying to Stg` | Relevant changes are being deployed to staging. |
| In Progress | `Stg Health Check` | Deployment health and basic smoke checks are underway. |
| Ready for Stg QA | `Awaiting QA` | Staging QA agent may pick up the issue. |
| Ready for Stg QA | `QA in Progress` | Staging acceptance testing is underway. |
| Ready for Stg QA | `Awaiting Bypass` | An authorised approver must decide whether to bypass staging QA. |
| Ready for Release | `Release Candidate` | Issue is cleared and eligible for an authorised release. |
| Ready for Release | `Scheduled for Release` | Issue is included in a planned release. |
| Ready for Release | `Deploying to Prod` | Relevant changes are being deployed to production. |
| Ready for Prod QA | `Awaiting QA` | Production QA agent may pick up the issue. |
| Ready for Prod QA | `QA in Progress` | Production verification is underway. |
| Ready for Prod QA | `Awaiting UAT` | Production QA passed; user acceptance is outstanding. |
| Ready for Prod QA | `UAT in Progress` | User acceptance testing is underway. |
| Ready for Prod QA | `Ready for Closure` | All required checks and acceptance activities have passed. |
| Done | `Completed` | Issue is fully accepted and closed. |

`Awaiting QA` and `QA in Progress` are deliberately reused. The combination of `Status` and `Workflow State` identifies whether the work relates to staging or production.

Deployment health checks establish that the deployed service is operational. QA establishes that the issue's acceptance criteria are satisfied. Passing one does not imply passing the other.

---

## 4. GitHub Project Fields

| Field | Type | Values / purpose |
| :--- | :--- | :--- |
| **Status** | Single select | The six Kanban lanes defined above. |
| **Workflow State** | Single select | Operational states defined in Section 3. |
| **Stg QA** | Single select | `Pending`, `Passed`, `Failed`, `Bypassed`. |
| **Prod QA** | Single select | `Pending`, `Passed`, `Failed`. |
| **UAT** | Single select | `Pending`, `Passed`, `Failed`, `Not Required`. |
| **Rework Count** | Number | Total number of times the issue was returned to `In Progress / Rework Needed` after review, QA, or UAT. Defaults to `0`. |
| **Last Rework Reason** | Single select | High-level category of the most recent rework: `Code Review`, `Stg QA Failure`, `Prod QA Failure`, `UAT Feedback`, `Requirements Gap`. |
| **Priority** | Single select | `P0`, `P1`, `P2`, `P3`. |
| **Assignees** | Native GitHub field | Accountable individuals. |
| **Labels** | Native GitHub field | Classification, routing, and exceptions. |

Display `Workflow State`, `Stg QA`, `Prod QA`, `UAT`, and `Rework Count` on the board cards. `Last Rework Reason`, `Priority`, `Assignees`, and `Labels` may also be displayed as needed.

### Example Cards

**Awaiting UAT:**

```text
Status: Ready for Prod QA
Workflow State: Awaiting UAT
Stg QA: Passed
Prod QA: Passed
UAT: Pending
Rework Count: 0
Priority: P1
```

This makes it immediately clear that engineering work and production verification have completed, but user acceptance remains outstanding. No additional UAT lane is required.

**Returned for Rework:**

```text
Status: In Progress
Workflow State: Rework Needed
Stg QA: Failed
Prod QA: Pending
UAT: Pending
Rework Count: 1
Last Rework Reason: Stg QA Failure
Priority: P1
```

---

## 5. Transition Rules

| From | To | Required gate | Responsible party |
| :--- | :--- | :--- | :--- |
| `Todo` | `In Progress` | Issue claimed; requirements sufficient to begin. | Developer / coding agent |
| `In Progress` | `Ready for Stg QA` | Relevant PRs merged, staging deployment and health checks successful. | CI/CD |
| `Ready for Stg QA` | `Ready for Release` | `Stg QA` = `Passed` or `Bypassed`. | QA agent / authorised approver |
| `Ready for Release` | `Ready for Prod QA` | Relevant release successfully deployed to production. | CI/CD |
| `Ready for Prod QA` | `Done` | `Prod QA` = `Passed` and `UAT` is either `Passed` or `Not Required`. | QA agent / user / automation |

### Additional Rules

- A merged PR alone does not constitute a successful staging deployment.
- Staging QA may only be bypassed with explicit approval and a recorded reason. Mark `Stg QA` as `Bypassed`, never `Passed`.
- Release eligibility does not imply permission to deploy. Production deployments must follow the applicable release approval process.
- Production QA is required. Staging bypass does not bypass production QA.
- UAT requirements must be explicitly established. An unset or pending `UAT` field must not be interpreted as `Not Required`.
- Where UAT is required, the issue remains in `Ready for Prod QA` after production QA passes, with `Workflow State` = `Awaiting UAT`.
- Close the GitHub issue only at `Done`. Never use issue-closing keywords in PR descriptions or commit messages; use `Refs #N` so merging into NyxID's default branch (`dev`) does not close the issue before acceptance. Project automations must not close issues or move them to `Done` on PR merge.

---

## 6. Agent Dispatch and Handover

Agents are dispatched using the combination of `Status` and `Workflow State`.

| Executor | Pickup Status | Pickup Workflow State | Successful handover |
| :--- | :--- | :--- | :--- |
| **Coding agent — initial work** | `Todo` | `Ready for Pickup` | `In Progress / PR Ready` after implementation and PR creation. |
| **Coding agent — rework** | `In Progress` | `Rework Needed` | `In Progress / PR Ready` after the fix and PR creation or update. |
| **PR review agent** | `In Progress` | `PR Ready` | `In Progress / Merging` after required review approval. |
| **Staging deployment automation** | `In Progress` | `Merging` | `Ready for Stg QA / Awaiting QA` after merge, deployment, and health checks. |
| **Staging QA agent** | `Ready for Stg QA` | `Awaiting QA` | `Ready for Release / Release Candidate`; `Stg QA` = `Passed`. |
| **Release automation** | `Ready for Release` | `Release Candidate` or `Scheduled for Release` | `Ready for Prod QA / Awaiting QA` after authorised production deployment. |
| **Production QA agent** | `Ready for Prod QA` | `Awaiting QA` | `Prod QA` = `Passed`; `Awaiting UAT` or `Ready for Closure`, depending on UAT requirements. |
| **UAT notification automation** | `Ready for Prod QA` | `Awaiting UAT` | Notify the relevant user; await explicit acceptance. |
| **Closure automation** | `Ready for Prod QA` | `Ready for Closure` | `Done / Completed` after validating all closure gates. |

Each row is an exact pickup pair. For example, `Todo / Rework Needed` is invalid. The PR review agent sets `PR Reviewing` while reviewing; staging deployment automation records `Deploying to Stg` and `Stg Health Check` before handing over. Coding agents complete applicable local checks before `PR Ready`; runtime changes require live local end-to-end verification, while documentation-only changes record that runtime verification is not applicable. Review approval and required checks apply to the current PR head.

### Agent Execution Contract

1. Discover eligible issues by polling the board or receiving a webhook.
2. Recheck the current `Status`, `Workflow State`, `Labels`, and required permissions.
3. Atomically claim the job in the runner's execution store to prevent duplicate execution.
4. Set the appropriate active workflow state (e.g., `Developing`, `QA in Progress`).
5. Execute the assigned work against the relevant repository, commit, and environment.
6. Record the result and supporting evidence, including PR, deployment, or test links where applicable.
7. Have the dispatcher validate the transition and update GitHub fields.
8. Release the claim and make the issue available for the next executor.

An agent completing its own work does not automatically mean the issue is `Done`. Each agent is responsible for its assigned gate only.

Claims bind the repository, issue and Project item, executor role, expected pickup pair, and relevant candidate or deployed revision. A lease identifies its owner and expiry; recovery reconciles unfinished side effects and posted evidence before retrying. An expired or replaced claim cannot publish a handover. GitHub field updates are not the atomic claim: the runner serialises execution in its store, re-reads live board state before a transition, and reconciles partial GitHub updates before another dispatch.

### Agent Instruction Discovery

Keep the critical closure guardrail and a link to this spec near the beginning of root [AGENTS.md](../AGENTS.md). [CLAUDE.md](../CLAUDE.md) imports that file. Keep detailed workflow rules here so they have one canonical source.

Every runner invocation includes the spec path, executor role, exact issue and Project item, current pickup pair, acceptance criteria, relevant PR/commit or deployed revision, and the permitted handover. It also includes applicable permissions and restrictions, the claim identity, and the evidence location. Coding tasks include their dedicated worktree path, expected branch, and sole writer. Agents read this spec before executing; a path inside `docs/` alone is not a dispatch contract.

The runner can include the role's relevant sections in the task prompt, together with the common transition, failure, and audit rules. For example:

```text
Read docs/engineering-delivery-workflow.md, especially Sections 5–8.
Role: Staging QA agent
Issue / Project item: <issue URL> / <item ID>
Claim: <claim ID and lease owner>
Pickup: Ready for Stg QA / Awaiting QA
Acceptance criteria and evidence: <issue criteria and evidence location>
Target: <staging URL and serving revision for every affected component>
Permissions and restrictions: <authorised tests and fixture constraints>
Pass: report evidence for Ready for Release / Release Candidate; Stg QA = Passed.
Failure or missing access: follow Section 7; do not claim a pass or close the issue.
The dispatcher validates and publishes the handover under the current claim.
```

### Execution Infrastructure

Start with a deterministic local runner polling GitHub Projects. LLM agents are invoked only when eligible work is available. The polling interval is configurable; 30 seconds is a reasonable starting point.

The runner should persist claims and execution results, recover interrupted jobs, and prevent duplicate dispatches. Multiple runners must share an atomic claiming mechanism. Webhooks can be introduced later without changing the workflow contract; periodic reconciliation should remain in place to recover missed events.

---

## 7. Exceptions, Failures, and Rework Tracking

Use labels for cross-cutting exceptions instead of introducing new lanes.

| Label | Meaning |
| :--- | :--- |
| `blocked` | Work cannot proceed due to an external dependency or environmental issue. |
| `needs-human` | Human decision or intervention required. |
| `changes-required` | Review or verification identified changes that need to be made. |
| `on-hold` | Work is intentionally paused. |

### Failure Handling

- **Code review fails:** Remain in `In Progress`; move to `Rework Needed`, increment `Rework Count`, set `Last Rework Reason` = `Code Review`, and post a rework summary comment.
- **Staging QA fails:** Mark `Stg QA` = `Failed` when an acceptance test fails. If code changes are required, return to `In Progress / Rework Needed`, increment `Rework Count`, set `Last Rework Reason` = `Stg QA Failure`, and post a rework summary comment. If only an environmental issue prevents verification, retain the current lane, keep `Stg QA` = `Pending`, mark it `blocked`, and **do not** increment `Rework Count`.
- **Deployment fails:** Remain in the current lane; record the failure and retry or escalate as appropriate. Do not increment `Rework Count` unless a code fix is required.
- **Production QA fails:** Mark `Prod QA` = `Failed`. Escalate or initiate rollback according to release procedures. If code changes are required, return to `In Progress / Rework Needed`, increment `Rework Count`, set `Last Rework Reason` = `Prod QA Failure`, and post a rework summary comment.
- **UAT fails:** Mark `UAT` = `Failed`. If a fix is required, return to `In Progress / Rework Needed`, increment `Rework Count`, set `Last Rework Reason` = `UAT Feedback` (or `Requirements Gap`), and post a rework summary comment. If clarification alone is needed, retain the current lane.
- `blocked`, `on-hold`, and `needs-human` issues must not be automatically dispatched until the relevant blocker or approval is resolved.

### In-Issue Rework Log

Every transition to `Rework Needed` must append a brief, standardized comment to the GitHub issue so the full rework history and high-level reasons remain readable inside the issue:

```markdown
### Rework #[N] — [Reason Category]
- **Failed Gate:** [PR Review | Stg QA | Prod QA | UAT]
- **Revision / PR:** [#123 / commit sha]
- **High-Level Reason:** [1–2 sentence summary of what failed and what must change]
```

Record each rework return once, keyed to the failed gate and revision in the execution store. Retried or reconciled writes reuse that record and comment; they do not increment `Rework Count` again for the same return.

### Rework Escalation Cap

If `Rework Count` reaches **3** (configurable), the dispatcher must automatically apply the `needs-human` label and pause automated coding pickup to prevent infinite agent rework loops.

### Evidence Invalidation

Verification outcomes apply to the relevant deployed revision. When a new fix or release invalidates previous evidence, reset the affected QA/UAT fields to `Pending` and repeat the required gates. Preserve historical evidence in issue comments or execution records.

---

## 8. Audit and Operational Safeguards

- Record PR links, deployed revision or release identifiers, test results, and acceptance evidence in the issue or linked records.
- Record who approved any QA bypass and why.
- Preserve the full history of rework cycles via standardized issue comments, while keeping `Rework Count` and `Last Rework Reason` updated as structured Project fields for filtering and metrics.
- Validate allowed `Status` and `Workflow State` combinations in the dispatcher. GitHub fields alone should not be treated as a workflow enforcement engine.
- Make transitions idempotent and reconcile partial updates before dispatching another agent.
- Keep the board as the human-facing delivery tracker; keep execution leases, retries, and detailed runtime logs in the runner's execution store.

---

## 9. Initial Setup Checklist

- [ ] Configure the six `Status` options and group the board by `Status`.
- [ ] Create the `Workflow State`, `Stg QA`, `Prod QA`, `UAT`, `Rework Count`, and `Last Rework Reason` fields, and initialise verification fields to `Pending` and `Rework Count` to `0`.
- [ ] Display `Workflow State`, verification fields, and `Rework Count` on board cards.
- [ ] Configure priority and exception labels as needed.
- [ ] Review built-in issue/PR automations and prevent premature closure.
- [ ] Define issue acceptance criteria and UAT requirements.
- [ ] Configure agent pickup rules, CI/CD handovers, and the rework escalation cap.
- [ ] Pass this spec and the executor's task contract on every runner invocation.
- [ ] Test the workflow with a sample issue, including a failed QA rework cycle and an approved staging bypass.
- [ ] Verify that concurrent dispatch, expired claims, partial field updates, blocked pickup, and the rework cap cannot advance an issue incorrectly.

---

## 10. Design Principle

Lanes show the delivery milestone reached. Workflow states coordinate the next action. QA and UAT fields show what has actually been verified. Rework fields and in-issue logs keep iteration history visible without bloating the board.

Keep the six lanes fixed. Extend agent capabilities and workflow states only when there is a genuine operational need.
