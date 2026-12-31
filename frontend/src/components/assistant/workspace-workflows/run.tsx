import { workspaceDate } from "@/lib/assistant/workspace-question";
import { useState } from "react";
import { ShieldCheck } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { WorkflowData, WorkflowService } from "@/hooks/use-workflows";
import type { Verification } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX } from "../ui/surfaces";
import { WorkflowGraph } from "./graph";
import { nameOf, status, words } from "./words";

function event(kind: string) {
  switch (kind) {
    case "started": return t("Started");
    case "event": return t("Event");
    case "turn": return t("Next steps");
    case "moved": return t("Version changed");
    case "stopped": return t("Stopped");
    case "continued": return t("Continued");
    case "ended": return t("Ended");
    default: return t("Unknown");
  }
}

function result(value: string) {
  switch (value) {
    case "erased": return t("Body erased");
    case "differs": return t("Differs");
    case "follows": return t("Matches");
    default: return t("Unknown");
  }
}

export function RunPage({ current, service, workspace, people }: {
  current: NonNullable<WorkflowData["current"]>; service: WorkflowService; workspace: string; people: WorkflowData["people"];
}) {
  const { info, graph, history, title } = current;
  const [verification, show] = useState<Verification | "busy" | "failed">();
  const report = typeof verification === "object" ? verification : undefined;
  const currentHead = report && report.head.number === info.head.number && report.head.hash === info.head.hash;
  const matches = report?.ok && report.entries.every(e => e.result === "follows" || e.result === "erased");
  async function verify() {
    show("busy");
    try { show(await service.verify(info.work_item_id)); }
    catch { show("failed"); }
  }
  if (graph.contract.id !== info.contract_id || graph.contract.hash !== info.hash || graph.contract.version !== info.version ||
      graph.run?.work_item_id !== info.work_item_id || graph.run.head !== info.head.number) {
    return <p role="alert">{t("The run changed. Reload to see the latest steps.")} <Button onClick={service.retry}>{t("Retry")}</Button></p>;
  }
  return <>
    <div className="flex flex-wrap items-center gap-3">
      <div className="min-w-0 flex-1">
        <h2 className="type-assistant-section"><bdi>{title}</bdi></h2>
        <p className="mt-1 type-secondary text-muted-foreground">{words(graph.contract.name)} · {t("Version {{number}}", { number: info.version })} · {status(info.state)}</p>
      </div>
      <Button onClick={verify} isLoading={verification === "busy"}><ShieldCheck />{t("Verify")}</Button>
    </div>
    {verification === "failed" && <p role="alert">{t("Couldn’t verify this run. Try again.")}</p>}
    {report && <div role="status" className={`${ASSISTANT_BOX} space-y-2 p-4 type-body`}>
      {!currentHead ? t("The run changed. Verify it again.") : <>
        <h3 className={`type-assistant-row-title ${matches ? "text-done" : "text-stop"}`}>
          {matches ? t("The history matches.") : t("The history does not match.")}
        </h3>
        {report.entries.map(row => <p key={row.number}>#{row.number} · {result(row.result)}{row.problem && <> · {words(row.problem)}</>}</p>)}
      </>}
    </div>}
    <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <WorkflowGraph graph={graph} people={people} workspace={service.example ? undefined : workspace} />
      <div className="min-w-0 space-y-4">
        <section className={`${ASSISTANT_BOX} space-y-2 p-4 type-body`}>
          <h3 className="type-assistant-row-title">{t("Run details")}</h3>
          <p>{t("Started by {{name}}", { name: nameOf(people, info.started_by) })}</p>
          <p>{workspaceDate(info.started_at)}</p>
          <p>{t("{{ordered}} steps · {{open}} open · limit {{limit}}", info.steps)}</p>
          {info.ended_at && <p>{t("Ended")} · {workspaceDate(info.ended_at)}</p>}
          <details className="type-secondary"><summary className="cursor-pointer">{t("History head")}</summary>
            <code>#{info.head.number} · {info.head.hash}</code>
          </details>
        </section>
        <section className={`${ASSISTANT_BOX} space-y-3 p-4 type-body`}>
          <h3 className="type-assistant-row-title">{t("History")}</h3>
          {!history.length && <p>{t("No history yet.")}</p>}
          {history.map(row => <details key={row.number} className="space-y-2 border-t border-line pt-3">
            <summary className="cursor-pointer">#{row.number} · {event(row.kind)}
              {!Object.hasOwn(row, "body") && <> · {t("Body erased")}</>}
            </summary>
            <p className="type-secondary text-faint">{workspaceDate(row.at)}</p>
            {Object.hasOwn(row, "body") && <pre className="whitespace-pre-wrap type-secondary">{JSON.stringify(row.body, null, 2)}</pre>}
            <p className="type-secondary">{t("Body hash")} <code>{row.body_sha256}</code></p>
            <p className="type-secondary">{t("Entry hash")} <code>{row.hash}</code></p>
          </details>)}
        </section>
      </div>
    </div>
  </>;
}
