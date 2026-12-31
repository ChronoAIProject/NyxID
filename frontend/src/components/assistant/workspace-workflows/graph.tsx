import { workspaceDate } from "@/lib/assistant/workspace-question";
import { useId, useState } from "react";
import { CheckCircle2, Circle, CircleAlert, Clock3, FileCheck2, List, Network, RotateCcw } from "lucide-react";
import { Link } from "@tanstack/react-router";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Candidate, Graph, Step } from "@/schemas/workspace-contracts";
import { AssistantButton as Button } from "../ui/button";
import { MapViewport, card, focus } from "../workspace-map/canvas";
import { nameOf, status, waiting, words } from "./words";

type Props = { graph: Graph; people: Candidate[]; workspace?: string };

function mark(step: Step) {
  switch (step.state) {
    case "done": return <CheckCircle2 className="size-4 shrink-0 text-done" />;
    case "failed": return <CircleAlert className="size-4 shrink-0 text-stop" />;
    case "waiting": return <Clock3 className="size-4 shrink-0 text-ask" />;
    case "stale": return <RotateCcw className="size-4 shrink-0 text-faint" />;
    default: return <Circle className="size-4 shrink-0 text-violet-deep" />;
  }
}

function stepName(s: Step) {
  return t("{{number}}. {{step}}", { number: s.number, step: words(s.name) });
}

function caption(step: Step) {
  if (step.waits_for) return waiting(step.waits_for);
  if (step.state === "planned" && step.role) return words(step.role);
  if (step.state === "done" && step.outcome) return status(step.outcome);
  return status(step.state);
}

function Evidence({ step, people }: { step: Step; people: Candidate[] }) {
  const e = step.evidence;
  if (!e) return <p className="type-secondary text-faint">{t("No evidence yet.")}</p>;
  return <section className="space-y-2 border-t border-line pt-3">
    <h4 className="flex items-center gap-2 type-body-strong"><FileCheck2 className="size-4" />{t("Evidence")}</h4>
    {e.by && <p>{nameOf(people, e.by)}</p>}
    {e.kind === "work" && <dl>{Object.entries(e.values).map(([key, value]) => <div key={key}>
      <dt className="type-secondary text-faint">{key}</dt>
      <dd className="whitespace-pre-wrap">{typeof value === "string" ? value : JSON.stringify(value)}</dd>
    </div>)}</dl>}
    {e.kind === "review" && <>
      <p>{e.approved ? t("Approved") : t("Changes requested")}</p>
      <p className="whitespace-pre-wrap">{e.findings}</p>
      {e.cut && <p>{t("Only part of the review is shown.")}</p>}
    </>}
    {e.kind === "check" && <>
      <p><code>{e.command}</code> · {e.passed ? t("Passed") : t("Failed")}</p>
      <p>{t("Exit code {{code}} · {{ms}} ms", { code: e.exit_code, ms: e.duration_ms })}</p>
      {e.commit && <p>{t("Commit")} <code>{e.commit}</code></p>}
      <p>{t("Output hash")} <code>{e.output_sha256}</code></p>
    </>}
    {e.kind === "decide" && <p>{words(e.choice)} · {workspaceDate(e.at)}</p>}
    {"run_id" in e && e.run_id && <p className="type-secondary text-faint">{e.run_id}</p>}
  </section>;
}

function Details({ step, graph, people, workspace }: Props & { step: Step }) {
  const ref = (id: string) => {
    const row = graph.nodes.find(n => n.id === id);
    return row ? stepName(row) : t("Details unavailable");
  };
  const before = graph.edges.filter(e => e.to === step.id).map(e => ref(e.from));
  const next = graph.edges.filter(e => e.from === step.id).map(e => ref(e.to));
  return <div className="space-y-2 type-body [overflow-wrap:anywhere]">
    <p className="flex items-center gap-2">{mark(step)}{status(step.state)}{step.outcome && step.outcome !== step.state && <> · {status(step.outcome)}</>}</p>
    {step.role && <p>{words(step.role)}</p>}
    {graph.run && <p>{nameOf(people, step.who)}</p>}
    {step.waits_for && <p className="text-ask">{waiting(step.waits_for)}</p>}
    {!!before.length && <p>{t("After {{steps}}", { steps: before.join(", ") })}</p>}
    {!!next.length && <p>{t("Next · {{steps}}", { steps: next.join(", ") })}</p>}
    {step.replaced_by && <p>{t("Replaced by {{step}}", { step: ref(step.replaced_by) })}</p>}
    {!!step.options?.length && <p>{t("Choices · {{choices}}", { choices: step.options.map(words).join(" / ") })}</p>}
    {step.subject && <p>{t("Result from {{step}}", { step: ref(step.subject.of) })}
      {step.subject.commit && <code className="block">{step.subject.commit}</code>}
      {step.subject.digest && <code className="block">{step.subject.digest}</code>}</p>}
    {graph.run && <Evidence step={step} people={people} />}
    {workspace && step.work_item_id && <Link className="type-action-link text-violet-deep" to="/assistant/workspaces"
      search={{ workspace, item: step.work_item_id, ask: step.ask_id }}>{step.key || t("Open work")}</Link>}
  </div>;
}

