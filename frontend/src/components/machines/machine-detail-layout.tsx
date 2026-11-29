import type { ReactNode } from "react";
import { PageHeader } from "@/components/shared/page-header";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { useGroupedDraftGuard } from "@/lib/grouped-drafts";
import type { MachineDetailSection } from "@/lib/machine-search";

type DetailPanels = Record<MachineDetailSection, ReactNode> & {
  readonly jobs?: ReactNode;
  readonly confirmations?: ReactNode;
  readonly billing?: ReactNode;
};

export function MachineDetailLayout({
  name, hosting, badges, actions, notice, panels, tab, onTabChange, onClose,
}: {
  readonly name: string;
  readonly hosting: string;
  readonly badges: ReactNode;
  readonly actions?: ReactNode;
  readonly notice?: ReactNode;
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
      <PageHeader className="pr-8" title={name} description={hosting} actions={actions} />
      <div className="flex flex-wrap items-center gap-2">
        {badges}
        {onClose && (
          <Button variant="ghost" onClick={async () => {
            if (!guard || await guard.confirmDiscard()) onClose();
          }}>{translateUi("Back to machines")}</Button>
        )}
      </div>
      {notice}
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
