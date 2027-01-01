import { useContext } from "react";
import { Button } from "@/components/ui/button";
import { useWorkspaceChange } from "@/hooks/use-assistant-workspaces";
import type { Scope } from "@/hooks/use-workspace-setup";
import { ApiError } from "@/lib/api-error";
import { useAttachmentExpiry } from "@/lib/assistant/use-attachment-expiry";
import type { ProposedAnswer } from "@/schemas/workspace-setup";
import { useCardTranslation } from "../card-language";
import { DecisionCardInteractionBlocked } from "../decision-card-presentation";

export function AnswerCard({ scope, answer, onResult }: { scope: Scope; answer: ProposedAnswer; onResult: (text: string) => void }) {
  const { t, language } = useCardTranslation();
  const blocked = useContext(DecisionCardInteractionBlocked);
  const expired = useAttachmentExpiry(answer.expires_at);
  const submit = useWorkspaceChange({ user: scope.owner, revision: scope.revision }, { onConfirmed: outcome => {
    const result = outcome === "sent" ? t("Your answer was sent to the workspace.")
      : outcome === "settled" ? t("This question was already answered or canceled.")
      : outcome === "changed" ? t("The question changed. Check the current question in Workspaces.")
      : outcome === "person_required" ? t("Please answer this question on the workspace page.")
      : outcome === "refused" ? t("The workspace did not accept this answer.")
      : null;
    if (result) onResult(result);
  } });
  const missing = submit.error instanceof ApiError && submit.error.status === 404;
  if (expired || missing || (submit.error instanceof ApiError && submit.error.status === 410)) {
    const question = missing ? undefined : answer.question_path;
    return <p role="status"><a className="type-action-link text-violet-deep" href={question ?? "/assistant/workspaces"}>
      {question ? t("This code expired, so open the question in Workspaces.") : t("This code is no longer available, so open Workspaces.")}
    </a></p>;
  }
  return <section lang={language} className="space-y-3 rounded-xl border border-line bg-box p-4 type-body">
    <p className="type-body-strong">{t("Review your workspace answer")}</p>
    <p className="whitespace-pre-wrap [overflow-wrap:anywhere]" dir="auto">{answer.text}</p>
    <p>{t("To send this exact answer, use the button or type yes {{code}} in this chat.", { code: answer.code })}</p>
    {(submit.isError || answer.confirmed) && <p role="alert">{t("Delivery is unconfirmed. You can try sending this same answer again.")}</p>}
    <Button disabled={blocked || submit.isPending} onClick={() => submit.mutate({
      kind: "confirm_answer", conversation: scope.conversation, code: answer.code,
    })}>{t("Send this answer")}</Button>
  </section>;
}
