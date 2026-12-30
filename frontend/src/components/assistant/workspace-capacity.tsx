import { createContext, useContext, type ReactNode } from "react";
import { Clock3 } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import type { Item, LocalWait } from "@/schemas/assistant_workspaces";

const Visible = createContext({ active: true, canReview: true });

export function CapacityVisible({ active, canReview, children }: { active: boolean; canReview: boolean; children: ReactNode }) {
  return <Visible value={{ active, canReview }}>{children}</Visible>;
}

export function ServiceWait({ job }: { job: Item["service_wait"] }) {
  const { active } = useContext(Visible);
  if (!active || !job) return null;
  const start = new Date(job.since);
  const time = start.toLocaleString(getFormattingLocale(), {
    ...(start.toDateString() === new Date().toDateString() ? {} : { month: "short", day: "numeric" }),
    hour: "numeric", minute: "2-digit",
  });
  const line = t("Waiting for its job at {{service}} · Since {{time}}", { service: job.service, time });
  return <span className="line-clamp-2 type-secondary text-text-tertiary [overflow-wrap:anywhere]"
    title={line}>{line}</span>;
}

function waitText(wait: LocalWait) {
  if (wait.reason === "organization_wait") return t("Waiting for the organization agent to be available.");
  if (wait.reason === "needs_confirmation") return t("An organization administrator needs to confirm this agent’s settings.");
  if (wait.reason === "provider_retry") return t("Billing is temporarily unavailable. Work will retry automatically.");
  if (wait.reason === "organization_credit") {
    const reason = wait.funding === "wallet_suspended" ? t("Waiting because the organization’s wallet is suspended.")
      : wait.funding === "payment_review" ? t("Waiting for a payment review to finish.")
      : wait.funding === "billing_setup" ? t("Waiting for the organization to set up billing.")
      : wait.funding === "add_credits" ? t("Waiting for the organization to add credits.")
      : t("The organization’s credit or billing setup needs attention.");
    return [wait.organization, reason].filter(Boolean).join(" · ");
  }
  if (wait.reason === "approval") return t("Waiting for approval");
  if (wait.reason === "review") return t("Waiting for you · Open Approvals");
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
  const { active, canReview } = useContext(Visible);
  if (!wait || (!active && wait.reason !== "review")) return null;
  const readOnlyReview = wait.reason === "review" && (!active || !canReview);
  return <span className="mt-1 flex min-w-0 items-start gap-1.5 type-secondary text-ask">
    <Clock3 aria-hidden className="mt-0.5 size-3.5 shrink-0" />
    <span className="[overflow-wrap:anywhere]">{readOnlyReview ? t("Waiting for a person") : waitText(wait)}</span>
  </span>;
}
