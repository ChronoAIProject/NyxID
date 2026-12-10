import { useCallback, useEffect, useRef, useState } from "react";
import { Link, useNavigate, useRouter } from "@tanstack/react-router";
import { MarkdownContent } from "./blocks/text-block";
import { z } from "zod";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { claimSkillSetup, readTemplateLaunch, saveTemplateLaunch } from "@/lib/assistant/skill-template-handoff";
import { templateFailure, templateRequest, type TemplateFailure } from "@/lib/assistant/skillset-requests";
import type { SkillTemplate, SkillTemplateIdentity } from "@/lib/assistant/skill-templates";
import { templateOverviewSchema, type TemplateOverview, type SkillsetOverviewData } from "@/schemas/skillset-templates";
import { useAuthStore } from "@/stores/auth-store";
import { SkillTemplateOverview } from "./skill-template-overview";

const startedSchema = z.object({ id: z.string().regex(/^nyxa-[0-9a-f]{32}$/) });
type Phase = "loading" | "ready" | "starting" | "checking" | "cancelled" | "error";

export function PinnedSkillsetOverview({ template, conversationId }: { readonly template: SkillTemplateIdentity; readonly conversationId: string }) {
  const { t } = useUiTranslation();
  const [visited, setVisited] = useState(false);
  return <details className="rounded-xl border border-hairline bg-card p-4" onToggle={(event) => {
    if (event.currentTarget.open) setVisited(true);
  }}><summary className="cursor-pointer type-row-title">{t("Workflow overview")}</summary>
    {visited && <div className="pt-4"><SkillsetOverview template={template} conversationId={conversationId} /></div>}
  </details>;
}

export function SkillsetContent({ data }: { readonly data: SkillsetOverviewData }) {
  const { t } = useUiTranslation();
  return <section aria-label={t("Skillset overview")} className="space-y-5">
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div><h2 className="type-section-heading">{data.template.title}</h2>{data.author?.name && <p className="type-secondary text-muted-foreground">{t("By {{name}}", { name: data.author.name })}</p>}</div>
      <Badge variant="secondary">{t("Ornn skillset · v{{version}}", { version: data.reference.version })}</Badge>
    </div>
    {data.description && <p className="whitespace-pre-wrap type-body text-muted-foreground">{data.description}</p>}
    {data.outline ? <>
      <div className="whitespace-pre-wrap type-body text-muted-foreground">{data.outline.overview}</div>
      <div className="space-y-3"><h3 className="type-card-title">{t("Approach")}</h3>
        <ol className="space-y-4">{data.outline.steps.map((step, index) => <li key={step.id} className="flex gap-3">
          <span aria-hidden="true" className="type-row-title text-text-tertiary">{index + 1}.</span>
          <div className="min-w-0 space-y-1"><h4 className="type-row-title">{step.title}</h4><p className="type-body text-muted-foreground">{step.text}</p>
            <div className="flex flex-wrap gap-2 type-secondary text-text-tertiary">{step.uses && <span>{t("Uses: {{name}}", { name: step.uses.name })}</span>}{step.asks_you && <span>{t("Asks you")}</span>}</div>
          </div>
        </li>)}</ol>
      </div>
      {(data.outline.needs || data.outline.produces) && <dl className="space-y-2 type-body">{data.outline.needs && <div><dt className="type-row-title">{t("Needs")}</dt><dd className="text-muted-foreground">{data.outline.needs}</dd></div>}{data.outline.produces && <div><dt className="type-row-title">{t("Produces")}</dt><dd className="text-muted-foreground">{data.outline.produces}</dd></div>}</dl>}
      {data.details && <div className="space-y-3 break-words type-body text-muted-foreground"><MarkdownContent text={data.details} nestedHeadings /></div>}
    </> : <pre className="whitespace-pre-wrap break-words font-sans type-body text-muted-foreground">{data.instructions}</pre>}
    <div className="space-y-3"><h3 className="type-card-title">{t("Members")}</h3><ul className="divide-y divide-hairline rounded-lg border border-hairline">{data.members.map((member) => <li key={member.skill_id} className="space-y-1 px-3 py-3"><p className="type-row-title">{member.name} <span className="type-secondary text-text-tertiary">{member.version}</span></p>{member.description && <p className="type-body text-muted-foreground">{member.description}</p>}</li>)}</ul><p className="type-secondary text-text-tertiary">{t("{{count}} transitive dependencies", { count: data.transitive_count })}</p></div>
  </section>;
}

