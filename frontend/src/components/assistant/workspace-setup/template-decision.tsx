import { useState, type ReactNode } from "react";
import { templateLink } from "@/lib/workspace-template-link";
import { Input } from "@/components/ui/input";
import { useMutation, useQuery } from "@tanstack/react-query";
import { z } from "zod";
import { useAppForm } from "@/components/ui/form";
import { Label } from "@/components/ui/label";
import { useFeature } from "@/hooks/use-feature-flag";
import type { Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { templateContent } from "@/schemas/workspace-setup";
import { TeamDiagram } from "../workspace-map/team";
import { useCardView } from "../workspace-map/view";
import { AssistantButton as Button } from "../ui/button";
import { Problem } from "./common";
import { skillLabel } from "./labels";
import { review, templateRequest, type TemplateReview } from "./template-api";

export function TemplateDecision({ scope, id, onResult }: { scope: Scope; id: string; onResult: (text: ReactNode) => void }) {
  const binding = { button_id: id, conversation_id: scope.conversation };
  const templates = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES);
  const sharing = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const query = useQuery({
    queryKey: ["workspace-template-review", scope.owner, scope.conversation, scope.revision, id],
    meta: { workspaceSetup: true }, enabled: templates && sharing, gcTime: 0, retry: false, refetchOnWindowFocus: false,
    queryFn: async ({ signal }) => {
      const preview = review.safeParse(await templateRequest(scope, { ...binding, action: "review" }, signal));
      if (!preview.success) throw new Error("unavailable");
      return preview.data;
    },
  });
  if (!templates || !sharing) return null;
  if (query.error) return <Problem error={query.error} retry={() => void query.refetch()} />;
  if (!query.data) return <p role="status">{t("Loading…")}</p>;
  const preview = query.data;
  return <Decision key={preview.digest} preview={preview} confirm={async (keep, remove) => {
    return templateRequest(scope, { ...binding, action: "decide", digest: preview.digest, confirm: true, keep, remove });
  }} onResult={onResult} reload={() => void query.refetch()} />;
}

function templateReceipt(preview: TemplateReview, result: unknown) {
  if (preview.decision === "share") {
    const response = z.object({ updated: z.literal(true), secret: z.string().regex(/^[a-f0-9]{64}$/).nullable() }).safeParse(result);
    if (!response.success) throw new Error("unavailable");
    if (preview.change.operation === "link" || preview.change.operation === "renew") {
      if (!response.data.secret) throw new Error("unavailable");
      return <LinkReceipt secret={response.data.secret} />;
    }
    return preview.change.operation === "stop" ? t("Sharing stopped") : t("Template shared");
  }
  const deleting = preview.decision === "delete";
  if (!(deleting ? z.object({ deleted: z.literal(true) }) : z.object({ template_id: z.uuid() })).safeParse(result).success)
    throw new Error("unavailable");
  return deleting ? t("Template deleted") : t("Template saved");
}

