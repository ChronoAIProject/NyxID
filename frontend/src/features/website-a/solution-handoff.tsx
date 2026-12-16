// The Solutions hero: the job tickets from the grid below, as a stack. The top ticket checks off its three
// steps, gets stamped, and slides away while the next one comes forward. It cycles through every job.
import { useEffect, useRef, useState, type AnimationEvent, type CSSProperties, type ReactNode } from "react";
import { Check, LockKeyhole } from "lucide-react";
import { ChannelMark, WorkflowMarks, workflowMarks } from "./solution-workflow-icons";
import copy from "./solution-story-copy.json";

type Language = keyof typeof copy;
type Job = (typeof copy)[Language][number];

const order = (i: number) => ({ "--i": i }) as CSSProperties;

// When each example job finished. The two that must ask first end waiting for your OK instead.
const FINISHED: Record<string, { en: string; zh: string } | "ask"> = {
  "restaurant-manager": { en: "Done · 11:42 PM", zh: "完成 · 23:42" },
  "help-desk": { en: "Done · 2:08 AM", zh: "完成 · 02:08" },
  "appointment-booker": "ask",
  "callback-queue": { en: "Done · 9:15 AM", zh: "完成 · 09:15" },
  "stock-analyst": { en: "Done · 4:05 PM", zh: "完成 · 16:05" },
  "news-aggregator": { en: "Done · 7:00 AM", zh: "完成 · 07:00" },
  "desk-researcher": { en: "Done · 3:30 PM", zh: "完成 · 15:30" },
  "x-lead-catcher": { en: "Done · 10:12 AM", zh: "完成 · 10:12" },
  "back-office-clerk": "ask",
};

function stampFor(slug: string, language: Language) {
  const finished = FINISHED[slug];
  if (finished === "ask") return { text: language === "zh" ? "等你确认" : "Waiting for your OK", waiting: true };
  return { text: finished?.[language] ?? (language === "zh" ? "完成" : "Done"), waiting: false };
}

/** One ticket, cut like the job tickets in the grid below. Its base style is the finished state; motion only plays it in. */
function HandoffTicket({ job, language }: { job: Job; language: Language }) {
  const stamp = stampFor(job.slug, language);
  return (
    <div className="st-handoff-ticket">
      <p className="st-handoff-from">
        {job.channels.split(",").map((channel) => (
          <ChannelMark key={channel} channel={channel} />
        ))}
        <span>{job.channels.replaceAll(",", " / ")}</span>
      </p>
      <p className="st-handoff-title">{job.title}</p>
      <ol className="st-handoff-lines">
        {[0, 2, 4].map((step, line) => (
          <li key={step} style={{ "--line": line } as CSSProperties}>
            <WorkflowMarks marks={workflowMarks[job.slug]?.[line] ?? ["check"]} />
            <span>{job.flow[step]?.title}</span>
            <Check className="st-handoff-tick" size={15} aria-hidden="true" />
          </li>
        ))}
      </ol>
      <p className="st-handoff-foot">
        <span>
          <LockKeyhole size={13} aria-hidden="true" />
          {job.never}
        </span>
      </p>
      <span className={`st-handoff-stamp${stamp.waiting ? " is-waiting" : ""}`}>{stamp.text}</span>
    </div>
  );
}

export function SolutionsHandoffHero({ eyebrow, title, description, language }: { eyebrow: ReactNode; title: ReactNode; description: ReactNode; language: Language }) {
  const jobs = copy[language];
  const [count, setCount] = useState(0);
  const [leaving, setLeaving] = useState<number | null>(null);
  const stackRef = useRef<HTMLDivElement>(null);
  const front = jobs[count % jobs.length];
  const gone = leaving === null ? undefined : jobs[leaving % jobs.length];

  // The cycle holds still while the stack is off screen; CSS pauses on the same attribute.
  useEffect(() => {
    const stack = stackRef.current;
    if (!stack || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver((entries) => {
      const visible = entries.some((entry) => entry.isIntersecting);
      stack.toggleAttribute("data-paused", !visible);
    });
    observer.observe(stack);
    return () => observer.disconnect();
  }, []);

  // The front ticket's hold animation is the only clock: when it ends, that ticket leaves and the next comes forward.
  // One clock means hover, off-screen and background tabs pause everything together, and nothing drifts.
  function onFrontEnd(event: AnimationEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget || event.animationName !== "st-handoff-hold") return;
    setLeaving(count);
    setCount((value) => value + 1);
  }

  function onLeftEnd(event: AnimationEvent<HTMLDivElement>) {
    if (event.target === event.currentTarget) setLeaving(null);
  }

  if (!front) return null;
  const stamp = stampFor(front.slug, language);
  return (
    <section className="st-hero st-ground st-handoff">
      <div className="st-ground-glow" aria-hidden="true" />
      <div className="st-wrap st-handoff-layout">
        <div>
          <p className="st-ground-label st-rise" style={order(0)}>{eyebrow}</p>
          <h1 className="st-rise" style={order(1)}>{title}</h1>
          <p className="st-lead st-rise" style={order(2)}>{description}</p>
        </div>
        <div className="st-handoff-scene st-rise" style={order(3)}>
          <div
            ref={stackRef}
            className="st-handoff-stack"
            role="img"
            aria-label={language === "zh" ? `一叠工作单。最上面的“${front.title}”逐步完成，并盖上：${stamp.text}。` : `A stack of job tickets. The top one, ${front.title}, checks off its steps and is stamped: ${stamp.text}.`}
          >
            {/* The two tickets behind are blank paper, so no text peeks out from under the top one. */}
            <div className="st-handoff-wrap is-depth-2" aria-hidden="true"><div className="st-handoff-ticket is-blank" /></div>
            <div className="st-handoff-wrap is-depth-1" aria-hidden="true"><div className="st-handoff-ticket is-blank" /></div>
            {/* Keyed by the count, so each ticket mounts fresh and plays its own steps. The first one waits for the hero to land. */}
            <div key={count} className={`st-handoff-wrap is-front${count === 0 ? " is-first" : ""}`} aria-hidden="true" onAnimationEnd={onFrontEnd}>
              <HandoffTicket job={front} language={language} />
            </div>
            {gone && (
              <div key={`left-${leaving}`} className="st-handoff-wrap is-leaving" aria-hidden="true" onAnimationEnd={onLeftEnd}>
                <HandoffTicket job={gone} language={language} />
              </div>
            )}
          </div>
          <p className="st-handoff-count" aria-hidden="true">
            <span>{String((count % jobs.length) + 1).padStart(2, "0")}</span> / {jobs.length} {language === "zh" ? "个工作" : "jobs"}
          </p>
        </div>
      </div>
    </section>
  );
}
