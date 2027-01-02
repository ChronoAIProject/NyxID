import { workspaceDate } from "@/lib/assistant/workspace-question";
import { cn } from "@/lib/utils";
import { useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { CheckCircle2, Circle, CircleAlert, Clock3, FileCheck2, List, Network, RotateCcw } from "lucide-react";
import { Link } from "@tanstack/react-router";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { knownNode, knownStep, releaseFor, safeWorkflowUrl, type Candidate, type Graph, type Step, type Version } from "@/schemas/workspace-contracts";
import { Commit } from "./stopped";
import { AssistantButton as Button } from "../ui/button";
import { MapViewport, card, focus } from "../workspace-map/canvas";
import { choiceLabel, isolate, other, nameOf, status, waiting, words } from "./words";

type Props = { graph: Graph; template?: boolean; version?: Version; templateNumber?: number; people: Candidate[]; workspace?: string;
  questions?: ReadonlyMap<string, ReactNode>;
  step?: string; onStep?: (step?: string) => void };

function outcome(step: Step) {
  if (step.state === "failed") return "failed";
  const e = step.evidence;
  if ((e?.kind === "check" || e?.kind === "review") && step.state !== "done" && step.state !== "stale") return;
  if (step.outcome === "failed" || step.outcome === "canceled") return step.outcome;
  if (e?.kind === "check" && (e.timed_out || !e.passed || e.exit_code !== 0 ||
      (step.subject?.commit && step.subject.commit !== e.commit))) return "failed";
  if (e?.kind === "review" && !e.approved) return "changes";
  return step.outcome;
}

function mark(step: Step) {
  switch (step.state) {
    case "done":
      if (knownNode(step) && ["passed", "approved", "chosen", "done"].includes(outcome(step) ?? ""))
        return <CheckCircle2 className="size-4 shrink-0 text-done" />;
      return outcome(step) === "failed" ? <CircleAlert className="size-4 shrink-0 text-stop" /> :
        <Circle className="size-4 shrink-0 text-faint" />;
    case "failed": return <CircleAlert className="size-4 shrink-0 text-stop" />;
    case "waiting": return <Clock3 className="size-4 shrink-0 text-ask" />;
    case "stale": return <RotateCcw className="size-4 shrink-0 text-faint" />;
    default: return <Circle className="size-4 shrink-0 text-violet-deep" />;
  }
}

function currentTemplate(graph: Graph, step: Step, template?: boolean) {
  return template && (step.version ?? graph.contract.version) === graph.contract.version;
}

function stepName(g: Graph, s: Step, template?: boolean) {
  const name = currentTemplate(g, s, template) ? words(s.name) : s.name;
  return t("{{number}}. {{step}}", { number: s.number, step: isolate(name) });
}

function resultLabel(step: Step, result: string) {
  return result === "failed" && step.evidence?.kind === "check" && step.evidence.timed_out ? t("Stopped at the time limit") : status(result);
}

function caption(step: Step, template?: boolean) {
  if (!knownStep(step.kind) && !["start", "end"].includes(step.kind)) return other(step.kind);
  const result = outcome(step);
  if (step.state === "stale" || step.state === "planned") {
    const role = step.state === "planned" && step.role;
    return [status(step.state), result && resultLabel(step, result), role && (template ? words(role) : role)].filter(Boolean).join(" · ");
  }
  if (step.waits_for) return waiting(step.waits_for);
  if (step.state === "done" && result) return resultLabel(step, result);
  if (step.state === "failed") return resultLabel(step, step.state);
  return status(step.state);
}

function replacement(g: Graph, s: Step, template?: boolean) {
  const row = g.nodes.find(n => n.id === s.replaced_by);
  return t("Replaced by {{step}}", { step: isolate(row ? stepName(g, row, template) : s.replaced_by!) });
}

function WorkValues({ values, step, version, template }: {
  values: Record<string, unknown>; step: Step; version?: Version; template?: boolean;
}) {
  const steps = version && (step.version ?? version.number) === version.number
    ? version.outline.steps.filter(s => s.kind === "work" && (step.step == null ? step.name === s.name : s.number === step.step))
    : [];
  const outputs = steps.length === 1 ? steps[0]?.gives : undefined;
  return <dl className="space-y-2">{Object.entries(values).map(([key, value]) => {
    const field = outputs?.find(g => g.name === key);
    const name = field?.description || key;
    const text = typeof value === "string" ? value : JSON.stringify(value);
    return <div key={key}>
      <dt className="type-body-strong"><bdi>{template ? words(name) : name}</bdi></dt>
      <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]" dir="auto">
        {field?.type === "url" && safeWorkflowUrl(text)
          ? <a href={text} className="type-action-link text-violet-deep" target="_blank" rel="noreferrer">{text}</a>
          : text.length > 500 || text.split("\n").length > 8
            ? <details><summary className="cursor-pointer">{t("Show full text")}</summary>{text}</details> : text}
      </dd>
    </div>;
  })}</dl>;
}

