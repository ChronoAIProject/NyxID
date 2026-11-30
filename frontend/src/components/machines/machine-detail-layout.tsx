import type { ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import { PageHeader } from "@/components/shared/page-header";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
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
  name, hosting, status, capabilities, sharing, onRefresh, refreshing, panels, tab, onTabChange, onClose,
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
}) {
  useUiTranslation();
  const guard = useGroupedDraftGuard();
  const sections = [
    ["overview", translateUi("Overview")],
    ["access", translateUi("Access")],
    ["activity", translateUi("Activity")],
    ["settings", translateUi("Settings and rules")],
    ["jobs", translateUi("Jobs")],
    ["confirmations", translateUi("Confirmations")],
    ["billing", translateUi("Billing")],
  ] as const;
  return (
    <div className="min-w-0 space-y-6 [&_h2]:break-words max-sm:[&_div.flex.text-14]:flex-col max-sm:[&_div.flex.text-14]:items-start max-sm:[&_div.flex.text-14]:gap-1 max-sm:[&_div.flex.text-14>div]:max-w-full max-sm:[&_.text-right]:text-left">
      <div className="space-y-3">
        <PageHeader className="pr-8" title={name} description={hosting} actions={
          <>
            {onClose && (
              <Button variant="ghost" onClick={async () => {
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
        <TabsList className="w-full justify-start" aria-label={translateUi("Machine detail sections")}>
          {sections.map(([key, label]) => panels[key] && (
            <TabsTrigger key={key} value={key}>{label}</TabsTrigger>
          ))}
        </TabsList>
        {sections.map(([key]) => panels[key] && (
          <TabsContent key={key} value={key} className="mt-6 space-y-6">{panels[key]}</TabsContent>
        ))}
      </Tabs>
    </div>
  );
}
