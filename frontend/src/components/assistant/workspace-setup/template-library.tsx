import { useEffect, useEffectEvent, useRef, useState, type ReactNode } from "react";
import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { z } from "zod";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import type { Session } from "@/hooks/use-assistant-workspaces";
import { useFeature } from "@/hooks/use-feature-flag";
import type { Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { takeTemplateLink, templateLinkEvent } from "@/lib/workspace-template-link";
import { templateContent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";
import { Problem } from "./common";
import { TemplateFields } from "./edit";
import { Decision, TemplateDiagram, TemplatePreview } from "./template-decision";
import { review, templateRequest, type TemplateReview } from "./template-api";

const entry = z.object({
  template_id: z.union([z.uuid(), z.literal("engineering")]), version: z.number().int().positive(),
  format: z.number().int().positive().optional(),
  content: templateContent, shared_by: z.string().optional(), computers: z.number().int().nonnegative(),
});
const gallery = z.object({ templates: z.array(entry), next: z.uuid().nullish() });
const sharing = z.object({
  link: z.boolean(), organizations: z.array(z.object({ id: z.string(), name: z.string().nullish(), shared: z.boolean() })),
});
type Entry = z.infer<typeof entry>;
type Section = "mine" | "shared" | "organizations" | "builtin";
type Change = Extract<TemplateReview, { decision: "share" }>["change"];
type Props = { session: Session; workspace?: string };
type Target = { workspace_id: string } | { template_id: string; version: number; action?: "copy" } | { change?: never };
type View =
  | { screen: "gallery" }
  | { screen: "preview"; entry: Entry }
  | { screen: "edit"; entry: Entry }
  | { screen: "sharing"; entry: Entry }
  | { screen: "decision"; preview: TemplateReview; back?: View; target: Target }
  | { screen: "done"; receipt: ReactNode };

const options = { gcTime: 0, retry: false, meta: { workspaceSetup: true }, refetchOnWindowFocus: false } as const;

function parse<T>(schema: z.ZodType<T>, value: unknown): T {
  const result = schema.safeParse(value);
  if (!result.success) throw new Error("unavailable");
  return result.data;
}

function target(row: Entry) {
  return { template_id: row.template_id, version: row.version };
}

export function WorkspaceTemplates(props: Props) {
  const workspaces = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACES);
  const templates = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES);
  const guild = useFeature(FEATURE_FLAG.ASSISTANT_GUILD);
  const setup = useFeature(FEATURE_FLAG.ASSISTANT_WORKSPACE_SETUP);
  const engine = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  return workspaces && templates && guild && setup && engine
    ? <Library key={JSON.stringify([props.session.user, props.session.revision, props.workspace])} {...props} /> : null;
}