function Evidence({ step, people, dialog, template, version }: { version?: Version; step: Step; template?: boolean; people: Candidate[]; dialog?: boolean }) {
  const Heading = dialog ? "h3" : "h5";
  const e = step.evidence;
  const result = outcome(step);
  if (!e) return <p className="type-secondary text-faint">{t("No evidence yet.")}</p>;
  return <section className="space-y-2 border-t border-line pt-3">
    <Heading className="flex items-center gap-2 type-body-strong"><FileCheck2 className="size-4" />{t("Step evidence")}</Heading>
    {e.kind === "unknown" && <p>{other(e.name)}</p>}
    {"by" in e && e.by && <p><bdi>{nameOf(people, e.by)}</bdi></p>}
    {e.kind === "work" && <WorkValues step={step} version={version} template={template} values={e.values} />}
    {e.kind === "review" && <>
      {(result === "failed" || result === "approved" || result === "changes") && <p>{status(result)}</p>}
      <p className="whitespace-pre-wrap">{e.findings}</p>
      {e.cut && <p>{t("Only part of the review is shown.")}</p>}
    </>}
    {e.kind === "check" && <>
      <p><code>{e.command}</code>{(result === "failed" || result === "passed") && <> · {resultLabel(step, result)}</>}</p>
      {e.report?.trim() ? <p dir="auto" className="whitespace-pre-wrap">{e.report}</p>
        : e.reason && <p>{t("This check gave no report.")}</p>}
      <p>{t("Exit code {{code}} · {{ms}} ms", { code: e.exit_code, ms: e.duration_ms })}</p>
      {e.commit && <p>{t("Commit")} <Commit key={e.commit} value={e.commit} /></p>}
      {e.argv_sha256 && <p>{t("Command and arguments hash")} <code>{e.argv_sha256}</code></p>}
      {e.output_bytes != null && <p>{t("Raw output · {{size}} bytes", { size: e.output_bytes })}</p>}
      <p>{t("Raw output hash")} <code>{e.output_sha256}</code></p>
    </>}
    {e.kind === "decide" && <p>{t("Decided: {{choice}}", { choice: choiceLabel(e.choice, template) })} · {workspaceDate(e.at)}</p>}
    {"run_id" in e && e.run_id && <p className="type-secondary text-faint">{e.run_id}</p>}
  </section>;
}

function repeatOf(graph: Graph, step: Step) {
  const version = graph.contract.version;
  return graph.nodes.find(n => n.number < step.number && n.wave !== step.wave &&
    (n.version ?? version) === (step.version ?? version) &&
    (step.step != null ? n.step === step.step :
      n.step == null && n.ordered_in && n.ordered_in === step.ordered_in &&
      n.name === step.name && n.kind === step.kind && n.role === step.role));
}

