import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { useWorkspacePages, useWorkspaceRead, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Item } from "@/schemas/assistant_workspaces";
import { builtIn, graph, safeWorkflowUrl, type Graph } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { ASSISTANT_BOX } from "../ui/surfaces";
import { words } from "./words";

export function Commit({ value, repository }: { value: string; repository?: string }) {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  const code = <code title={value}>{state === "failed" ? value : value.slice(0, 10)}</code>;
  return <span className="inline-flex max-w-full flex-wrap items-center gap-1">
    {repository && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value)
      ? <a className="type-action-link text-violet-deep" href={repository + "/commit/" + value} target="_blank" rel="noreferrer">{code}</a>
      : code}
    <Button variant="quiet" size="sm" onClick={async () => {
      try { await navigator.clipboard.writeText(value); setState("copied"); }
      catch { setState("failed"); }
    }}>{state === "copied" ? t("Copied") : t("Copy full commit ID")}</Button>
  </span>;
}

function repositoryOf(g?: Graph) {
  if (!g || g.partial) return;
  let repository: string | undefined;
  for (const { evidence } of g.nodes) {
    if (evidence?.kind !== "work" || !("link" in evidence.values)) continue;
    const link = evidence.values.link;
    if (typeof link !== "string" || !safeWorkflowUrl(link)) return;
    const url = new URL(link);
    const match = /^(\/[a-zA-Z0-9-]+\/[a-zA-Z0-9_.-]+)\/pull\/[1-9]\d*\/?$/.exec(url.pathname);
    if (url.origin !== "https://github.com" || !match) return;
    const current = url.origin + match[1];
    if (repository && repository.toLowerCase() !== current.toLowerCase()) return;
    repository = current;
  }
  return repository;
}

export function StoppedItem({ board, item }: { board: Board; item: Item }) {
  const entries = [...item.result?.open_points ?? [], ...item.result?.merges ?? []];
  const library = useWorkspacePages({ ...board, view: "built_in_contracts" }, builtIn, { enabled: entries.some(row => !!row.step) });
  const template = library.isSuccess && library.rows.some(b => b.version.hash === item.contract?.hash);
  const query = useWorkspaceRead({ ...board, view: "contract_graph", item: item.id }, graph,
    { enabled: entries.some(row => !!row.commit) });
  const g = query.isSuccess && query.data.run?.work_item_id === item.id && query.data.contract.hash === item.contract?.hash &&
    query.data.contract.id === item.contract.contract_id && query.data.contract.version === item.contract.version
    ? query.data : undefined;
  return <StoppedResult result={item.result} template={template} graph={g} workspace={board.workspace} />;
}

export function StoppedResult({ result, graph, workspace, template }: {
  result: Item["result"]; graph?: Graph; workspace: string; template?: boolean;
}) {
  if (!result || !(result.open_points?.length || result.merges?.length || result.partial || result.omitted)) return null;
  const repository = repositoryOf(graph);
  function rows(title: string, entries: NonNullable<typeof result>["open_points"]) {
    if (!entries?.length) return;
    return <>
      <h3 className="type-assistant-row-title">{title}</h3>
      <ol className="divide-y divide-line">{entries.map((row, index) => <li key={index} className="space-y-1 py-2">
        <div className="flex flex-wrap items-baseline gap-2 type-body-strong">
          {row.order != null && <span>#{row.order}</span>}
          {row.step && <bdi>{template ? words(row.step) : row.step}</bdi>}
          {row.work_item_id ? <Link className="type-action-link text-violet-deep" to="/assistant/workspaces"
            search={{ workspace, item: row.work_item_id }}><bdi>{row.key || t("Open work")}</bdi></Link> : <bdi>{row.key}</bdi>}
          {!row.step && !row.key && !row.work_item_id && row.order == null && t("Details unavailable")}
        </div>
        {row.reason && <p dir="auto" className="whitespace-pre-wrap">{row.reason}</p>}
        {row.findings && <p dir="auto" className="whitespace-pre-wrap">{row.findings}</p>}
        {row.cut && <p className="type-secondary">{t("Only part of the finding is shown.")}</p>}
        {row.report && <p dir="auto" className="whitespace-pre-wrap">{row.report}</p>}
        {row.commit && <Commit key={row.commit} value={row.commit} repository={repository} />}
      </li>)}</ol>
    </>;
  }
  return <section className={`${ASSISTANT_BOX} min-w-0 space-y-2 p-4 type-body [overflow-wrap:anywhere]`}>
    {result.partial && <p>{t("Only part of this result is visible.")}</p>}
    {!!result.omitted && <p>{t("Entries left out: {{count}}", { count: result.omitted })}</p>}
    {rows(t("Open points"), result.open_points)}
    {rows(t("Earlier merges"), result.merges)}
  </section>;
}