function Library({ session: { user: owner, revision }, workspace }: Props) {
  const scope = { owner, revision, conversation: "" };
  const [section, setSection] = useState<Section>("mine");
  const [view, show] = useState<View>();
  const [error, fail] = useState<Error>();
  const navigate = useNavigate();
  const title = useRef<HTMLHeadingElement>(null);
  const operation = useRef(0);
  const [busy, wait] = useState(false);
  const [saving, setSaving] = useState(false);
  const label = workspace ? t("Save as template") : t("Start from a template");

  // Never put a link secret in a query key, mutation variables or router state.
  async function open(body: object, resolve: (value: unknown) => View) {
    const ticket = ++operation.current;
    wait(true);
    fail(undefined);
    try {
      const result = await templateRequest(scope, body);
      if (operation.current === ticket) show(resolve(result));
    } catch (e) {
      if (operation.current === ticket) fail(e instanceof Error ? e : new Error("unavailable"));
    } finally {
      if (operation.current === ticket) wait(false);
    }
  }
  useEffect(() => {
    if (!view || !title.current) return;
    title.current.focus({ preventScroll: true });
    title.current.closest('[role="dialog"]')?.scrollTo?.(0, 0);
  }, [view]);
  const redeem = useEffectEvent(() => {
    if (saving) return;
    const secret = takeTemplateLink();
    if (!secret) return;
    setSection("shared");
    show({ screen: "gallery" });
    void open({ action: "redeem", secret }, value => ({ screen: "preview", entry: parse(entry, value) }));
  });
  useEffect(() => {
    if (workspace) return;
    function land() { redeem(); }
    window.addEventListener(templateLinkEvent, land);
    land();
    return () => window.removeEventListener(templateLinkEvent, land);
  }, [workspace]);

  function go(next?: View) {
    ++operation.current;
    fail(undefined);
    wait(false);
    show(next);
  }
  function prepare(body: object, target: Target, back?: View) {
    void open(body, value => ({ screen: "decision", preview: parse(review, value), target, back }));
  }
  const useDraft = useMutation({
    ...options, networkMode: "always",
    mutationFn: async (row: ReturnType<typeof target>) => {
      const result = await templateRequest(scope, { action: "use", ...row });
      const { conversation_id } = parse(z.object({ conversation_id: z.string().regex(/^nyxa-[a-f0-9]{32}$/) }), result);
      await navigate({ to: "/assistant", search: { c: conversation_id, from: "workspaces" } });
    },
  });
  function preview(row: Entry) {
    const own = row.shared_by === undefined && row.template_id !== "engineering";
    return <>
      <Heading row={row} />
      <TemplatePreview content={row.content} />
      <p className="type-secondary text-muted-foreground">{t("Use opens a private draft in NyxBot. Choose agents and access there.")}</p>
      {useDraft.error && <Problem error={useDraft.error} />}
      <fieldset className="flex flex-wrap gap-2" disabled={busy || useDraft.isPending}>
        <Button onClick={() => useDraft.mutate(target(row))}>{t("Use")}</Button>
        {own ? <>
          <Button variant="quiet" onClick={() => go({ screen: "edit", entry: row })}>{t("Edit template")}</Button>
          <Button variant="quiet" onClick={() => go({ screen: "sharing", entry: row })}>{t("Share template")}</Button>
          <Button variant="deny" onClick={() => go({ screen: "decision", back: view, target: target(row),
            preview: { decision: "delete", name: row.content.plan.name, digest: "" } })}>{t("Delete template")}</Button>
        </> : <Button variant="quiet"
          onClick={() => prepare({ action: "copy", ...target(row) }, { action: "copy", ...target(row) }, view)}>{t("Save a copy")}</Button>}
      </fieldset>
    </>;
  }
  function panel(current: View) {
    switch (current.screen) {
      case "gallery": return !workspace && !busy && <Gallery scope={scope} section={section} choose={setSection}
        preview={row => {
          useDraft.reset();
          void open({ action: "read", ...target(row) }, value => ({ screen: "preview", entry: parse(entry, value) }));
        }} />;
      case "preview": return preview(current.entry);
      case "sharing": return <Sharing scope={scope} row={current.entry} disabled={busy}
        choose={change => prepare({ action: "share", change }, {}, current)} />;
      case "edit": return <TemplateFields content={current.entry.content} pending={busy}
        save={content => prepare({ action: "preview", ...target(current.entry), content }, target(current.entry),
          { ...current, entry: { ...current.entry, content } })} />;
      case "decision": {
        const { preview, target } = current;
        return <Decision key={preview.digest} preview={preview} reload={() => go(current.back)}
          onResult={receipt => {
            if (preview.decision === "save") setSection("mine");
            go({ screen: "done", receipt });
          }}
          confirm={async (keep, remove) => {
            const body = preview.decision === "delete" ? { action: "delete", ...target }
              : preview.decision === "share" ? { action: "share", change: preview.change, digest: preview.digest }
              : "action" in target && target.action === "copy" ? { ...target, digest: preview.digest, keep, remove }
              : { action: "save", ...target, content: preview.content, digest: preview.digest, keep, remove };
            setSaving(true);
            try {
              return await templateRequest(scope, { ...body, confirm: true });
            } finally {
              setSaving(false);
            }
          }} />;
      }
      case "done": return <div role="status">{current.receipt}</div>;
    }
  }
  const back = view?.screen === "decision" ? view.back
    : view?.screen === "sharing" || view?.screen === "edit" ? { screen: "preview" as const, entry: view.entry } : undefined;
  return <Dialog open={!!view} onOpenChange={next => {
    if (saving || useDraft.isPending) return;
    if (!next) go();
    else {
      go({ screen: "gallery" });
      if (workspace) prepare({ action: "preview", workspace_id: workspace }, { workspace_id: workspace });
    }
  }}>
    <DialogTrigger asChild><Button variant="quiet">{label}</Button></DialogTrigger>
    <DialogContent aria-describedby={undefined} className="space-y-4 p-4 type-body [overflow-wrap:anywhere] md:max-w-3xl">
      <DialogTitle ref={title} tabIndex={-1} className="pr-10 outline-none">{label}</DialogTitle>
      {view && view.screen !== "gallery" && <Button variant="text" disabled={saving || useDraft.isPending} onClick={() => go(back ?? (workspace ? undefined : { screen: "gallery" }))}>
        {view.screen === "done" ? t("Done") : t("Back")}
      </Button>}
      {busy && <p role="status">{t("Loading…")}</p>}
      {error && <Problem error={error} />}
      {view && panel(view)}
    </DialogContent>
  </Dialog>;
}