function Details({ step, graph, version, templateNumber, people, workspace, questions, dialog, template: library }: Omit<Props, "step"> & { step: Step; dialog?: boolean }) {
  const template = currentTemplate(graph, step, library);
  const number = templateNumber ?? step.version ?? graph.contract.version;
  const result = outcome(step);
  const release = !graph.run && releaseFor(graph, step, version);
  const ref = (id: string) => {
    const row = graph.nodes.find(n => n.id === id);
    return row ? isolate(stepName(graph, row, library)) : t("Details unavailable");
  };
  const parallel = graph.nodes.filter(s => s.wave === step.wave && s.id !== step.id);
  const repeat = repeatOf(graph, step);
  const before = graph.edges.filter(e => e.to === step.id);
  const next = graph.edges.filter(e => e.from === step.id).map(e => ref(e.to));
  return <div className="space-y-2 type-body [overflow-wrap:anywhere]">
    <p className="flex items-center gap-2">{mark(step)}{resultLabel(step, step.state)}{result && result !== step.state && <> · {resultLabel(step, result)}</>}</p>
    {step.step != null ? <p>{t("Outline step {{step}} · Version {{version}}", { step: step.step, version: number })}</p>
      : step.version != null && <p>{t("Version {{number}}", { number })}</p>}
    {step.kind === "check" && <p>{t("Automated check")}</p>}
    {step.role && <p><bdi>{template ? words(step.role) : step.role}</bdi></p>}
    {!!parallel.length && <p>{t("In parallel with {{steps}}", { steps: parallel.map(s => ref(s.id)).join(", ") })}</p>}
    {repeat && <p>{t("Repeat of step {{number}}", { number: repeat.number })}</p>}
    {graph.run && <p><bdi>{nameOf(people, step.who)}</bdi></p>}
    {questions?.get(step.id) ?? (step.waits_for && <p className="text-ask">{waiting(step.waits_for)}</p>)}
    {!knownStep(step.kind) && !["start", "end"].includes(step.kind) && <p>{other(step.kind)}</p>}
    {before.map((e, i) => {
      const steps = ref(e.from);
      return <p key={i}>{e.kind === "after" ? t("After {{steps}}", { steps }) :
        e.kind === "result" ? t("Uses the result of {{steps}}", { steps }) :
        e.kind === "order" ? t("Ordered by {{steps}}", { steps }) : <>{other(e.kind)} · {steps}</>}</p>;
    })}
    {!!next.length && <p>{t("Next · {{steps}}", { steps: next.join(", ") })}</p>}
    {step.replaced_by && <p>{replacement(graph, step, library)}</p>}
    {!!step.options?.length && <p>{t("Choices · {{choices}}", { choices: step.options.map(c => choiceLabel(c, template)).join(" / ") })}</p>}
    {release && <p className="type-body-strong">{t("Continues with {{choice}}", { choice: choiceLabel(release, template) })}</p>}
    {step.subject && <p>{t("Result from {{step}}", { step: ref(step.subject.of) })}
      {step.subject.commit && (step.evidence?.kind !== "check" || step.subject.commit !== step.evidence.commit) &&
        <Commit key={step.subject.commit} value={step.subject.commit} />}
      {step.subject.digest && <code className="block">{step.subject.digest}</code>}</p>}
    {graph.run && <Evidence version={version?.number === (step.version ?? graph.contract.version) && version?.hash === graph.contract.hash ? version : undefined}
      template={template} dialog={dialog} step={step} people={people} />}
    {workspace && knownNode(step) && step.work_item_id && <Link className="type-action-link text-violet-deep" to="/assistant/workspaces"
      search={{ workspace, item: step.work_item_id, ask: questions?.has(step.id) ? undefined : step.ask_id }}>{step.key || t("Open work")}</Link>}
  </div>;
}

