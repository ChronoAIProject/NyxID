import { workspaceDate } from "@/lib/assistant/workspace-question";
import { useRef, useState } from "react";
import { ShieldCheck } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { fromLibrary, workflowError, workflowMessage, type WorkflowData, type WorkflowError, type WorkflowService } from "@/hooks/use-workflows";
import type { Verification } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX } from "../ui/surfaces";
import { SectionState } from "./section";
import { WorkflowGraph } from "./graph";
import { isolate, other, nameOf, status, words } from "./words";

function event(kind: string) {
  switch (kind) {
    case "started": return t("Started");
    case "event": return t("Event");
    case "turn": return t("Step advanced");
    case "moved": return t("Version changed");
    case "stopped": return t("Workspace stopped");
    case "continued": return t("Workspace resumed");
    case "ended": return t("Ended");
    default: return <bdi>{kind}</bdi>;
  }
}

function meaning(state: string) {
  switch (state) {
    case "running": return t("The run remains open even while the workspace is stopped.");
    case "done": return t("The workflow ended with a result.");
    case "stopped": return t("The workflow stopped without a result or the person assigned to a decision left.");
    case "canceled": return t("Someone closed the run item.");
    case "failed": return t("An error ended the run.");
  }
}

function result(value: string) {
  switch (value) {
    case "erased": return t("Details removed");
    case "differs": return t("Differs");
    case "follows": return t("Matches");
    default: return other(value);
  }
}

export function RunPage({ current, service, workspace, people, step, onStep }: {
  step?: string; onStep: (step?: string) => void;
  current: NonNullable<WorkflowData["current"]>; service: WorkflowService; workspace: string; people: WorkflowData["people"];
}) {
  const { info, graph, history, title } = current;
  const [verification, show] = useState<Verification | "busy" | WorkflowError>();
  const report = typeof verification === "object" ? verification : undefined;
  const currentHead = report && report.head.number === info.head.number && report.head.hash === info.head.hash;
  const matches = report?.ok && report.head.number > 0 && report.entries.length === report.head.number &&
    new Set(report.entries.map(e => e.number)).size === report.head.number &&
    report.entries.every(e => e.number >= 1 && e.number <= report.head.number &&
      (e.result === "follows" || e.result === "erased"));
  const verifying = useRef(false);
  async function verify() {
    if (verifying.current) return;
    verifying.current = true;
    show("busy");
    try { show(await service.verify(info.work_item_id)); }
    catch (error) { show(workflowError(error, "run")); }
    finally { verifying.current = false; }
  }
  if (graph.contract.id !== info.contract_id || graph.contract.hash !== info.hash || graph.contract.version !== info.version ||
      graph.run?.work_item_id !== info.work_item_id || graph.run.head !== info.head.number || graph.run.state !== info.state) {
    return <p role="alert">{t("The run changed. Reload to see the latest steps.")} <Button onClick={service.retry}>{t("Retry")}</Button></p>;
  }
  const template = fromLibrary(service.data!.library, graph.contract.hash);
  return <>
    <div className="flex flex-wrap items-center gap-3">
      <div className="min-w-0 flex-1">
        <SectionState section={service.title} label={t("Title")} />
        <h2 tabIndex={-1} className="type-assistant-section"><bdi>{title}</bdi></h2>
        <p className="mt-1 type-secondary text-muted-foreground"><bdi>{template ? words(graph.contract.name) : graph.contract.name}</bdi> · {t("Version {{number}}", { number: info.version })} · {status(info.state)}</p>
      </div>
      {["running", "stopped", "done", "failed", "canceled"].includes(info.state) &&
        <Button variant="quiet" onClick={verify} isLoading={verification === "busy"}><ShieldCheck />{t("Verify history")}</Button>}
    </div>
    <SectionState section={service.runVersion} label={t("Version")} />
    <SectionState section={service.roster} label={t("Roles")} />
    {typeof verification === "string" && verification !== "busy" && <p role="alert">
      {verification === "error" ? t("Couldn’t verify this run. Try again.") : workflowMessage(verification)}
    </p>}
    {report && <div role="status" className={`${ASSISTANT_BOX} space-y-2 p-4 type-body`}>
      {!currentHead ? t("The run changed. Verify it again.") : <>
        <h3 className={`type-assistant-row-title ${matches ? "text-done" : "text-stop"}`}>
          {matches ? t("The history matches.") : t("The history does not match.")}
        </h3>
        {report.entries.map((row, i) => <p key={i}>#{row.number} · {result(row.result)}{row.problem && <> · <bdi>{row.problem}</bdi></>}</p>)}
      </>}
    </div>}
    <h3 className="sr-only">{t("Steps")}</h3>
    <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <WorkflowGraph template={template} step={step} onStep={onStep} graph={graph} version={current.version} people={people} workspace={workspace} />
      <div className="min-w-0 space-y-4">
        <section className={`${ASSISTANT_BOX} space-y-2 p-4 type-body`}>
          <h3 className="type-assistant-row-title">{t("Run details")}</h3>
          <p>{t("Started by {{name}}", { name: isolate(nameOf(people, info.started_by)) })}</p>
          <p>{workspaceDate(info.started_at)}</p>
          <p>{meaning(info.state)}</p>
          <p>{t("{{ordered}} orders · {{open}} awaiting an answer · limit {{limit}}", info.steps)}</p>
          <details className="type-secondary">
            <summary className="cursor-pointer">{t("How orders are counted")}</summary>
            <p>{t("Orders include End. Refused turns appear only in history. The outline sets the limit.")}</p>
            <p>{t("Only unanswered steps in an open run count as waiting. End never waits for an answer.")}</p>
          </details>
          {info.ended_at && <p>{t("Ended")} · {workspaceDate(info.ended_at)}</p>}
          <details className="type-secondary"><summary className="cursor-pointer">{t("Latest history hash")}</summary>
            <code>#{info.head.number} · {info.head.hash}</code>
          </details>
        </section>
        <section className={`${ASSISTANT_BOX} space-y-3 p-4 type-body`}>
          <h3 className="type-assistant-row-title">{t("History")}</h3>
          <SectionState section={service.history} label={t("History")} />
          {!service.history && !history.length && <p>{t("No history yet.")}</p>}
          {history.map(row => <details key={row.number} className="space-y-2 border-t border-line pt-3">
            <summary className="cursor-pointer">#{row.number} · {event(row.kind)}
              {row.erased && <> · {t("Details removed")}</>}
            </summary>
            <p className="type-secondary text-faint">{workspaceDate(row.at)}</p>
            {!row.erased && <pre className="whitespace-pre-wrap type-secondary">{JSON.stringify(row.body, null, 2)}</pre>}
            <p className="type-secondary">{t("Body hash")} <code>{row.body_sha256}</code></p>
            <p className="type-secondary">{t("Entry hash")} <code>{row.hash}</code></p>
          </details>)}
        </section>
      </div>
    </div>
  </>;
}
