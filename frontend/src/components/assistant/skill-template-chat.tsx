import { useEffect, useState } from "react";
import { useNavigate, useRouter } from "@tanstack/react-router";
import { AssistantShell } from "./assistant-shell";
import { AssistantEngineSidebar } from "./assistant-engine-sidebar";
import { SkillsetOverview } from "./skillset-overview";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { findSkillTemplate } from "@/lib/assistant/skill-templates";
import { useSkillTemplates } from "@/hooks/use-skill-templates";
import { useUiTranslation } from "@/i18n/use-ui-translation";

export function SkillTemplateChat({ slug, available, setupId }: {
  readonly slug: string;
  readonly available: boolean;
  readonly setupId?: string;
}) {
  const { t } = useUiTranslation();
  const catalog = useSkillTemplates(available);
  const template = findSkillTemplate(catalog.data, slug) ?? { slug, title: () => t("Workflow overview") };
  const navigate = useNavigate();
  const router = useRouter();
  const search = parseAssistantSearch(router.state.location.search);
  const [id] = useState(() => setupId ?? crypto.randomUUID().replaceAll("-", ""));
  useEffect(() => {
    const current = new URL(window.location.href);
    if (!setupId && current.pathname === "/assistant" && current.searchParams.get("skill") === template.slug) void navigate({ to: "/assistant", search: { skill: template.slug, skillSetup: id, from: search.from, mock: search.mock }, state: (previous) => previous, replace: true });
  }, [id, navigate, search.from, search.mock, setupId, template.slug]);
  return <AssistantShell title={template.title()} sidebar={<AssistantEngineSidebar activeView={search.from === "learn" ? "learn" : undefined} engine="nyxagent" conversations={[]} activeConversationId={undefined} onNewChat={() => { void navigate({ to: "/assistant" }); }} onSelect={(c) => { void navigate({ to: "/assistant", search: { c } }); }} onDelete={(c) => nyxAgentTransport.delete(c)} />}>
    <div className="assistant-scrollbar h-full min-h-0 overflow-y-auto overscroll-contain"><div className="mx-auto w-full max-w-3xl px-5 py-6 sm:px-8"><SkillsetOverview template={template} available={available} setupId={id} fromLearn={search.from === "learn"} /></div></div>
  </AssistantShell>;
}
