import { translateUi as t } from "@/i18n/use-ui-translation";

export function workspaceLimit(code: string) {
  switch (code) {
    case "limit_spend_ceiling": return t("The spending limit for this period is too high. Choose a lower amount.");
    case "limit_depth": return t("The plan reached its depth limit.");
    case "limit_children": return t("This work item has too many direct parts.");
    case "limit_descendants": return t("The plan reached its limit on work items.");
    case "limit_handoffs": return t("The handoff limit was reached.");
    case "limit_revisions": return t("The revision limit was reached.");
    case "limit_attempts": return t("The attempt limit was reached.");
    case "limit_returns": return t("The return limit was reached.");
    case "limit_unclaimed": return t("No one picked up this work.");
    case "limit_runs_per_period": return t("The run limit for this period was reached.");
    case "limit_spend_per_period": return t("The spending limit for this period was reached.");
    case "limit_spend_per_root": return t("The spending limit for this work was reached.");
    case "limit_messages": return t("Agents have sent all the messages allowed for this goal.");
    case "limit_asks": return t("Agents have asked all the questions allowed for this goal.");
    case "limit_open_asks": return t("Too many questions are open. Answer or withdraw one first.");
    case "limit_follow_ups": return t("This goal has reached its limit on follow-up work.");
    case "limit_requests_per_workspace": return t("Too many requests to this workspace. Try again later.");
    case "limit_requests_per_caller": return t("You sent too many requests. Try again later.");
    case "limit_requests_per_deployment": return t("The workspace service is busy. Try again later.");
    case "limit_requests_per_trigger": return t("This trigger received too many requests. Try again later.");
    case "limit_open_streams": return t("Too many live connections are open. Close one first.");
    case "limit_workspaces_per_owner": return t("This owner has reached the limit on active workspaces. Archive one first.");
    case "limit_runtimes_per_person": return t("You have reached the limit on private runners.");
    case "limit_agents_per_workspace": return t("This workspace has reached its agent limit. Archive an agent first.");
    case "limit_members_per_workspace": return t("This workspace has reached its member limit.");
    case "limit_departments_per_workspace": return t("This workspace has reached its department limit. Archive a department first.");
    case "limit_projects_per_workspace": return t("This workspace has reached its project limit. Archive a project first.");
    case "limit_invitations_per_workspace": return t("This workspace has 50 open invitation links. Revoke one or wait for one to expire.");
    case "limit_triggers_per_workspace": return t("This workspace has 200 triggers. Delete one first.");
    case "limit_comments_per_work_item": return t("This work item has reached its limit of 10,000 comments.");
    case "limit_artifacts_per_work_item": return t("This work item has reached its limit of 1,000 artifacts.");
    case "limit_blockers_per_work_item": return t("This work already depends on 50 items. Remove a dependency first.");
    case "limit_keys_per_agent": return t("This agent already has 10 keys. Remove a key first.");
    case "limit_signing_secrets": return t("Five signing secrets are still active. Wait for one to expire.");
    case "limit_run_log": return t("The log is full. The run continues.");
    case "limit_runs_per_day": return t("This workspace has reached its daily run limit.");
    case "limit_spend_per_day": return t("This workspace has reached its daily spending limit.");
  }
}
