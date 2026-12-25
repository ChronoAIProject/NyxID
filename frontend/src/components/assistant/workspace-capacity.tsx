import { createContext, useContext, type ReactNode } from "react";
import { Clock3 } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import type { LocalWait } from "@/schemas/assistant_workspaces";

const Visible = createContext(true);

export function CapacityVisible({ value, children }: { value: boolean; children: ReactNode }) {
  return <Visible value={value}>{children}</Visible>;
}

function waitText(wait: LocalWait) {
  const question = wait.work === "question";
  if (wait.reason === "busy") return question
    ? t("Waiting for an answer. The agent is busy with another question.")
    : t("Waiting because the agent is busy with other work.");
  if (!wait.limit || wait.reason === "owner_limit") return question
    ? t("Waiting for an answer. The agent has reached its owner’s question limit.")
    : t("Waiting because the agent has reached its owner’s start limit.");
  const limit = wait.limit.toLocaleString(getFormattingLocale());
  let why: string;
  if (wait.reason === "root") {
    why = question
      ? t("Your agents started answering {{limit}} questions on this goal in the last 24 hours.", { limit })
      : t("Your agents started work {{limit}} times on this goal in the last 24 hours.", { limit });
  } else if (question) {
    why = wait.reason === "hour"
      ? t("Your agents started answering {{limit}} questions in the last hour.", { limit })
      : t("Your agents started answering {{limit}} questions in the last 24 hours.", { limit });
  } else {
    why = wait.reason === "hour"
      ? t("Your agents started work {{limit}} times in the last hour.", { limit })
      : t("Your agents started work {{limit}} times in the last 24 hours.", { limit });
  }
  if (!wait.resumes_at) return why;
  const at = new Date(wait.resumes_at);
  const time = at.toLocaleString(getFormattingLocale(), {
    ...(at.toDateString() === new Date().toDateString() ? {} : { month: "short", day: "numeric" }),
    hour: "numeric", minute: "2-digit",
  });
  return [why, t("The agent can continue around {{time}}.", { time })].join(" ");
}

export function Capacity({ wait }: { wait?: LocalWait }) {
  const visible = useContext(Visible);
  if (!visible || !wait) return null;
  return <span className="mt-1 flex min-w-0 items-start gap-1.5 type-secondary text-ask">
    <Clock3 aria-hidden className="mt-0.5 size-3.5 shrink-0" />
    <span className="[overflow-wrap:anywhere]">{waitText(wait)}</span>
  </span>;
}
