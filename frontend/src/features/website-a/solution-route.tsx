// A job's workflow as a route: one stop per step, each with its app icons. When the route scrolls into view a dot
// travels it once, easing into each stop and pausing there while the stop lights. Where the job stops for your OK
// only sometimes, that stretch of line is dashed and the usual path arcs over it.
import { useEffect, useRef, type CSSProperties } from "react";
import { UserCheck } from "lucide-react";
import { ChromeMark } from "./story-objects";
import { WorkflowMarks, workflowMarks } from "./solution-workflow-icons";

type Kind = "trigger" | "assistant" | "action" | "ok" | "result";
type FlowStep = { label: string; title: string; text: string };

// The copy lists every job's steps in this order.
const KINDS: Kind[] = ["trigger", "assistant", "action", "ok", "result"];
// An approval slot of "Not needed" means the job never stops to ask, so it is not a stop.
const isEmptyStep = (title: string) => title === "Not needed" || title === "不需要";
// This job asks before every order, so your OK is on its only path and nothing arcs over it.
const ALWAYS_ASKS = new Set(["back-office-clerk"]);

function StopIcon({ slug, kind }: { slug: string; kind: Kind }) {
  if (kind === "assistant") return <ChromeMark />;
  if (kind === "ok") return <UserCheck size={18} aria-hidden="true" />;
  const marks = workflowMarks[slug];
  const mark = kind === "trigger" ? marks?.[0] : kind === "action" ? marks?.[1] : marks?.[2];
  return <WorkflowMarks marks={mark ?? ["check"]} />;
}

export function SolutionRoute({ slug, flow }: { slug: string; flow: readonly FlowStep[] }) {
  const routeRef = useRef<HTMLDivElement>(null);
  const steps = flow.map((step, index) => ({ ...step, kind: KINDS[index] ?? "action" })).filter((step) => !isEmptyStep(step.title));
  const detour = steps.some((step) => step.kind === "ok") && !ALWAYS_ASKS.has(slug);

  // The HTML is the finished route, so it reads complete before scripts load and with reduced motion.
  // Once scripts run, the route is set back to its start ("ready") and plays when 40% of it is on screen.
  useEffect(() => {
    const route = routeRef.current;
    if (!route || typeof IntersectionObserver === "undefined") return;
    if (typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    route.dataset.motion = "ready";
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      route.dataset.motion = "run";
      observer.disconnect();
    }, { threshold: 0.4 });
    observer.observe(route);
    return () => {
      observer.disconnect();
      delete route.dataset.motion;
    };
  }, []);

  return (
    <div ref={routeRef} className={`st-route${detour ? " has-detour" : ""}`} style={{ "--n": steps.length } as CSSProperties}>
      <ol className="st-route-stops">
        {steps.map((step, index) => {
          const next = steps[index + 1];
          const dashed = detour && (step.kind === "ok" || next?.kind === "ok");
          return (
            <li key={step.label} className={step.kind === "ok" ? "is-ok" : undefined} style={{ "--i": index } as CSSProperties}>
              {next && (
                <>
                  <span className={`st-route-seg${dashed ? " is-dashed" : ""}`} aria-hidden="true"><i /></span>
                  <span className="st-route-dot" aria-hidden="true" />
                </>
              )}
              {detour && step.kind === "ok" && <span className="st-route-arc" aria-hidden="true" />}
              <span className="st-route-stop"><StopIcon slug={slug} kind={step.kind} /></span>
              <span className="st-route-label">{step.label}</span>
              <h3>{step.title}</h3>
              <p>{step.text}</p>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
