import { useRef, useState, type KeyboardEvent } from "react";
import { Check, RefreshCw } from "lucide-react";
import { toast } from "sonner";
import { Link } from "@tanstack/react-router";
import { Skeleton } from "@/components/ui/skeleton";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { connectorInitial } from "@/lib/assistant/plugins";
import { AgentAvatar } from "./nyxbot-agent-avatar";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_LIST, ASSISTANT_QUIET_BOX, PLUGIN_CARD, PLUGIN_GRID } from "./ui/surfaces";
import { EmptyNote, PageEnd, PluginSearch, Section } from "./plugin-grid";
import {
  useAgentSkills,
  useAttachLatestSkill,
  useSetAgentSkills,
  useSkillPages,
} from "@/hooks/use-agent-skills";
import { useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { agentTitle } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";

/** Skills an agent can hold at once. */
const SKILL_LIMIT = 16;

/** A skill's initials on a lilac tile. */
const SKILL_TILE =
  "flex size-10 shrink-0 items-center justify-center rounded-[11px] bg-lilac-soft type-body-strong text-violet-deep";

const FOCUS_RING = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep";

/**
 * The agent whose skills the tab manages: NyxBot unless the owner picks
 * another. A row of agent pills that works as one radio group: Tab reaches the
 * chosen pill, the arrow keys (and Home/End) move the choice. A long roster
 * scrolls sideways instead of wrapping.
 */
function SkillAgentPicker({
  agents,
  value,
  onChange,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly value: string;
  readonly onChange: (id: string) => void;
}) {
  useUiTranslation();
  const pills = useRef<(HTMLButtonElement | null)[]>([]);
  const chosen = Math.max(0, agents.findIndex((agent) => agent.id === value));
  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    const next = step !== undefined
      ? (index + step + agents.length) % agents.length
      : event.key === "Home" ? 0 : event.key === "End" ? agents.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    const agent = agents[next];
    if (!agent) return;
    onChange(agent.id);
    const pill = pills.current[next];
    pill?.focus();
    pill?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
  return (
    <div
      role="radiogroup"
      aria-label={translateUi("Agent for skills")}
      className="-m-1 flex gap-2 overflow-x-auto p-1 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
    >
      {agents.map((agent, index) => {
        const checked = index === chosen;
        return (
          <button
            key={agent.id}
            ref={(element) => {
              pills.current[index] = element;
            }}
            type="button"
            role="radio"
            aria-checked={checked}
            tabIndex={checked ? 0 : -1}
            onClick={() => onChange(agent.id)}
            onKeyDown={(event) => onKeyDown(event, index)}
            className={cn(
              "assistant-ui inline-flex h-10 max-w-[220px] shrink-0 cursor-pointer items-center gap-2 rounded-full border bg-box pr-3.5 pl-1.5 type-body text-foreground",
              "transition-[background-color,border-color,box-shadow,transform,translate,scale] duration-150 ease-out-strong active:scale-[0.97] active:duration-100 dark:backdrop-blur-[18px] dark:backdrop-saturate-[1.4]",
              checked
                ? "border-violet-deep shadow-[0_0_0_1px_var(--color-violet-deep)]"
                : "border-line hover:bg-overlay-strong",
              FOCUS_RING,
            )}
          >
            <AgentAvatar agent={agent} size="lg" className="h-7 w-7" />
            <span className="min-w-0 truncate">{agentTitle(agent)}</span>
          </button>
        );
      })}
    </div>
  );
}

interface SkillCardShape {
  readonly id: string;
  readonly name: string;
  readonly description: string;
}

export default function SkillsTab({
  agentId: initialAgentId,
}: {
  readonly agentId?: string;
}) {
  useUiTranslation();
  // The skill search lives in "Skill library" (mockup).
  const [query, setQuery] = useState("");
  const agents = useNyxBotAgents();
  // Destroyed agents and agents the owner cannot maintain keep their skills.
  const manageable = (agents.data?.agents ?? []).filter(
    (agent) => agent.status !== "destroyed" && agent.can_maintain !== false,
  );
  const [chosen, setChosen] = useState(initialAgentId ?? "");
  const agent =
    manageable.find((item) => item.id === chosen) ??
    manageable.find((item) => item.kind === "nyxbot") ??
    manageable[0];
  const agentId = agent?.id ?? "";
  const trimmed = query.trim();
  const search = useSkillPages(trimmed);
  const attached = useAgentSkills(agentId);
  const detach = useSetAgentSkills(agentId);
  const attach = useAttachLatestSkill(agentId);
  const pins = attached.data?.skills ?? [];
  const busy = !attached.data || detach.isPending || attach.isPending;
  const full = pins.length >= SKILL_LIMIT;
  const items = search.data?.pages.flatMap((page) => page.items) ?? [];
  const errors = [
    agents.error,
    attached.error,
    search.isFetchNextPageError ? null : search.error,
    attach.error,
    detach.error,
  ].filter((error): error is Error => Boolean(error));

  function card(skill: SkillCardShape) {
    const added = pins.some((pin) => pin.skill_id === skill.id);
    return (
      <article key={skill.id} data-plugin-card="" className={PLUGIN_CARD}>
        <div className="flex items-center gap-3">
          <span aria-hidden className={SKILL_TILE}>{connectorInitial(skill.name)}</span>
          <h3 title={skill.name} className="min-w-0 line-clamp-2 break-words type-card-title text-foreground">{skill.name}</h3>
        </div>
        {skill.description ? (
          <p title={skill.description} className="line-clamp-2 break-words type-body text-muted-foreground">{skill.description}</p>
        ) : null}
        <div className="mt-auto flex items-center gap-2 pt-1">
          {added ? (
            <>
              <span className="inline-flex h-[30px] items-center gap-1.5 type-row-title text-done">
                <Check aria-hidden className="size-[15px]" />{translateUi("Added")}</span>
              <AssistantButton variant="text" asChild className="-mr-[9px] ml-auto">
                <Link
                  to="/assistant"
                  search={{ agent: agentId, details: "skills" }}
                  aria-label={translateUi("View {{value1}}", { value1: skill.name })}
                >{translateUi("View")}</Link>
              </AssistantButton>
            </>
          ) : (
            <AssistantButton
              solid
              size="sm"
              disabled={busy || full}
              title={full ? translateUi("Detach a skill first") : undefined}
              aria-label={translateUi("Attach {{value1}}", { value1: skill.name })}
              onClick={() => {
                if (busy || !attached.data) return;
                if (full) {
                  toast.info(translateUi("This agent already has 16 skills. Detach one first."));
                  return;
                }
                attach.mutate({ skillId: skill.id, current: attached.data });
              }}
            >{translateUi("Attach")}</AssistantButton>
          )}
        </div>
      </article>
    );
  }

  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-col gap-5">
        {agents.isPending ? (
          <Skeleton className="h-10 w-44 rounded-full" />
        ) : manageable.length === 0 && !agents.error ? (
          <p className="type-body text-muted-foreground">{translateUi("No agent you can maintain is available.")}</p>
        ) : agent ? (
          <div>
            <SkillAgentPicker
              agents={manageable}
              value={agent.id}
              onChange={setChosen}
            />
          </div>
        ) : null}
        {errors.map((error, index) => (
          <p key={index} role="alert" className="type-body text-stop">
            {error.message}
          </p>
        ))}
      </div>
      {agent && attached.data ? (
        <Section
          title={translateUi("Attached to {{value1}}", { value1: agentTitle(agent) })}
          count={`${pins.length}/16`}
          label={translateUi("Attached to {{value1}} · {{value2}}/16", { value1: agentTitle(agent), value2: pins.length })}
        >
          {pins.length ? (
            <ul className={cn(ASSISTANT_LIST, "rounded-2xl")}>
              {pins.map((pin) => (
                <li key={pin.skill_id} className="flex items-center gap-3.5 px-4 py-3">
                  <span
                    aria-hidden
                    className={cn(SKILL_TILE, pin.disabled && "bg-overlay-strong text-faint")}
                  >{connectorInitial(pin.name)}</span>
                  <div className="min-w-0 flex-1">
                    <p title={pin.name} className={cn("truncate type-card-title", pin.disabled ? "text-muted-foreground" : "text-foreground")}>{pin.name}</p>
                    {pin.disabled ? (
                      <p className="type-secondary text-faint">{translateUi("Disabled")}</p>
                    ) : attached.data.metadata[pin.skill_id]?.description ? (
                      <p
                        title={attached.data.metadata[pin.skill_id]!.description}
                        className="line-clamp-2 break-words type-secondary text-muted-foreground"
                      >{attached.data.metadata[pin.skill_id]!.description}</p>
                    ) : null}
                  </div>
                  <span className="shrink-0 whitespace-nowrap type-secondary text-faint">{pin.version}</span>
                  <AssistantButton
                    variant="quiet"
                    disabled={busy}
                    aria-label={translateUi("Detach {{value1}}", { value1: pin.name })}
                    onClick={() =>
                      detach.mutate({
                        expected_revision: attached.data.revision,
                        skills: pins.filter(
                          (item) => item.skill_id !== pin.skill_id,
                        ),
                      })
                    }
                  >{translateUi("Detach")}</AssistantButton>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyNote title={translateUi("No skills attached")}>{translateUi("Search the catalog to attach one.")}</EmptyNote>
          )}
          <p className="mt-2.5 type-body text-faint">{translateUi("Versions, tests and edits live in the agent's settings.")}</p>
          {full ? (
            <p className="type-body text-ask">{translateUi("This agent already has 16 skills. Detach one first.")}</p>
          ) : null}
        </Section>
      ) : null}
      <Section title={translateUi("Skill library")}>
        <PluginSearch
          value={query}
          onChange={setQuery}
          label={translateUi("Find a skill")}
          placeholder={translateUi("Find a skill, like “weekly report”")}
        />
        {!trimmed && !items.length ? (
          <EmptyNote title={translateUi("Find a skill")}>{translateUi("Search by name or workflow to explore the Ornn catalog.")}</EmptyNote>
        ) : null}
        {trimmed && items.length === 0 && search.data ? (
          <div className={cn(ASSISTANT_QUIET_BOX, "rounded-2xl p-7 text-center")}>
            <p className="break-words type-card-title text-foreground">
              {translateUi("No skills match “{{value1}}”", { value1: trimmed })}
            </p>
            <p className="mt-1 type-body text-muted-foreground">
              {translateUi("Try a shorter word, or describe the job, like “invoices”.")}
            </p>
          </div>
        ) : null}
        {items.length > 0 && (
          <>
            <div className={PLUGIN_GRID}>
              {items.map(card)}
              {search.isFetchingNextPage && Array.from({ length: 4 }, (_, i) => (
                <Skeleton key={i} className="h-[150px] rounded-2xl" />
              ))}
            </div>
            {search.isFetchNextPageError ? (
              <div role="alert" className="mt-3 flex items-center gap-3 type-body text-stop">
                {translateUi("More skills could not be loaded.")}
                <AssistantButton variant="quiet" onClick={() => void search.fetchNextPage()}>
                  <RefreshCw aria-hidden />{translateUi("Retry")}
                </AssistantButton>
              </div>
            ) : !search.isFetching ? (
              <PageEnd more={search.hasNextPage} load={() => void search.fetchNextPage({ cancelRefetch: false })} />
            ) : null}
          </>
        )}
      </Section>
    </div>
  );
}
