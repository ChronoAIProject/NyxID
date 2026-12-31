import { useEffect, useRef, type ReactNode } from "react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { durationLabel } from "./workspace-cma-creation";
import { when } from "./workspace-cma-link";

export function CmaTerms({ preset, connects }: { preset?: "guarded" | "autonomous" | null; connects?: boolean }) {
  return <>
    {preset !== undefined && <div className="space-y-1">
      <p>{preset === "guarded" ? t("Guarded · Starts read-only and asks when an action needs more.")
        : preset === "autonomous" ? t("Full access · Never asks.") : t("CMA hasn’t reported this agent’s rules.")}</p>
      <p className="type-secondary text-text-secondary">{t("Change these rules in the agent’s settings in CMA. Auto and Ask every time aren’t available for CMA agents.")}</p>
    </div>}
    {connects && <p>{t("Confirming also connects CMA to this workspace.")}</p>}
    <p>{t("Only you can give this agent work.")}</p>
    <div className="space-y-2 rounded-xl border border-line p-3">
      <p>{t("Earlier chats with this agent can influence its work. Later chats can see it. Consider using a separate agent.")}</p>
      <p>{t("People in this workspace can read the agent’s final answers.")}</p>
    </div>
  </>;
}

export function CreationTerms({ connects, days, until, preset }: {
  connects: boolean; days: number; until?: string | null; preset?: "guarded" | "autonomous";
}) {
  return <div className="space-y-2 type-body">
    <p>{t("Your CMA account pays.")} {until ? t("Permission ends {{date}}.", { date: when(until) })
      : t("Permission ends {{duration}} after it’s granted.", { duration: durationLabel(days) })}</p>
    <p>{t("Your confirmation lasts 30 minutes, including time spent signing in.")}</p>
    {!connects && <p>{t("CMA is already connected to this workspace.")}</p>}
    <CmaTerms connects={connects} preset={preset} />
  </div>;
}

export function StepTitle({ children }: { children: ReactNode }) {
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => { title.current?.focus(); }, []);
  return <h3 ref={title} tabIndex={-1} className="type-section-heading outline-none">{children}</h3>;
}
