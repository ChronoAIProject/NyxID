import type { ReactNode } from "react";
import { useEffect, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";
import { PageHeader } from "@/components/shared/page-header";
import { AssistantButton as Button } from "@/components/assistant/ui/button";
import { Badge } from "@/components/ui/badge";
import { AssistantTabs as Tabs, AssistantTabPanel as TabsContent, AssistantTabList as TabsList, AssistantTab as TabsTrigger } from "@/components/assistant/ui/tab-switcher";
import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import type { MachineDetailSection } from "@/lib/machine-search";
import { machineCapabilityLabels } from "@/lib/machine-capability-labels";
import type { RemoteMachine } from "@/schemas/machines";

type DetailPanels = Record<MachineDetailSection, ReactNode> & {
  readonly jobs?: ReactNode;
  readonly confirmations?: ReactNode;
  readonly billing?: ReactNode;
};

export function MachineDetailLayout({
  name, hosting, status, capabilities, sharing, onRefresh, refreshing, panels, tab, onTabChange, onClose, inSheet = false,
}: {
  readonly name: string;
  readonly hosting: string;
  readonly status: ReactNode;
  readonly capabilities: RemoteMachine["capabilities"];
  readonly sharing: ReactNode;
  readonly onRefresh: () => void;
  readonly refreshing: boolean;
  readonly panels: DetailPanels;
  readonly tab: string;
  readonly onTabChange: (value: string) => void;
  readonly onClose?: () => void;
  readonly inSheet?: boolean;
}) {
  useUiTranslation();
  const guard = useGroupedDraftGuard();
  const tabList = useRef<HTMLDivElement>(null);
  const [moreTabs, setMoreTabs] = useState(false);
  const sections = [
    ["overview", translateUi("Overview")],
    ["access", translateUi("Access")],
    ["activity", translateUi("Activity")],
    ["settings", translateUi("Settings and rules")],
    ["jobs", translateUi("Jobs")],
    ["confirmations", translateUi("Confirmations")],
    ["billing", translateUi("Billing")],
  ] as const;
  const sectionKeys = sections.filter(([key]) => Boolean(panels[key])).map(([key]) => key).join(",");
  useEffect(() => {
    const list = tabList.current;
    if (!list) return;
    const measure = () => setMoreTabs(list.scrollWidth - list.clientWidth - list.scrollLeft > 1);
    measure();
    const resize = new ResizeObserver(measure);
    resize.observe(list);
    list.querySelectorAll("[role=tab]").forEach(item => resize.observe(item));
    list.addEventListener("scroll", measure);
    return () => { resize.disconnect(); list.removeEventListener("scroll", measure); };
  }, [sectionKeys]);
  useEffect(() => {
    tabList.current?.querySelector<HTMLElement>("[data-state=active]")?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [tab]);
  return (
    <div className="@container/machine min-w-0 space-y-6 [&_h2]:break-words @max-[640px]/machine:[&_div.flex.text-14]:flex-col @max-[640px]/machine:[&_div.flex.text-14]:items-start @max-[640px]/machine:[&_div.flex.text-14]:gap-1 @max-[640px]/machine:[&_div.flex.text-14>div]:max-w-full @max-[640px]/machine:[&_.text-right]:text-left">
      <div className="space-y-3">
        <PageHeader className="pr-8" title={name} description={hosting} actions={
          <>
            {onClose && !inSheet && (
              <Button variant="text" onClick={async () => {
                if (!guard || await guard.confirmDiscard()) onClose();
              }}>{translateUi("Back to machines")}</Button>
            )}
            <Button size="icon" aria-label={translateUi("Refresh machine")} onClick={onRefresh} disabled={refreshing}>
              <RefreshCw className="size-3" />
            </Button>
          </>
        } />
        <div className="flex flex-wrap items-center gap-2">
          {status}
          <div role="group" aria-label={translateUi("Enabled capability badges")} className="contents">
            {capabilities
              ? machineCapabilityLabels(capabilities).map((label) => <Badge key={label} variant="secondary">{label}</Badge>)
              : <Badge variant="secondary">{translateUi("Capabilities not reported")}</Badge>}
          </div>
          {sharing}
        </div>
      </div>
      <Tabs value={tab} onValueChange={async (value) => {
        if (!guard || await guard.confirmDiscard()) onTabChange(value);
      }} className="min-w-0">
        <div className="relative min-w-0">
        <TabsList ref={tabList} className="flex w-full justify-start overflow-x-auto pr-5 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden" aria-label={translateUi("Machine detail sections")}>
          {sections.map(([key, label]) => panels[key] && (
            <TabsTrigger key={key} value={key}>{label}</TabsTrigger>
          ))}
        </TabsList>
        {moreTabs ? <span aria-hidden className={`pointer-events-none absolute inset-y-px right-px w-5 rounded-r-full bg-gradient-to-l to-transparent ${inSheet ? "from-panel" : "from-background"}`} /> : null}
        </div>
        {sections.map(([key]) => panels[key] && (
          <TabsContent key={key} value={key} className="mt-6 space-y-6">{panels[key]}</TabsContent>
        ))}
      </Tabs>
    </div>
  );
}
