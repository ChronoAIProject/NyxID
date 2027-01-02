import { workspaceDate } from "@/lib/assistant/workspace-question";
import { useRef, useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import { ShieldCheck } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { workflowError, workflowMessage, type WorkflowData, type WorkflowError, type WorkflowService } from "@/hooks/use-workflows";
import { canHaveQuestion, type Entry, type Graph, type Run, type Verification } from "@/schemas/workspace-contracts";
import type { Wait } from "@/schemas/workspace-map";
import { asksByItem } from "../workspace-board/model";
import { canAnswer } from "../workspace-map/model";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX } from "../ui/surfaces";
import { SectionState } from "./section";
import { checksBy, copyId, type Catalog } from "./catalog";
import { StoppedResult } from "./stopped";
import { WorkflowGraph } from "./graph";
import { isolate, other, nameOf, outcome, resultLabel, status, stepName } from "./words";

function event({ kind, number, body, contract }: Entry, previous: Entry | undefined, graph: Graph, template: boolean) {
  function order(value: unknown, verdict = false) {
    if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 1) return;
    const step = graph.nodes.find(n => n.number === value);
    if (!step) return t("Order {{number}}", { number: value });
    const result = verdict && outcome(step);
    const name = stepName(graph, step, template);
    return result ? name + " · " + resultLabel(step, result) : name;
  }
  switch (kind) {
    case "started": return typeof body?.version === "number"
      ? t("Started") + " · " + t("Version {{number}}", { number: body.version }) : t("Started");
    case "event": return [t("Step answered"), order(body?.order, true)].filter(Boolean).join(" · ");
    case "turn": {
      // Orders are encoded. A turn processes the immediately preceding answer
      // and can issue no orders at all, especially during parallel checks.
      if (body && previous?.number === number - 1 && previous.contract === contract) {
        const step = previous.kind === "event" && order(previous.body?.order);
        if (step) return t("The workflow processed the answer for {{step}}.", { step });
        if (previous.kind === "started" && previous.body && !graph.partial) {
          const first = graph.nodes.filter(n => n.wave === 1).map(n => stepName(graph, n, template));
          if (first.length) return t("First steps ordered") + " · " + first.join(", ");
        }
      }
      return t("The workflow evaluated what to do next.");
    }
    case "moved": return t("Version changed");
    case "stopped": return t("Workspace stopped");
    case "continued": return t("Workspace resumed");
    case "ended": return [t("Ended"), typeof body?.outcome === "string" && status(body.outcome),
      body?.outcome === "done" && order(body.result_of)].filter(Boolean).join(" · ");
    default: return <bdi>{kind}</bdi>;
  }
}

function failure(ended: Run["ended"]) {
  switch (ended?.reason) {
    case "access_lost": return t("The run’s starter can no longer assign work here.");
    case "order_refused": return t("The next step could not be assigned.");
    case "invalid_turn": return t("The workflow could not produce a valid next step.");
    case "time_limit": return t("The run reached its time limit.");
    case "work_limit":
      switch (ended.limit) {
        case "depth": return t("The next steps would exceed the maximum depth of nested work items.");
        case "children": return t("The next steps would exceed the limit on direct children of a work item.");
        case "descendants": return t("The next steps would exceed the limit on all work items under the root.");
        default: return t("The next steps would exceed a limit on work items.");
      }
    default: return t("An error ended the run.");
  }
}