// Cards grow with display text. Measure before the map zoom transform and
// route connections around wrapped rows in the two outside gutters.
function Arrows({ graph, waves }: { graph: Graph; waves: Map<string, number> }) {
  const id = useId();
  const svg = useRef<SVGSVGElement>(null);
  const [paths, setPaths] = useState<string[]>([]);
  useLayoutEffect(() => {
    const root = svg.current?.parentElement;
    if (!root) return;
    const container = root;
    const cards = new Map(Array.from(root.querySelectorAll<HTMLElement>("[data-step]"), el => [el.dataset.step!, el]));
    function measure() {
      const right = container.offsetWidth - 8;
      setPaths(graph.edges.flatMap(edge => {
        const a = cards.get(edge.from), b = cards.get(edge.to);
        if (!a || !b || waves.get(edge.to) !== waves.get(edge.from)! + 1) return [];
        const x = a.offsetLeft + a.offsetWidth / 2, y = a.offsetTop + a.offsetHeight;
        const u = b.offsetLeft + b.offsetWidth / 2, v = b.offsetTop;
        const bottom = a.parentElement!.offsetTop + a.parentElement!.offsetHeight;
        const top = b.parentElement!.offsetTop;
        const middle = (top + bottom) / 2;
        const from = y < bottom ? `V${y + 10} H${right} V${middle}` : `V${middle}`;
        const to = v > top ? `H8 V${v - 12} H${u}` : `H${u}`;
        return [`M${x} ${y} ${from} ${to} V${v - 1}`];
      }));
    }
    measure();
    if (!window.ResizeObserver) return;
    const observer = new ResizeObserver(measure);
    observer.observe(root);
    for (const card of cards.values()) observer.observe(card);
    return () => observer.disconnect();
  }, [graph.edges, waves]);
  return <svg ref={svg} aria-hidden className="pointer-events-none absolute inset-0 size-full">
    <defs><marker id={id} markerWidth="7" markerHeight="7" refX="5" refY="3" orient="auto">
      <path d="M0 0L6 3L0 6Z" fill="var(--color-text-tertiary)" />
    </marker></defs>
    {paths.map((path, i) => <path key={i} d={path} fill="none" stroke="var(--color-text-tertiary)" strokeWidth="1.4" markerEnd={`url(#${id})`} />)}
  </svg>;
}

function Waves({ graph, version, rows, columns, select, people, template, questions }: Props & {
  rows: Step[][]; columns: number; select: (node: Step) => void;
}) {
  const waves = new Map(rows.flatMap((row, i) => row.map(s => [s.id, i] as const)));
  return <div className="relative mx-auto flex flex-col gap-10 py-3" style={{ width: columns * 272 + 24, paddingInline: 20 }}>
    <Arrows graph={graph} waves={waves} />
    {rows.map((row, i) => <div key={row[0]!.wave} className="flex flex-wrap justify-center gap-y-9" style={{ columnGap: 16 }}>
      {row.map(step => {
        const local = currentTemplate(graph, step, template);
        const outgoing = graph.edges.filter(e => e.from === step.id);
        const jumps = outgoing.length > 6 ? outgoing : outgoing.filter(e => waves.get(e.to) !== i + 1);
        const targets = jumps.flatMap(e => graph.nodes.find(n => n.id === e.to)?.number ?? []);
        const repeat = repeatOf(graph, step);
        const release = !graph.run && releaseFor(graph, step, version);
        const note = targets.length > 6 ? t("To step {{number}} and {{more}} more", { number: targets.slice(0, 6).join(", "), more: targets.length - 6 }) :
          targets.length ? t("To step {{number}}", { number: targets.join(", ") }) : null;
        const question = questions?.get(step.id);
        return <div key={step.id} data-step={step.id} className="flex flex-col" style={{ width: 256 }}>
          <button type="button" onClick={() => select(step)} style={{ minHeight: 88 }}
            className={cn("assistant-ui", card, focus, "flex grow flex-col justify-center gap-1 overflow-hidden px-3 py-2 text-left [overflow-wrap:anywhere] hover:bg-overlay",
              question && "rounded-b-none border-b-0 shadow-none",
              (step.waits_for || step.state === "waiting") && "border-ask")}>
            <span className="flex w-full items-center gap-2 type-assistant-row-title">{mark(step)}<bdi>{stepName(graph, step, template)}</bdi></span>
            {!question && <span className="max-w-full type-secondary text-muted-foreground">{caption(step, local)}</span>}
            {step.replaced_by && <span className="max-w-full type-secondary text-muted-foreground">{replacement(graph, step, template)}</span>}
            {step.who && <bdi className="max-w-full type-secondary text-muted-foreground">{nameOf(people, step.who)}</bdi>}
            {row.length > columns && <span className="type-secondary text-muted-foreground">{t("Parallel steps · {{numbers}}", { numbers: row.map(n => n.number).join(", ") })}</span>}
            {graph.run && step.evidence?.kind === "decide" && <span className="max-w-full type-secondary text-violet-deep">
              {t("Decided: {{choice}}", { choice: choiceLabel(step.evidence.choice, local) })}
            </span>}
            {release && <span className="max-w-full type-secondary text-violet-deep">{t("Continues with {{choice}}", { choice: choiceLabel(release, local) })}</span>}
            {repeat && <span className="type-secondary text-violet-deep"><RotateCcw className="mr-1 inline size-3" />{t("Repeat of step {{number}}", { number: repeat.number })}</span>}
            {note && <span className="max-w-full type-secondary text-violet-deep">{note}</span>}
          </button>
          {question && <div className="space-y-1 rounded-b-[14px] border border-t-0 border-ask bg-box px-3 pb-2">{question}</div>}
        </div>;
      })}
    </div>)}
  </div>;
}

