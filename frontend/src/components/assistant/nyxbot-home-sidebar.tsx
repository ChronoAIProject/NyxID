import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { Sparkle } from "lucide-react";
import { AgentAvatar, AgentAvatarStack } from "@/components/assistant/nyxbot-agent-avatar";
import { useNyxBotAgent } from "@/hooks/use-nyxbot-agents";
import { useTriggers } from "@/hooks/use-triggers";
import { agentTitle } from "@/lib/assistant/nyxbot-labels";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn, formatRelativeTime } from "@/lib/utils";
import type { AssistantAgent, AssistantGroup } from "@/schemas/assistant-nyxagent";
import type { TriggerResponse } from "@/schemas/triggers";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_ROW_PRESS } from "./ui/surfaces";
import { HeadingAction, HeadingLink, MoreButton, Quiet, Section, type WorkspacePath } from "./nyxbot-home-section";

const MEMORY_PREVIEW = 4;
const UP_NEXT_ROWS = 3;

export function MemoryPreview({
  nyxbot,
  onManage,
}: {
  readonly nyxbot: AssistantAgent | undefined;
  readonly onManage: () => void;
}) {
  useUiTranslation();
  const detail = useNyxBotAgent(nyxbot?.id);
  const notes = detail.data?.memory ?? [];
  return (
    <Section
      id="nyxbot-home-memory"
      title={translateUi("What NyxBot remembers")}
      action={<HeadingAction onClick={onManage} disabled={!nyxbot}>{translateUi("Manage")}</HeadingAction>}
    >
      {detail.isPending && nyxbot ? (
        <Quiet>{translateUi("Loading memory...")}</Quiet>
      ) : notes.length ? (
        <div className={ASSISTANT_LIST}>
          <ul aria-label={translateUi("NyxBot memory preview")} className="[&>*+*]:border-t [&>*+*]:border-line">
            {notes.slice(0, MEMORY_PREVIEW).map((note) => (
              <li key={note.id} className="flex items-start gap-3 px-4 py-[11px]">
                <Sparkle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0 text-violet-deep" />
                <p className="min-w-0 flex-1 line-clamp-3 type-body text-muted-foreground">{note.text}</p>
              </li>
            ))}
          </ul>
          {notes.length > MEMORY_PREVIEW ? (
            <MoreButton onClick={onManage} disabled={!nyxbot}>
              {translateUi("and {{value1}} more", { value1: notes.length - MEMORY_PREVIEW })}
            </MoreButton>
          ) : null}
        </div>
      ) : (
        <Quiet>{translateUi("Nothing yet. Tell NyxBot “Remember …” and it keeps that across every chat.")}</Quiet>
      )}
    </Section>
  );
}

export function CrewCard({
  group,
  onOpen,
}: {
  readonly group: AssistantGroup;
  readonly onOpen: () => void;
}) {
  useUiTranslation();
  const working = group.working_agent_ids.length;
  return (
    <li>
      <button
        type="button"
        onClick={onOpen}
        aria-label={translateUi("Open crew {{value1}}", { value1: group.name })}
        className={cn(ASSISTANT_BOX, ASSISTANT_ROW_PRESS, "assistant-ui flex w-full items-center gap-3 px-4 py-3.5 text-left hover:shadow-lift")}
      >
        <AgentAvatarStack agents={group.members} size="lg" max={3} ring="ring-box" />
        {/* The crew card (DESIGN.md "Assistant Home"): who is in the crew and
            when it last talked, with a working count when an agent is busy. */}
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-center gap-2">
            <span className="min-w-0 truncate type-card-title text-foreground">{group.name}</span>
            {working ? (
              <span className="ml-auto flex shrink-0 items-center gap-1.5 type-secondary text-muted-foreground">
                <span aria-hidden="true" className="size-1.5 rounded-full bg-done motion-safe:animate-pulse" />
                {working}{translateUi(" working")}</span>
            ) : null}
          </span>
          {/* The names shorten first; the time always stays in view. */}
          <span className="flex min-w-0 type-body text-muted-foreground">
            <span className="min-w-0 truncate">
              {group.owner?.type === "org" ? translateUi("{{name}} · ", { name: group.owner.name }) : ""}
              {group.members.map((member) => agentTitle(member)).join(", ")}
            </span>
            {group.last_message_at ? (
              <span className="shrink-0 whitespace-pre">{translateUi(" · {{value}}", { value: formatRelativeTime(group.last_message_at) })}</span>
            ) : null}
          </span>
        </span>
      </button>
    </li>
  );
}