// The service assigns waves. Only draw adjacent connections. Long dependencies
// and returns stay beside their source, with both endpoints in the text view.
function Waves({ graph, rows, columns, select, people }: {
  graph: Graph; people: Candidate[]; rows: Step[][]; columns: number; select: (node: Step) => void;
}) {
  const id = useId();
  const positions = new Map<string, { x: number; y: number }>();
  const span = 272, pitch = 126;
  let top = 12;
  for (const row of rows) {
    const across = Math.min(row.length, columns);
    for (const [i, step] of row.entries()) {
      const width = Math.min(across, row.length - Math.floor(i / across) * across);
      positions.set(step.id, { x: (columns - width) * span / 2 + (i % across) * span + 16,
        y: top + Math.floor(i / across) * pitch });
    }
    top += Math.ceil(row.length / across) * pitch;
  }
  return <div className="relative mx-auto" style={{ width: columns * span + 16, height: top - 18 }}>
    <svg aria-hidden className="pointer-events-none absolute inset-0 size-full">
      <defs><marker id={id} markerWidth="7" markerHeight="7" refX="5" refY="3" orient="auto">
        <path d="M0 0L6 3L0 6Z" fill="var(--color-text-tertiary)" />
      </marker></defs>
      {graph.edges.map((e, i) => {
        const a = positions.get(e.from), b = positions.get(e.to);
        if (!a || !b || b.y - a.y !== pitch) return null;
        return <path key={i} d={`M${a.x + 128} ${a.y + 88} v10 Q${a.x + 128} ${a.y + 106} ${(a.x + b.x) / 2 + 128} ${a.y + 106} T${b.x + 128} ${b.y - 10} V${b.y - 2}`}
          fill="none" stroke="var(--color-text-tertiary)" strokeWidth="1.4" markerEnd={`url(#${id})`} />;
      })}
    </svg>
    {rows.flat().map(step => {
      const point = positions.get(step.id)!;
      const jumps = graph.edges.filter(e => e.from === step.id && (positions.get(e.to)?.y ?? point.y) - point.y !== pitch);
      const targets = jumps.flatMap(e => graph.nodes.find(n => n.id === e.to)?.number ?? []);
      const repeat = graph.nodes.find(n => n.number < step.number && n.ordered_in && n.ordered_in === step.ordered_in && n.name === step.name && n.wave !== step.wave);
      const note = targets.length ? t("To step {{number}}", { number: targets.join(", ") }) :
        repeat ? t("Repeat of step {{number}}", { number: repeat.number }) : null;
      return <button key={step.id} type="button" onClick={() => select(step)}
        className={`assistant-ui ${card} ${focus} flex flex-col justify-center gap-1 px-3 text-left hover:border-violet ${step.waits_for ? "border-ask" : ""}`}
        style={{ position: "absolute", width: 256, height: 88, left: point.x, top: point.y }}>
        <span className="flex w-full items-center gap-2 type-assistant-row-title">{mark(step)}<bdi className="truncate">{stepName(step)}</bdi></span>
        <span className="max-w-full truncate type-secondary text-muted-foreground">{caption(step)}{step.who && <> · {nameOf(people, step.who)}</>}</span>
        {note && <span className="flex items-center gap-1 type-secondary text-violet-deep"><RotateCcw className="size-3" />{note}</span>}
      </button>;
    })}
  </div>;
}

export function WorkflowGraph(props: Props) {
  const { graph } = props;
  const [outline, toggle] = useState(false);
  const [selected, select] = useState<string>();
  const node = graph.nodes.find(s => s.id === selected);
  const waves = new Map<number, Step[]>();
  for (const step of graph.nodes) {
    const wave = waves.get(step.wave) ?? [];
    wave.push(step);
    waves.set(step.wave, wave);
  }
  const rows = [...waves.entries()].sort(([a], [b]) => a - b).map(([, row]) => row);
  const ids = new Set(graph.nodes.map(n => n.id));
  const incomplete = graph.partial || graph.edges.some(e => !ids.has(e.from) || !ids.has(e.to));
  return <div className="min-w-0 rounded-[14px] border border-line p-3 md:overflow-hidden md:p-0">
    <MapViewport outline={outline} columns={Math.max(1, ...rows.map(r => r.length))} incomplete={incomplete}
      toolbar={<Button variant="quiet" onClick={() => toggle(!outline)}>
        {outline ? <><Network />{t("Graph view")}</> : <><List />{t("Step list")}</>}
      </Button>}>
      {columns => !rows.length ? <p className="p-4 type-body">{t("No steps yet.")}</p> : outline
        ? <ol className="divide-y divide-line md:px-4">{rows.flat().map(step => <li key={step.id} className="py-3">
          <h4 className="mb-2 type-assistant-row-title">{stepName(step)}</h4>
          <Details {...props} step={step} />
        </li>)}</ol>
        : <Waves graph={graph} rows={rows} people={props.people} columns={columns} select={s => select(s.id)} />}
    </MapViewport>
    <Dialog open={!!node} onOpenChange={open => { if (!open) select(undefined); }}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto [overflow-wrap:anywhere]" aria-describedby={undefined}>
        <DialogHeader><DialogTitle>{node && stepName(node)}</DialogTitle></DialogHeader>
        {node && <Details {...props} step={node} />}
      </DialogContent>
    </Dialog>
  </div>;
}