function meaning({ state, ended }: Run) {
  switch (state) {
    case "running": return t("The run remains open even while the workspace is stopped.");
    case "done": return t("The workflow ended with a result.");
    case "stopped":
      if (ended?.reason === "contract") return t("The workflow stopped without a result.");
      if (ended?.reason === "assignee_gone") return t("The person assigned to a decision can no longer answer.");
      return t("The workflow stopped without a result or the person assigned to a decision left.");
    case "canceled": return t("Someone closed the run item.");
    case "failed": return failure(ended);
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

function requestLabel(ask: Wait, decision: boolean, member: string | null | undefined, people: WorkflowData["people"]) {
  const mine = canAnswer(ask, member);
  const recipient = people.find(p => p.type === "member" && p.id === ask.to.id);
  const name = recipient ? isolate(recipient.name) : t("A person");
  switch (decision && ask.kind === "question" ? "decision" : ask.kind) {
    case "routing": return mine ? t("Choose a worker") : t("{{name}} has to choose a worker", { name });
    case "review": return mine ? t("Waiting for your review") : t("{{name}} has to review the work", { name });
    case "question": return mine ? t("Waiting for your answer") : t("{{name}} has to answer", { name });
    case "decision": return mine ? t("Waiting for your decision") : t("{{name}} has to decide", { name });
  }
}

export function RunPage({ current, service, workspace, people, step, onStep, catalog }: {
  step?: string; onStep: (step?: string) => void; catalog: Catalog;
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
  const entry = catalog.match(info.hash);
  const template = !!entry;
  const match = entry?.version;
  const checks = graph.nodes.flatMap(node => {
    if (node.kind !== "check") return [];
    const agent = node.who ?? (node.evidence?.kind === "check" ? node.evidence.by : undefined);
    return agent?.type === "agent" && agent.id ? [agent.id] : [];
  });
  const copy = copyId(service.data!, { id: info.contract_id, name: graph.contract.name });
  const suffix = [checksBy(people, checks), copy].filter(Boolean).join(" · ");
  const asks = asksByItem(current.waits ?? []);
  const questions = new Map<string, ReactNode>();
  for (const node of graph.nodes) {
    if (!canHaveQuestion(node)) continue;
    const links = (asks.get(node.work_item_id) ?? []).flatMap(ask => {
      if (ask.to.type !== "member" || !ask.id || (node.ask_id && node.ask_id !== ask.id)) return [];
      const label = requestLabel(ask, node.kind === "decide", service.member, people);
      return label ? [<Link key={ask.id} className="block type-action-link text-violet-deep [overflow-wrap:anywhere]"
        to="/assistant/workspaces" search={{ workspace, item: ask.item, ask: ask.id }}>{label}</Link>] : [];
    });
    if (links.length) questions.set(node.id, links);
  }
  return <>
    <div className="flex flex-wrap items-center gap-3">
      <div className="min-w-0 flex-1">
        <SectionState section={service.title} label={t("Title")} />
        <h2 tabIndex={-1} className="type-assistant-section"><bdi>{title}</bdi></h2>
        <p className="mt-1 type-secondary text-muted-foreground"><bdi>{catalog.runName(graph.contract)}</bdi>{suffix && <> · {suffix}</>} · {t("Version {{number}}", { number: info.version })}
          {match && <> · {match.label}</>} · {status(info.state)}</p>
      </div>
      {["running", "stopped", "done", "failed", "canceled"].includes(info.state) &&
        <Button variant="quiet" onClick={verify} isLoading={verification === "busy"}><ShieldCheck />{t("Verify history")}</Button>}
    </div>
    <SectionState section={service.runVersion} label={t("Version")} />
    <SectionState section={service.roster} label={t("Roles")} />
    {typeof verification === "string" && verification !== "busy" && <p role="alert">
      {verification === "error" ? t("Couldn’t verify this run. Try again.") : workflowMessage(verification)}
    </p>}
    {report && <div role="status" className={`${ASSISTANT_BOX} p-4 type-body`}>
      {!currentHead ? t("The run changed. Verify it again.") : <details open={!matches} className="space-y-2">
        <summary className={`cursor-pointer type-assistant-row-title ${matches ? "text-done" : "text-stop"}`}>
          {!matches ? t("The history does not match.") : report.entries.length === 1
            ? t("The history matches. 1 entry checked.")
            : t("The history matches. {{count}} entries checked.", { count: report.entries.length })}
        </summary>
        {report.entries.map((row, i) => <p key={i}>#{row.number} · {result(row.result)}{row.problem && <> · <bdi>{row.problem}</bdi></>}</p>)}
      </details>}
    </div>}
    {info.ended && <div className="space-y-1 type-body">
      <p>{meaning(info)}</p>
      {info.ended.detail && <p dir="auto" className="whitespace-pre-wrap">{info.ended.detail}</p>}
      {info.state === "stopped" && !current.result?.open_points?.length && !graph.partial &&
        graph.nodes.some(node => node.number > 0 && node.number === info.steps.ordered) &&
        <p>{t("The steps below show where it stopped.")}</p>}
    </div>}
    <StoppedResult result={current.result} graph={graph} workspace={workspace} template={template} />
    <h3 className="sr-only">{t("Steps")}</h3>
    <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <div className="min-w-0 space-y-3">
        <WorkflowGraph template={template} step={step} onStep={onStep} graph={graph} version={current.version}
          people={people} workspace={workspace} questions={questions} />
        <SectionState section={service.questions} label={t("Questions and reviews")} />
        {service.moreQuestions && <Button variant="quiet" isLoading={service.moreQuestions.loading}
          onClick={service.moreQuestions.load}>{t("Load more questions and reviews")}</Button>}
      </div>
      <div className="min-w-0 space-y-4">
        <section className={`${ASSISTANT_BOX} space-y-2 p-4 type-body`}>
          <h3 className="type-assistant-row-title">{t("Run details")}</h3>
          <p>{t("Started by {{name}}", { name: isolate(nameOf(people, info.started_by)) })}</p>
          <p>{workspaceDate(info.started_at)}</p>
          {!info.ended && <p>{meaning(info)}</p>}
          <p>{info.steps.ordered === 1
            ? t("1 order · {{open}} awaiting an answer · limit {{limit}}", info.steps)
            : t("{{ordered}} orders · {{open}} awaiting an answer · limit {{limit}}", info.steps)}</p>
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
          {history.map((row, i) => <details key={row.number} className="space-y-2 border-t border-line pt-3">
            <summary className="cursor-pointer">#{row.number} · {event(row, history[i - 1], graph, template)}
              {row.erased && <> · {t("Details removed")}</>}
            </summary>
            <p className="type-secondary text-faint">{workspaceDate(row.at)}</p>
            {!row.erased && <pre className="whitespace-pre-wrap type-secondary">{JSON.stringify(row.body, null, 2)}</pre>}
            <p className="type-secondary">{t("Body hash")} <code>{row.body_sha256}</code></p>
            <p className="type-secondary">{t("Entry hash")} <code>{row.hash}</code></p>
          </details>)}
          {service.moreHistory && <Button variant="quiet" isLoading={service.moreHistory.loading}
            onClick={service.moreHistory.load}>{t("Load more history")}</Button>}
        </section>
      </div>
    </div>
  </>;
}
