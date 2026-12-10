// The home page's paper objects, sized for the story-page heroes. Each one shows a piece of a fictional job.
import type { ReactNode } from "react";

export function PaperObject({ children }: { children: ReactNode }) {
  return <div className="st-paper"><div className="st-paper-in">{children}</div></div>;
}

/** A chat message, cut like the home page's call slip. */
export function ChatSlip({ app, icon, title, note }: { app: string; icon?: string; title: ReactNode; note?: ReactNode }) {
  return <span className="st-paper-shape st-paper-call">
    <span className="st-paper-label">{icon && <img src={`/landing/nyx/icons/${icon}.svg`} width="14" height="14" alt="" />}{app}</span>
    <span className="st-paper-title">{title}</span>
    {note && <span className="st-paper-note">{note}</span>}
  </span>;
}

/** A calendar event as the app shows it: app name, then a violet-edged block with the title, time and guest. */
export function CalendarEvent({ app, icon, title, when, note }: { app: string; icon?: string; title: ReactNode; when: ReactNode; note?: ReactNode }) {
  return <span className="st-paper-shape st-paper-event">
    <span className="st-paper-label">{icon && <img src={`/landing/nyx/icons/${icon}.svg`} width="14" height="14" alt="" />}{app}</span>
    <span className="st-paper-event-body">
      <span className="st-paper-title">{title}</span>
      <span className="st-paper-note">{when}</span>
      {note && <span className="st-paper-note">{note}</span>}
    </span>
  </span>;
}

/** One entry from the activity log on an ink slip, in mono. */
export function LogSlip({ title, time, lines, status }: { title: ReactNode; time: ReactNode; lines: ReactNode[]; status: ReactNode }) {
  return <span className="st-paper-shape st-paper-log">
    <span className="st-paper-log-head"><span>{title}</span><span>{time}</span></span>
    {lines.map((line, index) => <span key={index} className="st-paper-log-line">{line}</span>)}
    <span className="st-paper-log-status">{status}</span>
  </span>;
}

/** The chrome N in a rounded-square frame, drawn in CSS. The home page keeps its WebGL version in a ring. */
export function ChromeMark() {
  return <span className="st-mark">
    <svg className="st-mark-ring" viewBox="0 0 100 100" aria-hidden="true">
      <rect className="st-mark-edge" x="1" y="1" width="98" height="98" rx="24" />
    </svg>
    <span className="st-mark-glow" aria-hidden="true" />
    <span className="st-mark-n" role="img" aria-label="NyxID" />
  </span>;
}
