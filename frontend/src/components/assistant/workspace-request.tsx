import { useParams } from "@tanstack/react-router";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AppNotFound } from "@/components/shared/app-not-found";
import { useWorkspaceRequest } from "@/hooks/use-workspace-request";
import { translateUi as t, useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { isWorkspaceReturnTo } from "@/lib/oauth";
import { formatDateTime } from "@/lib/utils";
import { hasTemplateProblem, isSpecialistRequest, type SetupEntry, type WorkspaceRequest } from "@/schemas/workspace-request";
import { remainingLabel, URGENT_THRESHOLD_MS } from "./blocks/approval-card";
import { AssistantButton as Button } from "./ui/button";
import { ASSISTANT_PAGE_WIDTH } from "./ui/surfaces";
import { SpecialistReview } from "./workspace-specialist-review";
import { RequestEntry } from "./workspace-request-entry";
import { DecisionButton, PopupDone } from "./workspace-decision-button";

export default function WorkspaceRequestPage() {
  const { id } = useParams({ from: "/assistantLayout/assistant/workspace-requests/$id" });
  return <RequestReview key={id} id={id} />;
}

function reviewWarning(entry: SetupEntry, number: number) {
  const { unreadable, runtime_id } = entry;
  const computer = typeof runtime_id === "object" ? runtime_id.external_id : runtime_id;
  const messages = (entry.inactive ?? []).map(({ name, reason }) => {
    if (reason === "workspace_archived") return t("This workspace is archived. No changes are possible.");
    if (reason === "will_archive") return t("This list archives {{name}}, so it can’t receive scheduled work.", { name });
    if (reason === "left") return t("{{name}} left the workspace.", { name });
    if (reason === "paused") return t("{{name}} is paused.", { name });
    if (reason === "takes_no_work") return t("{{name}} doesn’t accept work.", { name });
    return t("{{name}} is archived.", { name });
  });
  if (unreadable?.includes("workspace")) {
    messages.push(t("Could not read workspace {{id}} for request {{number}}.", { id: entry.workspace_id, number }));
  }
  if (entry.runtime?.source === "missing") {
    messages.push(t("Computer {{computer}} isn’t registered yet. You can’t approve any requests until it is.", { computer }));
  } else if (unreadable?.includes("runtime")) {
    messages.push(t("Could not read computer {{id}} for request {{number}}.", { id: computer, number }));
  }
  if (unreadable?.includes("agent")) messages.push(t("Could not read an agent for request {{number}}.", { number }));
  if (unreadable?.includes("member")) messages.push(t("Could not read a member for request {{number}}.", { number }));
  if (unreadable?.includes("trigger")) messages.push(t("Could not review schedule {{id}}.", { id: entry.trigger_id }));
  if (unreadable?.includes("key")) messages.push(t("Could not verify your agent key for request {{number}}.", { number }));
  if (unreadable?.includes("department") && !entry.department_id) {
    messages.push(t("Could not read a department for request {{number}}.", { number }));
  } else if (unreadable?.includes("department")) {
    messages.push(t("Could not read department {{id}} for request {{number}}.", { id: entry.department_id, number }));
  }
  return messages.join("\n");
}

function failure({ reason_code, requests }: WorkspaceRequest) {
  switch (reason_code) {
    case "approval_expired": return requests.some(entry => !isSpecialistRequest(entry) && entry.status === "sent")
      ? t("The approval has expired. The remaining requests were not sent. Make a new request for them.")
      : t("The approval has expired. Nothing was sent. Make a new request.");
    case "superseded": return t("A later change replaced this request.");
    case "selection_unavailable": return t("This specialist or workspace is no longer available for sharing.");
    case "registration_refused": return t("The workspace did not accept this change.");
    case "request_refused": {
      const refused = requests.find(e => !isSpecialistRequest(e) && e.status === "refused");
      const limit = refused?.operation === "updateWorkspace" && refused.limit_refused;
      const schedule = (refused?.operation === "createTrigger" || refused?.operation === "updateTrigger") && refused.schedule_refused;
      const completed = requests.some(e => !isSpecialistRequest(e) && e.status === "sent");
      return [
        limit ? t("This page can’t raise or remove a limit. Use workspace settings to change it.")
          : schedule ? t("This page can’t approve that change, but you can edit the schedule on the workspace page.")
          : t("The workspace refused a request."),
        completed ? t("Earlier requests took effect. The refused request made no changes.")
          : t("No changes took effect."),
        requests.some(e => !isSpecialistRequest(e) && e.status === "not_sent") && t("Later requests were not sent."),
        t("The app can send a new list."),
      ].filter(Boolean).join(" ");
    }
    case "revision_changed": return requests.some(e => e.operation === "updateWorkspace" || e.operation === "updateTrigger")
      ? t("A workspace, department or schedule has changed since the request was made.")
      : t("The department has changed since the request was made.");
    case "outcome_unknown": return t("NyxID could not confirm the outcome. Check the workspace before trying again.");
  }
}

export function Deadline({ expires }: { expires: string }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);
  const left = Date.parse(expires) - now;
  return <time dateTime={expires} className={left < URGENT_THRESHOLD_MS ? "text-stop" : "text-ask"}>
    {remainingLabel(t, left)} · {t("Expires {{date}}", { date: formatDateTime(expires) })}
  </time>;
}

