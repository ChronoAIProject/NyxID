import { useMutation, useQuery } from "@tanstack/react-query";
import { z } from "zod";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { useFeature } from "@/hooks/use-feature-flag";
import { guard, planIssue, type Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { templateContent } from "@/schemas/workspace-setup";
import { useAuthStore } from "@/stores/auth-store";
import { TeamDiagram } from "../workspace-map/team";
import { AssistantButton as Button } from "../ui/button";
import { Problem } from "./common";

const words = z.string();
const review = z.discriminatedUnion("decision", [
  z.object({ decision: z.literal("delete"), digest: words, name: words }),
  z.object({
    decision: z.literal("save"), digest: words,
    content: templateContent,
    findings: z.array(z.discriminatedUnion("kind", [
      z.object({ kind: z.literal("credential"), path: words }),
      z.object({ kind: z.literal("identifier"), path: words, text: words }),
    ])),
  }),
]);

async function request(scope: Scope, id: string, body: object, signal?: AbortSignal) {
  function check() {
    guard(scope);
    const user = useAuthStore.getState().user;
    if (!user || !userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES) ||
        !userHasFeature(user, FEATURE_FLAG.ASSISTANT_GUILD)) throw new Error("403");
  }
  try {
    check();
    const result = await assistantJson<unknown>("/assistant/nyxagent/workspaces/templates", {
      method: "POST", signal, reportErrors: false, authorityGuard: check,
      body: { ...body, button_id: id, conversation_id: scope.conversation },
    });
    check();
    return result;
  } catch (error) {
    check();
    const problem = error instanceof ApiError && error.status === 400 && planIssue(error.errorResponse);
    if (problem) throw problem;
    throw new Error(error instanceof ApiError ? String(error.status) : "unavailable");
  }
}

export function TemplateDecision({ scope, id, onResult }: { scope: Scope; id: string; onResult: (text: string) => void }) {
  const templates = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES);
  const sharing = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const query = useQuery({
    queryKey: ["workspace-template-review", scope.owner, scope.conversation, scope.revision, id],
    meta: { workspaceSetup: true }, enabled: templates && sharing, gcTime: 0, retry: false, refetchOnWindowFocus: false,
    queryFn: async ({ signal }) => {
      const preview = review.safeParse(await request(scope, id, { action: "review" }, signal));
      if (!preview.success) throw new Error("unavailable");
      return preview.data;
    },
  });
  if (!templates || !sharing) return null;
  if (query.error) return <Problem error={query.error} retry={() => void query.refetch()} />;
  if (!query.data) return <p role="status">{t("Loading…")}</p>;
  const preview = query.data;
  return <Decision key={preview.digest} preview={preview} confirm={async (keep, remove) => {
    const result = await request(scope, id, { action: "decide", digest: preview.digest, confirm: true, keep, remove });
    const deleting = preview.decision === "delete";
    if (!(deleting ? z.object({ deleted: z.literal(true) }) : z.object({ template_id: z.uuid() })).safeParse(result).success)
      throw new Error("unavailable");
    onResult(deleting ? t("Template deleted") : t("Template saved"));
  }} reload={() => void query.refetch()} />;
}

function Decision({ preview, confirm, reload }: {
  preview: z.infer<typeof review>; confirm: (keep: number[], remove: number[]) => Promise<void>; reload: () => void;
}) {
  const form = useAppForm<{ choices: ("keep" | "remove")[] }>({ defaultValues: { choices: [] } });
  const choices = form.watch("choices");
  const submit = useMutation({
    gcTime: 0, retry: false, networkMode: "always",
    mutationFn: () => {
      const indices = (choice: string) => choices.flatMap((selected, i) => selected === choice ? [i] : []);
      return confirm(indices("keep"), indices("remove"));
    },
  });
  const content = preview.decision === "save" ? preview.content : undefined;
  const findings = preview.decision === "save" ? preview.findings : [];
  const complete = findings.every((f, i) => f.kind === "credential" || !!choices[i]);
  return <section className="space-y-3 rounded-2xl border border-line bg-panel p-4 [overflow-wrap:anywhere]">
    <h3 className="type-section-heading">{preview.decision === "delete" ? t("Delete template") : t("Review template")} · <bdi>{preview.decision === "delete" ? preview.name : preview.content.plan.name}</bdi></h3>
    {content && <>
      <TemplatePreview content={content} />
      {findings.map((finding, i) => finding.kind === "credential"
        ? <p key={i}>{t("Credential removed")} · {finding.path}</p>
        : <fieldset key={i} className="space-x-3" disabled={submit.isPending}>
          <Label asChild><legend>{finding.path} · <bdi>{finding.text}</bdi></legend></Label>
          <Label><input type="radio" {...form.register(`choices.${i}`)} value="remove" /> {t("Remove")}</Label>
          <Label><input type="radio" {...form.register(`choices.${i}`)} value="keep" /> {t("Keep")}</Label>
        </fieldset>)}
    </>}
    {submit.error && <Problem error={submit.error} retry={reload} />}
    <Button disabled={!complete || submit.isPending} onClick={() => submit.mutate()}>
      {preview.decision === "delete" ? t("Delete template") : t("Save template")}
    </Button>
  </section>;
}


export function TemplatePreview({ content }: { content: z.infer<typeof templateContent> }) {
  const { plan } = content;
  return <>
    <p className="whitespace-pre-wrap" dir="auto">{content.purpose}</p>
    <p>{t("Key prefix")} · {plan.key_prefix}</p>
    {content.daily_starts !== undefined && <p>{t("Daily limit")} · {content.daily_starts === "unlimited" ? t("Unlimited") : content.daily_starts}</p>}
    <TeamDiagram outline data={{
      name: plan.name, coordinator: plan.coordinator,
      departments: plan.departments.map((d, i) => ({ ...d, id: String(i) })),
      agents: plan.agents.map(a => ({ id: a.ref, name: a.title, role: a.name ?? a.ref, task: a.job })),
    }} />
    <div className="space-y-2 whitespace-pre-wrap type-secondary">
      {content.coordinating.map((line, i) => <p key={i} dir="auto">{line}</p>)}
      {plan.departments.map(d => <div key={d.name}>
        <p className="type-body-strong">{d.name} · {d.lead}</p>
        <p>{d.agents.join(" · ")}</p><p dir="auto">{d.description}</p><p dir="auto">{d.instructions}</p>
      </div>)}
      {plan.agents.map(a => <div key={a.ref}>
        <p className="type-body-strong">{[a.ref, a.title, a.name, a.kind === "nyxbot" && "NyxBot", a.kind === "connected" && t("Needs a computer")].filter(Boolean).join(" · ")}</p>
        <p dir="auto">{a.job}</p><p dir="auto">{a.instructions}</p>
        <p>{[...a.needs, a.model_wish, ...a.skills].filter(Boolean).join(" · ")}</p>
      </div>)}
    </div>
  </>;
}
