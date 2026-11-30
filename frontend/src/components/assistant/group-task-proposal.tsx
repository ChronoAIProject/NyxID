import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useDecideGroupTaskProposal } from "@/hooks/use-nyxbot-groups";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { formatAutomationTime } from "@/lib/automation-time";
import { translateErrorMessage } from "@/lib/error-messages";
import type { GroupTaskProposal } from "@/schemas/group-task";

/** Only server-authored structured transcript metadata can render this card. */
export function GroupTaskProposalCard({ groupId, sourceMessageId, proposal }: {
  groupId: string; sourceMessageId: string; proposal: GroupTaskProposal;
}) {
  const { t } = useUiTranslation();
  const decision = useDecideGroupTaskProposal(groupId, sourceMessageId);
  const [settled, setSettled] = useState<GroupTaskProposal>();
  const current = settled?.id === proposal.id ? settled : proposal;
  const decide = async (action: "approve" | "dismiss") => {
    const result = await decision.mutateAsync({ proposal_id: current.id, intent_digest: current.intent_digest, action });
    setSettled(result);
  };
  return <section aria-label={t("Group task proposal")} className="w-full min-w-0 space-y-3 rounded-xl border border-border bg-surface p-4 text-left text-foreground [overflow-wrap:anywhere]">
    <p className="type-row-title">{t("Group task proposal")}</p>
    <div><p className="type-secondary-emphasis">{t("Assignees")}</p>
      <ul className="list-inside list-disc">{current.assignees.map((member) => <li key={member.id} title={member.id}>{member.name}</li>)}</ul>
    </div>
    <p><span className="type-secondary-emphasis">{t("Reviewer")}: </span><span title={current.reviewer.id}>{current.reviewer.name}</span></p>
    <div><p className="type-secondary-emphasis">{t("Deliverables")}</p>
      <ul className="list-inside list-disc whitespace-pre-wrap">{current.deliverables.map((text, index) => <li key={index}>{text}</li>)}</ul>
    </div>
    <div><p className="type-secondary-emphasis">{t("Completion criteria")}</p><p className="whitespace-pre-wrap">{current.completion_criteria}</p></div>
    <p><span className="type-secondary-emphasis">{t("Deadline")}: </span>{formatAutomationTime(current.due_at, current.timezone)} ({current.timezone})</p>
    {current.status === "pending" ? <>
      <p className="type-secondary text-text-secondary">{current.unavailable_reason === "deadline_passed" ? t("This deadline has passed. Dismiss this proposal and request a new deadline.") : t("Approve to create the task and schedule one deadline check. Work has not started.")}</p>
      <div className="flex flex-wrap gap-2">
        {current.can_approve && <Button disabled={decision.isPending} onClick={() => { void decide("approve").catch(() => {}); }}>{t("Approve and start")}</Button>}
        <Button variant="secondary" disabled={decision.isPending} onClick={() => { void decide("dismiss").catch(() => {}); }}>{t("Dismiss")}</Button>
      </div>
    </> : <p role="status">{current.status === "approved" ? t("Task started") : t("Dismissed · No task started")}</p>}
    {decision.error && <p role="alert">{translateErrorMessage(decision.error.message)}</p>}
  </section>;
}