export function RequestReview({ id, popup }: { id: string; popup?: boolean }) {
  useUiTranslation();
  const { review, decision, decide, returnToApp } = useWorkspaceRequest(id, popup);
  const compact = popup !== undefined;
  const heading = useRef<HTMLHeadingElement>(null);
  const data = review.data;
  const sharing = data?.requests.find(isSpecialistRequest);
  useLayoutEffect(() => {
    if (data?.changed || decision.isSuccess || decision.isError) heading.current?.focus();
    if (data?.changed) heading.current?.scrollIntoView?.({ block: "start" });
  }, [data?.changed, data?.digest, decision.isSuccess, decision.isError]);
  const error = review.error ?? decision.error;
  if (error instanceof ApiError && error.status === 404) return <AppNotFound />;
  if (review.error || (decision.error && !(decision.error instanceof ApiError))) {
    return <div role="alert" className="space-y-3 type-body">
      <p>{t("Could not load the workspace requests.")}</p>
      <Button variant="quiet" onClick={() => { decision.reset(); void review.refetch(); }}>{t("Reload")}</Button>
    </div>;
  }
  if (!data) {
    return <p role="status">{t("Loading…")}</p>;
  }

  const { requester, digest, return_to, requests, status } = data;
  const approvedHere = decision.isSuccess && decision.variables.decision === "approve"
    && decision.data.approved_digest === decision.variables.digest;
  if (popup && decision.isSuccess) {
    const action = decision.variables.decision;
    const result = decision.data.status;
    if (approvedHere && status === "saved") {
      return <PopupDone message={t("Saved. Waiting for the workspace to confirm the change.")} />;
    }
    if ((action === "decline" && result === "declined")
      || (action === "approve" && (result === "sending" || result === "sent"))) {
      return <PopupDone />;
    }
  }
  const waiting = status === "waiting";
  const pending = decision.isPending || review.isFetching;
  const warnings = waiting ? requests.map((entry, i) => isSpecialistRequest(entry) ? "" : reviewWarning(entry, i + 1)) : [];
  const templateProblem = requests.some(entry => !isSpecialistRequest(entry) && hasTemplateProblem(entry));
  const blocked = templateProblem || warnings.some(Boolean);
  const changed = data.changed || (decision.data?.status === "waiting" && decision.variables?.decision !== "preview")
    || (decision.error && decision.variables?.decision === "approve"
    && decision.variables.digest !== digest && (!sharing || !!digest));
  const labels = {
    saved: t("Saved. Waiting for the workspace to confirm the change."), active: t("Active"),
    waiting: t("Waiting for your decision"), sending: t("Sending"), sent: t("Sent"),
    declined: t("Declined"), expired: t("Expired"), failed: t("Failed"),
  };

  return <div className={`w-full [overflow-wrap:anywhere] sm:pt-2.5 ${ASSISTANT_PAGE_WIDTH}`}>
    <header className={compact ? "mb-4" : "mb-8"}>
      {!compact && <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
        {t("Workspace · Approvals")}
      </div>}
      <h1 ref={heading} tabIndex={-1} className={compact ? "type-assistant-request-title-compact" : "type-assistant-headline outline-none"}>{!sharing ? t("Workspace setup requests")
        : sharing.operation === "shareSpecialist" ? t("Share a specialist") : t("Change workspace tools")}</h1>
      <p className={compact ? "mt-1 type-body-strong" : "mt-3 type-assistant-intro text-muted-foreground"}>
        {requester.kind === "nyxid" ? t("NyxID is asking for these changes.")
          : requester.kind === "app" ? requester.name
            ? t("The app {{name}} is asking for these changes.", { name: requester.name })
            : t("A connected app is asking for these changes.")
          : t("The agent key {{name}} is asking for these changes.", { name: requester.name })}
      </p>
      {waiting && !sharing && <div className="mt-2 space-y-1 type-secondary text-muted-foreground">
        <p>{requests.some(e => e.operation === "createTrigger" || e.operation === "updateTrigger")
          ? t("Schedules can start work automatically. Personal agents use their owner’s credits. The workspace owner pays for workspace agents.")
          : t("Setup starts no work. Personal agents use their owner’s credits. The workspace owner pays for workspace agents.")}</p>
        <p>{t("The requester can read the outcome and each response, including any new signing secret.")}</p>
      </div>}
      <div role="status" className={`${compact ? "mt-3" : "mt-4"} flex flex-wrap items-center gap-x-4 gap-y-1 type-body`}>
        <span className={status === "sent" || status === "active" ? "text-done" : status === "failed" ? "text-stop" : undefined}>{labels[status]}</span>
        {waiting && <Deadline expires={data.expires_at} />}
        {status === "failed" && <span>{failure(data)}</span>}
        {status === "expired" && <span>{t("Requests expire after 24 hours. Ask for a new link.")}</span>}
        {sharing && !approvedHere && (status === "saved" || status === "active") &&
          <span>{t("Already decided: {{name}}", { name: sharing.agent_name })}</span>}
      </div>
      {waiting && (changed || decision.error) && <p role="alert" className="mt-3 type-body text-ask">
        {changed ? t("The review has changed. Check the updated requests before deciding again.")
          : t("NyxID could not confirm your decision. Check the latest requests before deciding again.")}
      </p>}
    </header>
    {sharing ? <SpecialistReview entry={sharing} waiting={waiting} pending={pending}
      refused={data.reason_code === "registration_refused"}
      pick={agent_id => decide({ decision: "preview", agent_id })} /> : <ol className="space-y-3">
      {requests.map((entry, i) => !isSpecialistRequest(entry) && <li key={i}>
        <RequestEntry compact={compact} preview={waiting || status === "sending"} number={i + 1} entry={entry} warning={warnings[i]} />
      </li>)}
    </ol>}
    {waiting ? <div key={digest} data-review-actions className={compact ? "mt-4 space-y-3" : "mt-5 space-y-3"}>
      {sharing && !digest && (sharing.agent_id || !("choices" in sharing)) && <p role="alert" className="type-body text-ask">
        {sharing.unavailable ? t("This specialist is switched off. Reload after it is switched back on.")
          : t("Couldn’t verify the sharing details. Reload before deciding.")}
      </p>}
      <p className="type-body text-muted-foreground">
        {sharing ? t("The app can see the result. Your choice of specialist stays private.")
          : templateProblem ? t("The app needs to send a new list with the required settings.")
          : blocked || !digest ? t("You can’t approve this list yet. Reload to check for changes.")
          : t("Your decision applies to every request above. NyxID sends them in order if you approve.")}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        {sharing?.agent_name && digest && <bdi className="type-body-strong">{sharing.agent_name}</bdi>}
        {digest && !blocked ? <DecisionButton review disabled={pending} isLoading={decision.isPending && decision.variables.decision === "approve"}
          onClick={() => decide({ decision: "approve", digest })}>{t("Approve")}</DecisionButton>
          : <Button variant="quiet" disabled={pending} onClick={() => void review.refetch()}>{t("Reload")}</Button>}
        <DecisionButton review variant="deny" disabled={pending} isLoading={decision.isPending && decision.variables.decision === "decline"}
          onClick={() => decide({ decision: "decline" })}>{t("Decline")}</DecisionButton>
      </div>
    </div> : !popup && (status !== "expired" && return_to && isWorkspaceReturnTo(return_to) && !returnToApp.error
      ? <Button className="mt-5" disabled={returnToApp.isPending} onClick={() => returnToApp.mutate()}>{t("Return to the connected app")}</Button>
      : compact && <Button className="mt-5" variant="quiet" onClick={() => window.history.back()}>{t("Back")}</Button>)}
    {returnToApp.error && <p role="alert" className="text-ask">{t("The return address is unavailable.")}</p>}
  </div>;
}
