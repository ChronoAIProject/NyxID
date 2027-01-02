import { useEffect, useState } from "react";
import type { Wait } from "@/schemas/workspace-map";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { scheduleDeadline } from "@/lib/schedule-deadline";
import { translateUi } from "@/i18n/use-ui-translation";

// Only link within the app. A question belongs to a specific work item.
export const workspaceQuestionPath = /^\/assistant\/workspaces(?:\?workspace=wsp_[0-7][0-9a-hjkmnp-tv-z]{25}(?:&item=wrk_[0-7][0-9a-hjkmnp-tv-z]{25}&ask=ask_[0-7][0-9a-hjkmnp-tv-z]{25})?)?$/;

export function passReason(code?: string | null, t = translateUi) {
  if (code == null) return undefined;
  switch (code) {
    case "no_credit": return t("Not enough credits");
    case "agent_stopped": return t("The agent is unavailable.");
    case "no_model": return t("No model is available.");
    case "limit_reached": return t("Limit reached");
    case "took_too_long": return t("The agent ran out of time.");
    case "cannot_judge": return t("The agent could not decide from the available information.");
    case "needs_person": return t("A person needs to decide.");
    case "no_answer_in_time": return t("No answer arrived in time.");
    case "gone": return t("The agent or person is no longer available.");
    case "no_access": return t("The agent did not have access.");
    case "disconnected": return t("The agent was offline or had no working workspace connection.");
    case "not_independent": return t("Someone who did not work on the result must review it.");
    case "not_coordinator": return t("The agent is no longer the coordinator.");
    case "other": return t("The agent could not answer.");
    default: return t("The question moved.");
  }
}

type TimedAsk = Pick<Wait, "created_at" | "escalates_at">;
export type EscalationContact = { id: string; name?: string };

export function workspaceDate(raw: string) {
  const value = new Date(raw);
  return Number.isNaN(value.getTime()) ? "" : value.toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
}

const showAfter = 10 * 60_000;

export function agentAskLine(ask: Pick<Wait, "kind" | "created_at" | "escalates_at" | "from">,
  key: string | undefined, contact: EscalationContact | undefined, now: number) {
  const title = ask.kind === "review"
    ? key ? translateUi("Asked to review {{key}}", { key }) : translateUi("Asked to review a work item")
    : ask.kind === "question"
      ? key ? translateUi("Asked a question about {{key}}", { key }) : translateUi("Asked a question about a work item")
      : key ? translateUi("Asked about {{key}}", { key }) : translateUi("Asked about a work item");
  if (!ask.created_at) return title;
  const parts = [title, translateUi("since {{time}}", { time: workspaceDate(ask.created_at) })];
  if (ask.escalates_at && now > Date.parse(ask.created_at) + showAfter && now < Date.parse(ask.escalates_at)) {
    const time = workspaceDate(ask.escalates_at);
    parts.push(contact && ask.from?.type === "member" && ask.from.id === contact.id
      ? translateUi("Ends at {{time}} if nobody answers", { time })
      : contact?.name ? translateUi("Moves to {{name}} at {{time}}", { name: contact.name, time })
        : translateUi("Moves on at {{time}}", { time }));
  }
  return parts.join(" · ");
}

export function useAskTime(asks: TimedAsk[], start?: string | null) {
  const [now, update] = useState(Date.now);
  const scheduled = Date.parse(start ?? "");
  let next = scheduled > now ? scheduled : Infinity;
  for (const ask of asks) {
    if (!ask.created_at || !ask.escalates_at) continue;
    const show = Date.parse(ask.created_at) + showAfter + 1;
    const end = Date.parse(ask.escalates_at);
    if (end > now && show < end) next = Math.min(next, show > now ? show : end);
  }
  useEffect(() => {
    if (Number.isFinite(next)) return scheduleDeadline(next, update);
  }, [next]);
  return now;
}

export function agentAsks(waits: Wait[]) {
  const byAgent = new Map<string, { oldest: Wait; count: number }>();
  for (const ask of waits) {
    if (ask.to.type !== "agent" || !ask.to.id) continue;
    const group = byAgent.get(ask.to.id);
    if (!group) byAgent.set(ask.to.id, { oldest: ask, count: 1 });
    else {
      group.count++;
      if (ask.created_at && (!group.oldest.created_at || Date.parse(ask.created_at) < Date.parse(group.oldest.created_at))) {
        group.oldest = ask;
      }
    }
  }
  return byAgent;
}