// A transient UI receipt only. Never return the link to a query or mutation cache.
function LinkReceipt({ secret }: { secret: string }) {
  const [copied, setCopied] = useState<boolean>();
  const link = templateLink(secret);
  async function copy() {
    try {
      await navigator.clipboard.writeText(link);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  }
  return <section className="space-y-2 rounded-2xl border border-line bg-panel p-4">
    <Label className="block">{t("Copy this link now. You can renew it later.")}
      <Input dir="ltr" readOnly value={link} onFocus={e => e.target.select()} />
    </Label>
    <Button onClick={() => void copy()}>
      {copied ? t("Copied") : t("Copy link")}
    </Button>
    {copied === false && <p>{t("Select the link and copy it manually.")}</p>}
  </section>;
}

function decisionLabel(preview: TemplateReview) {
  if (preview.decision === "save") return t("Save template");
  if (preview.decision === "delete") return t("Delete template");
  switch (preview.change.operation) {
    case "link": return t("Create link");
    case "renew": return t("Renew link");
    case "stop": return t("Stop sharing");
    case "organization": return t("Share with organization");
  }
}

export function Decision({ preview, confirm, reload, onResult }: {
  preview: TemplateReview;
  confirm: (keep: number[], remove: number[]) => Promise<unknown>;
  onResult: (receipt: ReactNode) => void;
  reload: () => void;
}) {
  const form = useAppForm<{ choices: ("keep" | "remove")[] }>({ defaultValues: { choices: [] } });
  const choices = form.watch("choices");
  const submit = useMutation({
    gcTime: 0, retry: false, networkMode: "always",
    mutationFn: async () => {
      const indices = (choice: string) => choices.flatMap((selected, i) => selected === choice ? [i] : []);
      const response = await confirm(indices("keep"), indices("remove"));
      onResult(templateReceipt(preview, response));
      // Do not retain the response in React Query state. Link secrets are
      // displayed only by the signed receipt component.
      return null;
    },
  });
  const content = preview.decision === "delete" ? undefined : preview.content;
  const findings = preview.decision === "save" ? preview.findings : [];
  const complete = findings.every((f, i) => f.kind === "credential" || !!choices[i]);
  return <section className="space-y-3 rounded-2xl border border-line bg-panel p-4 [overflow-wrap:anywhere]">
    <h3 className="type-section-heading">{preview.decision === "delete" ? t("Delete template") : t("Review template")} · <bdi>{preview.decision === "delete" ? preview.name : preview.content.plan.name}</bdi></h3>
    {preview.decision === "delete" && <p>{t("Deleting this template ends all sharing. Existing copies and drafts stay the same.")}</p>}
    {preview.decision === "save" && preview.shared && <p className="text-ask">{t("People with access will see the updated template.")}</p>}
    {preview.decision === "share" && <>
      <p className="type-body-strong">{decisionLabel(preview)} · <bdi>{preview.change.organization_id
        ? preview.organization || t("Unavailable organization") : t("Anyone with the link")}</bdi></p>
      {preview.change.operation !== "stop" && <p>{t("People can see these words, use this template or save a copy. They get no workspace access.")}</p>}
      {preview.change.operation === "renew" && <p>{t("The old link will stop working.")}</p>}
      {preview.change.operation === "stop" && <p>{t("Existing copies and drafts stay the same.")}</p>}
    </>}
    {content && <>
      <TemplatePreview content={content} publishers={preview.decision === "save" ? preview.skill_publishers : undefined} />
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
      {decisionLabel(preview)}
    </Button>
  </section>;
}

export function TemplatePreview({ content, publishers }: {
  content: z.infer<typeof templateContent>;
  publishers?: Extract<TemplateReview, { decision: "save" }>["skill_publishers"];
}) {
  const { plan } = content;
  return <>
    <p className="whitespace-pre-wrap" dir="auto">{content.purpose}</p>
    <p>{t("Key prefix")} · {plan.key_prefix}</p>
    {content.daily_starts !== undefined && <p>{t("Daily limit")} · {content.daily_starts === "unlimited" ? t("Unlimited") : content.daily_starts}</p>}
    <TemplateDiagram content={content} />
    <div className="space-y-2 whitespace-pre-wrap type-secondary">
      {content.coordinating.map((line, i) => <p key={i} dir="auto">{line}</p>)}
      {plan.departments.map(d => <div key={d.name}>
        <p className="type-body-strong">{d.name} · {d.lead}</p>
        <p>{d.agents.join(" · ")}</p><p dir="auto">{d.description}</p><p dir="auto">{d.instructions}</p>
      </div>)}
      {plan.agents.map(a => <div key={a.ref}>
        <p className="type-body-strong">{[a.ref, a.title, a.name, a.kind === "nyxbot" && "NyxBot", a.kind === "connected" && t("Needs a computer")].filter(Boolean).join(" · ")}</p>
        <p dir="auto">{a.job}</p><p dir="auto">{a.instructions}</p>
        <p>{[...a.needs, a.model_wish, ...a.skills.filter(name => !a.skill_refs?.some(s => s.name === name))].filter(Boolean).join(" · ")}</p>
        {a.skill_refs?.map(s => <p key={s.id} className="[overflow-wrap:anywhere]">
          <bdi>{skillLabel({ ...s, publisher: publishers?.[s.id] })}</bdi> · <bdi dir="ltr">{s.id}</bdi>
        </p>)}
      </div>)}
    </div>
  </>;
}

export function TemplateDiagram({ content, compact }: { content: z.infer<typeof templateContent>; compact?: boolean }) {
  const { plan } = content;
  const view = useCardView();
  return <TeamDiagram {...(compact ? { outline: true, showControls: false } : view)} data={{
      name: plan.name, coordinator: plan.coordinator,
      departments: plan.departments.map((d, i) => ({ ...d, id: String(i) })),
      agents: plan.agents.map(a => ({ id: a.ref, name: a.title, role: a.name ?? a.ref, task: a.job })),
    }} />;
}
