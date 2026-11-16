import { CARD_ACTION_FOCUS, STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { ServiceOwnerAvatar } from "@/components/dashboard/service-owner-avatar";
import { useId, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { cardOutcomeText } from "@/lib/assistant/skill-run-copy";
import type { AssistantAgentKind } from "@/schemas/assistant-nyxagent";

/** One step of a NYX template outline, as the backend's outline reader returns it. */
export interface SkillTemplateStep {
  readonly id: string;
  readonly title: string;
  readonly text: string;
  readonly uses?: { readonly name: string; readonly version: string } | null;
  readonly asks_you?: boolean;
}

/** A parsed NYX template outline (`docs/SKILL_TEMPLATES.md`). */
export interface SkillTemplateOutline {
  readonly overview: string;
  readonly steps: readonly SkillTemplateStep[];
  readonly needs?: string | null;
  readonly produces?: string | null;
}

/**
 * Who wrote a skill, using the owner kinds NyxID already shows elsewhere: the
 * platform (system skills and platform service accounts), an organization, a
 * person, or one of the owner's agents that drafted it.
 */
export type SkillTemplateAuthor =
  | {
      readonly kind: "platform";
      readonly name: string;
      readonly service?: string | null;
      /** An Ornn system skill bound to a NyxID service, not only platform-published. */
      readonly system_skill?: boolean;
    }
  | { readonly kind: "organization"; readonly name: string; readonly avatarUrl?: string | null }
  | { readonly kind: "person"; readonly name: string }
  | {
      readonly kind: "agent";
      readonly name: string;
      readonly agent: { readonly id: string; readonly name: string; readonly kind: AssistantAgentKind };
    };

function AuthorLine({ author }: { readonly author: SkillTemplateAuthor }) {
  const { t } = useUiTranslation();
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
      {author.kind === "agent" ? (
        <AgentAvatar agent={author.agent} size="sm" />
      ) : (
        <ServiceOwnerAvatar
          type={author.kind === "organization" ? "org" : author.kind === "platform" ? "platform" : "personal"}
          name={author.name}
          avatarUrl={author.kind === "organization" ? author.avatarUrl : null}
        />
      )}
      <span className="type-secondary min-w-0 break-words text-text-tertiary">
        {author.kind === "agent" ? t("Drafted by {{name}}", { name: author.name }) : t("By {{name}}", { name: author.name })}
      </span>
      {author.kind === "platform" && author.system_skill ? (
        <Badge variant="accent">
          {author.service ? t("System skill for {{service}}", { service: author.service }) : t("System skill")}
        </Badge>
      ) : null}
    </div>
  );
}

/** Where a suggested card stands (`unknown` for a state this client does not know). */
export type SkillCardState =
  | "open"
  | "starting"
  | "attaching"
  | "started"
  | "dismissed"
  | "replaced"
  | "stale"
  | "unknown";

export interface SkillTemplateCardProps {
  readonly name: string;
  readonly version: string;
  readonly kind: "skill" | "skillset";
  readonly author?: SkillTemplateAuthor | null;
  /** Skillset members, by name. */
  readonly members?: readonly string[];
  /** `null` when the skill has no valid outline. */
  readonly outline: SkillTemplateOutline | null;
  /** The skill is not attached yet, so starting attaches it first. */
  readonly needsAttach?: boolean;
  /** The owner already started this skill from the card. */
  readonly started?: boolean;
  readonly onStart?: () => void;
  readonly onDismiss?: () => void;
  /** Hide Not now / Start where the surrounding view owns the actions. */
  readonly actions?: boolean;
  /** The card's state; defaults to `started` or `open` from `started`. */
  readonly state?: SkillCardState;
  /** Why it is stale or left an in-flight state (a fixed code, translated here). */
  readonly outcome?: string | null;
  /** Why the agent suggested it (the agent's words, plain text). */
  readonly reason?: string | null;
  /** The owner already asked for an updated suggestion. */
  readonly refreshPending?: boolean;
  readonly onRefresh?: () => void;
  /** An action on this card is in flight. */
  readonly busy?: boolean;
  /** A translated failure of the last action on this card. */
  readonly error?: string | null;
  /** A translated note about the last action's answer. */
  readonly notice?: string | null;
  /** Name, reason and actions only (alternatives and closed cards). */
  readonly compact?: boolean;
  /** A compact card the owner can expand to its full outline. */
  readonly expandable?: boolean;
  /** Translated: why Start is not offered while another skill starts or runs. */
  readonly blocked?: string | null;
  /** The small label above the name; defaults to Skill or Skillset. */
  readonly label?: string;
}

/** Overview paragraphs: blank lines separate paragraphs, single line breaks are wrapping. */
function paragraphs(text: string): string[] {
  return text
    .split(/\n\s*\n/)
    .map((paragraph) => paragraph.replace(/\s*\n\s*/g, " ").trim())
    .filter(Boolean);
}

/**
 * A skill card: the skill's own outline (never reworded), so the owner can
 * decide whether to start it. All text comes from the skill package and is
 * rendered as plain text. Starting is a choice, not an approval: actions in
 * the run still go through their own confirmations.
 */
export function SkillTemplateCard({
  name,
  version,
  kind,
  author = null,
  members = [],
  outline,
  needsAttach = false,
  started = false,
  onStart,
  onDismiss,
  actions = true,
  state = started ? "started" : "open",
  outcome = null,
  reason = null,
  refreshPending = false,
  onRefresh,
  busy = false,
  error = null,
  notice = null,
  compact: compactCard = state === "started" || state === "dismissed" || state === "replaced",
  expandable = false,
  blocked = null,
  label: heading,
}: SkillTemplateCardProps) {
  const { t } = useUiTranslation();
  const [expanded, setExpanded] = useState(false);
  const outlineId = useId();
  const compact = compactCard && !(expandable && expanded);
  const label =
    heading ??
    (kind === "skillset"
      ? t("Skillset · {{count}} skills", { count: members.length })
      : t("Skill"));
  const outcomeLine = cardOutcomeText(outcome);
  return (
    <section
      aria-label={kind === "skillset" ? t("{{name}} skillset", { name }) : t("{{name}} skill", { name })}
      className={`${STATUS_CARD_MAX_W} space-y-3 rounded-xl border border-border/50 bg-card p-4`}
    >
      <div className="space-y-1">
        <p className="type-group-label uppercase tracking-[1.5px] text-text-tertiary">{label}</p>
        <p className="type-card-title break-words text-foreground">
          {name} <span className="font-mono font-normal text-text-tertiary">{version}</span>
        </p>
        {author ? <AuthorLine author={author} /> : null}
        {reason ? <p className="type-secondary break-words text-muted-foreground">{reason}</p> : null}
        {compactCard && expandable && outline ? (
          <Button
            variant="link"
            size="sm"
            className={`${CARD_ACTION_FOCUS} h-auto min-h-control p-0`}
            aria-expanded={expanded}
            aria-controls={outlineId}
            onClick={() => setExpanded((value) => !value)}
          >
            {expanded ? t("Hide what it does") : t("Show what it does")}
          </Button>
        ) : null}
      </div>

      {compact ? null : outline ? (
        <div id={outlineId} className="space-y-3">
          <div className="space-y-2">
            {paragraphs(outline.overview).map((paragraph, index) => (
              <p key={index} className="type-body break-words text-muted-foreground">
                {paragraph}
              </p>
            ))}
          </div>

          <ol aria-label={t("Steps")} className="space-y-2.5">
            {outline.steps.map((step, index) => (
              <li key={step.id} className="flex gap-2.5">
                <span
                  aria-hidden
                  className="type-secondary-emphasis mt-px flex size-5 shrink-0 items-center justify-center rounded-full border border-border text-text-tertiary"
                >
                  {index + 1}
                </span>
                <div className="min-w-0 flex-1 space-y-1">
                  <p className="break-words">
                    <span className="type-row-title text-foreground">{step.title}. </span>
                    <span className="type-body text-muted-foreground">{step.text}</span>
                  </p>
                  {step.uses || step.asks_you ? (
                    <div className="flex flex-wrap gap-1.5">
                      {step.uses ? (
                        <Badge variant="secondary" className="max-w-full break-all">
                          {t("Uses {{name}}", { name: step.uses.name })}
                          <span className="ml-1 font-mono font-normal text-text-tertiary">{step.uses.version}</span>
                        </Badge>
                      ) : null}
                      {step.asks_you ? <Badge variant="info">{t("Asks you")}</Badge> : null}
                    </div>
                  ) : null}
                </div>
              </li>
            ))}
          </ol>

          {outline.needs || outline.produces ? (
            <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 border-t border-border/50 pt-3">
              {outline.needs ? (
                <>
                  <dt className="type-group-label text-text-tertiary">{t("Needs")}</dt>
                  <dd className="type-secondary break-words text-muted-foreground">{outline.needs}</dd>
                </>
              ) : null}
              {outline.produces ? (
                <>
                  <dt className="type-group-label text-text-tertiary">{t("Produces")}</dt>
                  <dd className="type-secondary break-words text-muted-foreground">{outline.produces}</dd>
                </>
              ) : null}
            </dl>
          ) : null}
        </div>
      ) : (
        <p className="type-secondary rounded-lg border border-dashed border-border p-3 text-text-tertiary">
          {t("This skill has no NYX template outline. NyxBot explains it from its guidance instead.")}
        </p>
      )}

      {!compact && kind === "skillset" && members.length ? (
        <div className="space-y-1.5 border-t border-border/50 pt-3">
          <p className="type-group-label text-text-tertiary">{t("Included skills")}</p>
          <div className="flex flex-wrap gap-1.5">
            {members.map((member) => (
              <Badge key={member} variant="secondary" className="max-w-full break-all">
                {member}
              </Badge>
            ))}
          </div>
        </div>
      ) : null}

      {!actions ? null : (
        <CardFooter
          state={state}
          blocked={blocked}
          outline={outline !== null}
          needsAttach={needsAttach}
          outcomeLine={outcomeLine}
          refreshPending={refreshPending}
          busy={busy}
          onStart={onStart}
          onDismiss={onDismiss}
          onRefresh={onRefresh}
        />
      )}
      {actions && notice ? <p className="type-secondary text-right text-muted-foreground">{notice}</p> : null}
      {actions && error ? (
        <p role="alert" className="type-secondary text-right text-destructive">
          {error}
        </p>
      ) : null}
    </section>
  );
}

function CardFooter({
  state,
  blocked,
  outline,
  needsAttach,
  outcomeLine,
  refreshPending,
  busy,
  onStart,
  onDismiss,
  onRefresh,
}: {
  readonly state: SkillCardState;
  readonly blocked?: string | null;
  readonly outline: boolean;
  readonly needsAttach: boolean;
  readonly outcomeLine?: string;
  readonly refreshPending: boolean;
  readonly busy: boolean;
  readonly onStart?: () => void;
  readonly onDismiss?: () => void;
  readonly onRefresh?: () => void;
}) {
  const { t } = useUiTranslation();
  const line = (text: string, status = false) => (
    <p role={status ? "status" : undefined} className="type-secondary text-right text-text-tertiary">
      {text}
    </p>
  );
  switch (state) {
    case "started":
      return line(t("Started. Progress continues below."), true);
    case "starting":
      return line(t("Starting. It begins as soon as the agent is free."));
    case "attaching":
      return line(t("Adding the skill to the agent. Decide its action card in this chat to start."));
    case "dismissed":
      return line(t("Dismissed."));
    case "replaced":
      return line(t("Replaced by a newer suggestion."));
    case "unknown":
      return line(t("This suggestion can't be used in this version of NyxID."));
    case "stale":
      return (
        <div className="space-y-2">
          <p className="type-secondary text-right text-foreground">
            {t("This suggestion is out of date.")} {outcomeLine}
          </p>
          {refreshPending ? line(t("You asked the agent for an updated suggestion.")) : null}
          {onDismiss || (onRefresh && !refreshPending) ? (
            <div className="flex justify-end gap-2">
              {onDismiss ? (
                <Button className={CARD_ACTION_FOCUS} variant="outline" disabled={busy} onClick={onDismiss}>
                  {t("Not now")}
                </Button>
              ) : null}
              {onRefresh && !refreshPending ? (
                <Button className={CARD_ACTION_FOCUS} variant="primary" disabled={busy} onClick={onRefresh}>
                  {t("Refresh")}
                </Button>
              ) : null}
            </div>
          ) : null}
        </div>
      );
    case "open":
      return (
        <div className="space-y-2">
          {outcomeLine ? line(outcomeLine) : null}
          {blocked ? line(blocked) : null}
          <div className="flex justify-end gap-2">
            <Button className={CARD_ACTION_FOCUS} variant="outline" disabled={!onDismiss || busy} onClick={onDismiss}>
              {t("Not now")}
            </Button>
            <Button className={CARD_ACTION_FOCUS} variant="primary" disabled={!onStart || !outline || busy} onClick={onStart}>
              {needsAttach ? t("Add & start") : t("Start")}
            </Button>
          </div>
        </div>
      );
  }
}