function LearnBackLink() {
  const { t } = useUiTranslation();
  const router = useRouter();
  const hash = router.state.location.state.learnOriginHash;
  return <Button asChild variant="ghost"><Link to="/assistant/learn" hash={hash} onClick={(event) => {
    if (hash === undefined || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    router.history.back();
  }}>{t("Back")}</Link></Button>;
}

export function SkillsetOverview({ template, setupId, conversationId, available = true, fromLearn = false }: {
  readonly template: SkillTemplateIdentity;
  readonly setupId?: string;
  readonly conversationId?: string;
  readonly available?: boolean;
  readonly fromLearn?: boolean;
}) {
  const { t } = useUiTranslation();
  const owner = useAuthStore((s) => s.user?.id);
  const navigate = useNavigate();
  const content = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (fromLearn) content.current?.focus({ preventScroll: true });
  }, [fromLearn, template.slug]);
  const [phase, setPhase] = useState<Phase>(available ? "loading" : "error");
  const [storedData, setData] = useState<{ owner: string; data: TemplateOverview }>();
  const data = storedData && storedData.owner === owner ? storedData.data : undefined;
  const [failure, setFailure] = useState<TemplateFailure>();
  const [readbackEmpty, setReadbackEmpty] = useState(false);
  const active = useRef<AbortController | null>(null);
  const mounted = useRef(false);
  const starting = useRef(false);
  const auto = useRef(false);
  const autoChecked = useRef(false);
  const autoIdentity = useRef<string | undefined>(undefined);
  const automaticStarted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; active.current?.abort(); }; }, []);
  useEffect(() => {
    const identity = `${owner}:${setupId}:${template.slug}`;
    if (autoIdentity.current !== identity) {
      autoIdentity.current = identity;
      autoChecked.current = false; auto.current = false; automaticStarted.current = false;
    }
    if (!owner || !setupId || autoChecked.current || conversationId) return;
    autoChecked.current = true;
    const setup = { skill: template.slug, skillSetup: setupId };
    auto.current = claimSkillSetup(setup, owner) || Boolean(readTemplateLaunch(setup, owner));
  }, [owner, setupId, template.slug, conversationId]);

  const operation = useCallback(() => {
    active.current?.abort();
    const controller = new AbortController(); active.current = controller;
    const revision = getAssistantIdentityRevision();
    const current = () => mounted.current && active.current === controller && owner === useAuthStore.getState().user?.id && revision === getAssistantIdentityRevision();
    const guard = () => { if (!current()) throw new DOMException("Template authority changed", "AbortError"); };
    return { controller, current, guard };
  }, [owner]);
  const open = useCallback(async (id: string) => {
    await navigate({ to: "/assistant", search: { c: id, template: template.slug }, replace: true });
  }, [navigate, template.slug]);

  const load = useCallback(async (checking = false, startFailure?: TemplateFailure) => {
    if (!owner || !available) return;
    const { controller, current, guard } = operation();
    setPhase(checking ? "checking" : "loading"); setFailure(undefined);
    const query = new URLSearchParams(conversationId ? { conversation: conversationId } : setupId ? { setup: setupId } : {});
    try {
      const result = templateOverviewSchema.parse(await templateRequest(`/assistant/nyxagent/skill-templates/${template.slug}/overview?${query}`, controller, guard));
      guard(); setData({ owner, data: result }); setReadbackEmpty(checking && !result.launch && startFailure !== "catalog"); setFailure(checking && !result.launch ? startFailure : undefined); setPhase(checking && !result.launch && startFailure && startFailure !== "catalog" ? "error" : "ready");
      if (!conversationId && result.launch && ["queued", "running", "settled"].includes(result.launch.state)) await open(result.launch.conversation_id);
    } catch (error) {
      if (!current()) return;
      if (controller.signal.aborted && controller.signal.reason?.name !== "TimeoutError") setPhase("cancelled");
      else { setFailure(templateFailure(error)); setPhase("error"); }
    }
  }, [available, conversationId, operation, owner, setupId, template.slug, open]);
  useEffect(() => { void load(); return () => active.current?.abort(); }, [load]);

  const start = useCallback(async () => {
    if (!owner || !available || !setupId || starting.current || conversationId || !data || (!data.launch && !data.binding_revision)) return;
    starting.current = true;
    const { controller, current, guard } = operation();
    setPhase("starting"); setFailure(undefined); setReadbackEmpty(false);
    saveTemplateLaunch({ skill: template.slug, skillSetup: setupId }, owner);
    try {
      const result = startedSchema.parse(await templateRequest(`/assistant/nyxagent/skill-templates/${template.slug}/start`, controller, guard, { method: "POST", body: { setup_id: setupId, observed_binding_revision: data.binding_revision } }, 35_000));
      guard(); await open(result.id);
    } catch (error) {
      if (!current()) return;
      const failure = templateFailure(error, data?.kind);
      if (controller.signal.aborted || ["timeout", "unavailable", "retry"].includes(failure)) await load(true, controller.signal.aborted && controller.signal.reason?.name !== "TimeoutError" ? undefined : failure);
      else if (failure === "catalog") await load(true, failure);
      else { setFailure(failure); setPhase("error"); }
    } finally { starting.current = false; }
  }, [available, conversationId, data, load, open, operation, owner, setupId, template.slug]);
  useEffect(() => {
    if (phase === "ready" && data?.kind === "skill" && auto.current && !automaticStarted.current && !conversationId) {
      automaticStarted.current = true; void start();
    }
  }, [conversationId, data, phase, start]);

  const errors: Record<TemplateFailure, string> = {
    access: t("Your account can’t read this skillset. Check your Ornn access or choose another template."),
    mismatch: t("The published content does not match this template’s pinned version. Choose another template."),
    different: t("NyxBot has a different version of this skillset. Manage attached skillsets before starting."),
    full: t("NyxBot already has eight skillsets. Remove one in Skills before starting."),
    revision: t("Your skills changed. Reload this overview before starting."),
    catalog: t("This template changed. Review the refreshed overview before starting."),
    unavailable: t("This workflow is temporarily unavailable. Try again shortly."),
    timeout: t("This request timed out. Try again."),
    retry: data?.kind === "skill" ? t("NyxBot couldn’t start this skill. Try again.") : t("The overview could not be loaded. Try again."),
    legacy: t("NyxBot couldn’t add this skill. Check its pinned version and the available space in Skills."),
  };
  const conflict = failure === "legacy" || failure === "different" || failure === "full" || (data?.kind === "skillset" && ["different_pin", "capacity_full"].includes(data.attachment.state));
  const dead = data?.launch?.state === "cancelled" || data?.launch?.state === "unavailable";
  const busy = phase === "loading" || phase === "starting" || phase === "checking";
  return <div ref={content} role={fromLearn ? "region" : undefined} aria-label={fromLearn ? template.title() : undefined} tabIndex={fromLearn ? -1 : undefined} className="space-y-5" aria-busy={busy}>
    {data?.kind === "skillset" ? <SkillsetContent data={data} /> : data?.kind === "skill" ? <SkillTemplateOverview data={data} card={"inputs" in template ? template as SkillTemplate : undefined} /> : null}
    {!available && <p role="alert" className="type-body text-muted-foreground">{t("Enable NyxBot to use this template.")}</p>}
    {busy && <div className="flex flex-wrap items-center gap-3"><p role="status" className="type-body text-muted-foreground">{phase === "starting" ? t("Verifying and starting your workflow…") : phase === "checking" ? t("Checking whether Start finished…") : t("Reading the pinned Ornn overview…")}</p><Button variant="outline" onClick={() => active.current?.abort()}>{t("Cancel")}</Button></div>}
    {failure && <p role="alert" className="type-body text-destructive">{errors[failure]}</p>}
    {phase === "cancelled" && <p role="status" className="type-body text-muted-foreground">{t("Stopped waiting. You can retry when you’re ready.")}</p>}
    {readbackEmpty && <p role="status" className="type-body text-muted-foreground">{t("Start has not been confirmed. Retrying uses the same setup.")}</p>}
    {dead && <p role="status" className="type-body text-muted-foreground">{data.launch?.state === "cancelled" ? t("This start was cancelled. Choose another template to begin again.") : t("This saved workflow is unavailable. Review Skills before trying again.")}</p>}
    {data?.kind === "skillset" && !conversationId && !busy && !dead && <p className="type-secondary text-muted-foreground">{data.attachment.state === "attached" ? t("This exact skillset is attached to NyxBot.") : data.attachment.state === "not_attached" ? t("Start attaches this skillset to your personal NyxBot and opens one private thread.") : data.attachment.state === "different_pin" ? errors.different : errors.full}</p>}
    <div className="flex flex-wrap gap-2">
      {!conversationId && !busy && data && !dead && !conflict && phase === "ready" && <Button variant="primary" onClick={() => void start()}>{data.kind === "skill" ? t("Start skill") : data.attachment.state === "not_attached" ? t("Load & start") : t("Start")}</Button>}
      {!busy && (phase === "error" || phase === "cancelled") && <Button onClick={() => data?.kind === "skill" && failure !== "catalog" ? void start() : void load()}>{t("Retry")}</Button>}
      {(conflict || dead) && <Button asChild variant="outline"><Link to="/assistant" search={{ details: "skills" }}>{t("Manage NyxBot skills")}</Link></Button>}
      {!conversationId && (fromLearn ? <LearnBackLink /> : <Button asChild variant="ghost"><Link to="/testing">{busy ? t("Back") : t("Choose another template")}</Link></Button>)}
    </div>
  </div>;
}