export function WorkflowGraph(props: Props) {
  const { graph } = props;
  const [outline, toggle] = useState(false);
  const [localStep, setLocalStep] = useState<string>();
  const selected = props.onStep ? props.step : localStep;
  const select = props.onStep ?? setLocalStep;
  const root = useRef<HTMLDivElement>(null);
  const last = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    if (selected) last.current = selected;
  }, [selected]);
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
  return <div ref={root} className="min-w-0 rounded-[14px] border border-line p-3 md:overflow-hidden md:p-0">
    <MapViewport outline={outline} columns={Math.max(1, ...rows.map(r => r.length))} incomplete={incomplete}
      toolbar={<Button variant="quiet" onClick={() => toggle(!outline)}>
        {outline ? <><Network />{t("Graph view")}</> : <><List />{t("Step list")}</>}
      </Button>}>
      {columns => !rows.length ? <p className="p-4 type-body">{t("No steps yet.")}</p> : outline
        ? <ol className="divide-y divide-line md:px-4">{rows.flat().map(step => <li key={step.id} className="py-3">
          <h4 className="mb-2 type-assistant-row-title"><bdi>{stepName(graph, step, props.template)}</bdi></h4>
          <Details {...props} step={step} />
        </li>)}</ol>
        : <Waves {...props} rows={rows} columns={columns} select={s => select(s.id)} />}
    </MapViewport>
    <Dialog open={!!node} onOpenChange={open => { if (!open) select(undefined); }}>
      <DialogContent className="bg-panel md:max-h-[85dvh] [overflow-wrap:anywhere]" aria-describedby={undefined}
        onCloseAutoFocus={event => {
          event.preventDefault();
          const cards = root.current?.querySelectorAll<HTMLElement>("[data-step]");
          if (cards) Array.from(cards).find(b => b.dataset.step === last.current)?.querySelector("button")?.focus();
        }}>
        <DialogHeader><DialogTitle><bdi>{node && stepName(graph, node, props.template)}</bdi></DialogTitle></DialogHeader>
        <div className="pb-[max(1.25rem,env(safe-area-inset-bottom))] md:pb-0">
          {node && <Details {...props} step={node} dialog />}
        </div>
      </DialogContent>
    </Dialog>
  </div>;
}