/** Splits "8:00 AM" into its time and its small AM/PM, in the user's locale. */
function clockParts(date: Date): { readonly time: string; readonly period: string } {
  const parts = new Intl.DateTimeFormat(getFormattingLocale(), { hour: "numeric", minute: "2-digit" }).formatToParts(date);
  const period = parts.find((part) => part.type === "dayPeriod")?.value ?? "";
  const time = parts.filter((part) => part.type !== "dayPeriod").map((part) => part.value).join("").trim();
  return { time, period };
}

/** "Today", "Tomorrow" or the weekday and date. */
function dayLabel(date: Date, now: Date): string {
  const start = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((start(date) - start(now)) / 86_400_000);
  if (days <= 0) return translateUi("Today");
  if (days === 1) return translateUi("Tomorrow");
  return new Intl.DateTimeFormat(getFormattingLocale(), { weekday: "long", day: "numeric", month: "short" }).format(date);
}

interface UpcomingRun {
  readonly id: string;
  readonly label: string;
  readonly at: Date;
  readonly agent: AssistantAgent | undefined;
}

function upcomingRuns(triggers: readonly TriggerResponse[], agents: readonly AssistantAgent[], now: number): UpcomingRun[] {
  return triggers
    .filter((trigger) => trigger.status === "active" && trigger.next_run_at)
    .map((trigger) => ({
      id: trigger.id,
      label: trigger.label,
      at: new Date(trigger.next_run_at!),
      agent: trigger.delivery.type === "assistant"
        ? agents.find((agent) => agent.id === (trigger.delivery as { agent_id: string }).agent_id)
        : undefined,
    }))
    .filter((run) => !Number.isNaN(run.at.getTime()) && run.at.getTime() >= now - 60_000)
    .sort((a, b) => a.at.getTime() - b.at.getTime());
}

/** "Up next": the next automation run large, the following ones as rows. */
export function UpNext({
  agents,
  onNavigate,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly onNavigate?: (to: WorkspacePath) => void;
}) {
  useUiTranslation();
  const triggers = useTriggers();
  const [now] = useState(() => new Date());
  const runs = upcomingRuns(triggers.data?.triggers ?? [], agents, now.getTime()).slice(0, UP_NEXT_ROWS);
  const [first, ...rest] = runs;
  return (
    <Section
      id="nyxbot-home-up-next"
      title={translateUi("Up next")}
      action={<HeadingLink to="/assistant/automations" onNavigate={onNavigate}>{translateUi("All")}</HeadingLink>}
    >
      {triggers.isPending ? (
        <Quiet>{translateUi("Loading automations...")}</Quiet>
      ) : triggers.isError ? (
        <Quiet>{translateUi("Could not load automations.")}</Quiet>
      ) : !first ? (
        <Quiet>{translateUi("Nothing scheduled. Automations you set up show their next run here.")}</Quiet>
      ) : (
        <div className={ASSISTANT_LIST}>
          <div className="px-4 pt-4 pb-3.5">
            <p className="mb-1.5 type-assistant-count tracking-[0.02em] text-violet-deep">{dayLabel(first.at, now)}</p>
            <div className="flex items-center gap-3">
              <UpNextTime at={first.at} large />
              <div className="min-w-0 flex-1">
                <p className="truncate type-row-title text-foreground">{first.label}</p>
                {first.agent ? <p className="truncate type-secondary text-faint">{agentTitle(first.agent)}</p> : null}
              </div>
              {first.agent ? <AgentAvatar agent={first.agent} size="md" /> : null}
            </div>
          </div>
          {rest.length ? (
            <ul aria-label={translateUi("Later runs")} className="py-1">
              {rest.map((run) => (
                <li key={run.id} className="flex items-center gap-3 px-4 py-[9px]">
                  <UpNextTime at={run.at} />
                  <div className="min-w-0 flex-1">
                    <p className="truncate type-row-title text-foreground">{run.label}</p>
                    <p className="truncate type-secondary text-faint">
                      {dayLabel(run.at, now)}
                      {run.agent ? <> · {agentTitle(run.agent)}</> : null}
                    </p>
                  </div>
                  {run.agent ? <AgentAvatar agent={run.agent} size="md" /> : null}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      )}
    </Section>
  );
}

function UpNextTime({ at, large = false }: { readonly at: Date; readonly large?: boolean }) {
  const { time, period } = clockParts(at);
  return (
    <time
      dateTime={at.toISOString()}
      className={cn(
        "shrink-0 whitespace-nowrap tabular-nums",
        large ? "min-w-16 type-subheading tracking-[-0.02em] text-foreground" : "min-w-[42px] type-row-title text-muted-foreground",
      )}
    >
      {time}
      {period ? <small className="ml-[3px] type-secondary-strong tracking-normal text-muted-foreground">{period}</small> : null}
    </time>
  );
}