function Heading({ row }: { row: Entry }) {
  const { plan } = row.content;
  return <div className="space-y-1">
    <h3 className="type-section-heading" dir="auto">{plan.name}</h3>
    {row.shared_by && <p className="type-secondary">{t("Shared by {{name}}", { name: row.shared_by })}</p>}
    <p className="type-secondary text-muted-foreground">
      {t("Departments {{departments}} · Roles {{roles}} · Need a computer {{computers}}",
        { departments: plan.departments.length, roles: plan.agents.length, computers: row.computers })}
    </p>
  </div>;
}

function Gallery({ scope, section, choose, preview }: {
  scope: Scope; section: Section; choose: (section: Section) => void; preview: (row: Entry) => void;
}) {
  const query = useInfiniteQuery({
    ...options, queryKey: ["workspace-templates", scope.owner, scope.revision, section],
    initialPageParam: undefined as string | undefined,
    queryFn: async ({ pageParam, signal }) => parse(gallery, await templateRequest(scope,
      { action: "gallery", section, after: pageParam }, signal)),
    getNextPageParam: page => page.next ?? undefined,
  });
  const tabs = { mine: t("My templates"), shared: t("Shared with me"), organizations: t("My organizations"), builtin: t("Built in") };
  const rows = query.data?.pages.flatMap(page => page.templates) ?? [];
  return <>
    <div className="flex flex-wrap gap-2">
      {(Object.keys(tabs) as Section[]).map(key => <Button key={key} aria-pressed={section === key}
        variant={section === key ? "tint" : "quiet"} onClick={() => choose(key)}>{tabs[key]}</Button>)}
    </div>
    {query.isPending && <p role="status">{t("Loading…")}</p>}
    {query.error && <Problem error={query.error} retry={() => void query.refetch()} />}
    {query.isSuccess && !rows.length && !query.hasNextPage && <p className="type-secondary">
      {section === "mine" ? t("Save a template in Workspace settings or start with a built-in team.") : t("No templates here yet.")}
    </p>}
    {rows.map(row => <article key={row.template_id} className="space-y-3 rounded-2xl border border-line bg-panel p-4">
      <Heading row={row} />
      <p className="whitespace-pre-wrap" dir="auto">{row.content.purpose}</p>
      <div className="max-h-64 overflow-auto"><TemplateDiagram content={row.content} compact /></div>
      <Button onClick={() => preview(row)}>{t("Preview")}</Button>
    </article>)}
    {query.hasNextPage && <Button variant="quiet" disabled={query.isFetching} onClick={() => void query.fetchNextPage()}>{t("Load more")}</Button>}
  </>;
}

function Sharing({ scope, row, choose, disabled }: {
  scope: Scope; row: Entry; choose: (change: Change) => void; disabled: boolean;
}) {
  const query = useQuery({
    ...options, queryKey: ["workspace-template-sharing", scope.owner, scope.revision, row.template_id, row.version],
    queryFn: async ({ signal }) => parse(sharing, await templateRequest(scope, { action: "sharing", ...target(row) }, signal)),
  });
  if (query.error) return <Problem error={query.error} retry={() => void query.refetch()} />;
  if (!query.data) return <p role="status">{t("Loading…")}</p>;
  const { link, organizations } = query.data;
  return <fieldset disabled={disabled} className="min-w-0 space-y-3">
    <Heading row={row} />
    <div className="flex flex-wrap items-center gap-2">
      <Button onClick={() => choose({ ...target(row), operation: link ? "renew" : "link" })}>
        {link ? t("Renew link") : t("Create link")}
      </Button>
      {link && <Button variant="deny" onClick={() => choose({ ...target(row), operation: "stop" })}>{t("Stop sharing by link")}</Button>}
    </div>
    {organizations.map(org => <div key={org.id} className="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-3">
      <bdi>{org.name || t("Unavailable organization")}</bdi>
      <Button variant={org.shared ? "deny" : "quiet"} onClick={() => choose({ ...target(row),
        operation: org.shared ? "stop" : "organization", organization_id: org.id })}>
        {org.shared ? t("Stop sharing") : t("Share with organization")}
      </Button>
    </div>)}
  </fieldset>;
}
