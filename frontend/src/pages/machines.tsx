import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { ASSISTANT_BOX, ASSISTANT_PANEL_SCRIM } from "@/components/assistant/ui/surfaces";
import {
  GroupedPage,
  GroupedSheet as Sheet,
  GroupedSheetContent as SheetContent,
} from "@/components/ui/grouped-dialog";
import {
  MachineIsolationBadge,
  MachineSharingBadge,
} from "@/components/shared/machine-isolation";
import { useRef, type MouseEventHandler, type ReactNode } from "react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { Monitor, History, Plus } from "lucide-react";
import { useMachineUpdates } from "@/hooks/use-machines";
import type { MachineUpdateStatus } from "@/schemas/machines";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useNodes } from "@/hooks/use-nodes";
import { useOrgs } from "@/hooks/use-orgs";
import { useAuthStore } from "@/stores/auth-store";
import { parseMachinesSearch, type MachineDetailSection } from "@/lib/machine-search";
import { SavedLoginsPage } from "@/pages/saved-logins";
import { MachineActivity } from "@/components/shared/machine-activity";
import { MachineAgentAccess } from "@/components/machines/machine-agent-access";
import { MachineDetailLayout } from "@/components/machines/machine-detail-layout";
import { MachineNodeOverview, MachineSettings } from "@/components/shared/machine-settings";
import { NodeStatusBadge } from "@/components/shared/node-status-badge";
import { Badge } from "@/components/ui/badge";
import { AssistantButton as Button } from "@/components/assistant/ui/button";
import { AssistantTabs as Tabs, AssistantTabList as TabsList, AssistantTab as TabsTrigger, AssistantTabPanel as TabsContent } from "@/components/assistant/ui/tab-switcher";
import {
  SheetHeader,
  SheetTitle,
  SheetDescription,
} from "@/components/ui/sheet";
import type { NodeInfo } from "@/types/nodes";
import { machineCapabilityLabels, nodeCapabilities } from "@/lib/machine-capability-labels";

function MachineCard({ name, hosting, status, onOpen, actions, children }: {
  readonly name: string;
  readonly hosting: string;
  readonly status: ReactNode;
  readonly onOpen: MouseEventHandler<HTMLButtonElement>;
  readonly actions?: ReactNode;
  readonly children: ReactNode;
}) {
  return (
    <article aria-label={name} className={`flex min-w-0 flex-col gap-3 p-5 ${ASSISTANT_BOX}`}>
      <div className="flex items-center gap-2">
        <Monitor aria-hidden className="size-4 shrink-0 text-text-tertiary" />
        <h3 data-machine-card-title="" className="min-w-0 flex-1 break-words type-card-title text-foreground">{name}</h3>
        {status}
      </div>
      <p className="text-13 text-muted-foreground">{hosting}</p>
      <div className="space-y-2 text-14 text-muted-foreground">{children}</div>
      <div className="mt-auto flex flex-wrap gap-2">
        <Button onClick={onOpen} aria-label={translateUi("Details for {{name}}", { name })}>
          {translateUi("Details")}
        </Button>
        {actions}
      </div>
    </article>
  );
}

function connectionLabel(node: NodeInfo) {
  return node.owner.kind === "org" ? translateUi("Organization connection") : translateUi("Personal connection");
}

function ConnectedMachineDetail({ node, update, section, onClose, onRefresh, refreshing, inSheet }: {
  readonly node: NodeInfo;
  readonly update?: MachineUpdateStatus;
  readonly section?: MachineDetailSection;
  readonly onClose: () => void;
  readonly onRefresh: () => void;
  readonly refreshing: boolean;
  readonly inSheet?: boolean;
}) {
  const navigate = useNavigate();
  return (
    <MachineDetailLayout
      name={node.name}
      hosting={connectionLabel(node)}
      status={<NodeStatusBadge status={node.status} isConnected={node.is_connected} />}
      capabilities={node.machine ? nodeCapabilities(node.machine) : undefined}
      sharing={<MachineSharingBadge />}
      onRefresh={onRefresh}
      refreshing={refreshing}
      tab={section ?? "overview"}
      onTabChange={(value) => void navigate({
        to: "/assistant/machines",
        search: (prev) => ({ ...prev, machine: node.id, section: value === "overview" ? undefined : value }),
        replace: true,
      })}
      onClose={onClose}
      inSheet={inSheet}
      panels={{
        overview: <MachineNodeOverview node={node} />,
        access: <MachineAgentAccess machineId={node.id} owner={node.owner} />,
        activity: <MachineActivity nodeId={node.id} />,
        settings: <MachineSettings node={node} update={update} canManage />,
      }}
    />
  );
}

function SelfHostedMachineCard({
  node,
  onSettings,
  onActivity,
  update,
}: {
  readonly node: NodeInfo;
  readonly onSettings: MouseEventHandler<HTMLButtonElement>;
  readonly onActivity: MouseEventHandler<HTMLButtonElement>;
  readonly update?: MachineUpdateStatus;
}) {
  useUiTranslation();
  const machine = node.machine!;
  return (
    <MachineCard
      name={node.name}
      hosting={connectionLabel(node)}
      status={<NodeStatusBadge status={node.status} isConnected={node.is_connected} />}
      onOpen={onSettings}
      actions={
        <>
          {machine.computer && (node.is_connected ? <Button asChild>
            <Link to="/assistant/machines/$nodeId/desktop" params={{ nodeId: node.id }}>{translateUi("Watch / Take over desktop")}</Link>
          </Button> : <Button disabled>{translateUi("Watch / Take over desktop")}</Button>)}
          <Button onClick={onActivity}><History />{translateUi("Activity")}</Button>
        </>
      }
    >
      <div className="flex flex-wrap items-center gap-2">
        <MachineIsolationBadge machine={machine} />
        <MachineSharingBadge />
        {update?.update_available && <Badge variant="warning">{translateUi("Update available ({{version}})", { version: update.target_version })}</Badge>}
        {node.metadata?.agent_version && <span>v{node.metadata.agent_version}</span>}
      </div>
      <p className="text-14 text-muted-foreground">
        {machineCapabilityLabels(nodeCapabilities(machine)).join(" · ")}{" "}
        · {machine.os} / {machine.arch}
      </p>
      {machine.browser && !machine.computer && (
        <p>{translateUi("Enable Computer on this machine to use the live desktop.")}</p>
      )}
      <p className="text-14 text-muted-foreground">
        {node.owner.display_name} ·{" "}
        {node.is_connected ? translateUi("Connected") : translateUi("Disconnected")}
        {machine.computer && !machine.computer_ready
          ? translateUi(" · Computer permissions or display unavailable")
          : ""}
      </p>
    </MachineCard>
  );
}

export function MachinesPage() {
  useUiTranslation();
  return (
    <GroupedPage>
      <MachinesContent />
    </GroupedPage>
  );
}

function MachinesContent() {
  useUiTranslation();
  const navigate = useNavigate();
  const search = parseMachinesSearch(
    useSearch({ strict: false }) as Record<string, unknown>,
  );
  const nodes = useNodes({ pollIntervalMs: 5000 });
  const updates = useMachineUpdates();
  const orgs = useOrgs();
  const userId = useAuthStore((state) => state.user?.id);
  const opener = useRef<HTMLButtonElement | null>(null);
  const adminOrgs = new Set(
    orgs.data?.filter((org) => org.your_role === "admin").map((org) => org.id),
  );
  const isSelfHostedMachine = (node: NodeInfo) =>
    Boolean(node.machine) &&
    !["remote_machine", "managed_machine", "agent_sandbox"].includes(
      node.metadata?.provisioning_source ?? "",
    );
  const machines = (nodes.data ?? []).filter(
    (node) =>
      isSelfHostedMachine(node) &&
      (node.owner.id === userId ||
        (node.owner.kind === "org" && adminOrgs.has(node.owner.id))),
  );
  const selected = machines.find((node) => node.id === search.machine);
  const knownSelfHosted = (nodes.data ?? []).some(
    (node) => node.id === search.machine && isSelfHostedMachine(node),
  );
  function openMachine(button: HTMLButtonElement, machineId: string, section?: MachineDetailSection) {
    opener.current = button;
    void navigate({
      to: "/assistant/machines",
      search: { machine: machineId, section },
    });
  }
  function closeMachine() {
    void navigate({ to: "/assistant/machines", search: search.tab === "logins" ? { tab: "logins" } : {} });
  }
  return (
    <div className="min-w-0 pt-2.5">
      <header className="mb-8 flex flex-wrap items-end gap-4">
        <div className="min-w-0 flex-1">
          <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            {translateUi("Workspace · Machines")}
          </div>
          <h1 className="type-assistant-headline text-foreground">
            {translateUi("Computers your agents")} <em>{translateUi("can use")}</em>.
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("Connect your own computers, VMs or Docker containers for your agents to work on.")}
          </p>
        </div>
        {search.tab !== "logins" && (
          <Button onClick={() => void navigate({ to: "/assistant/machines/new" })}>
            <Plus aria-hidden />{translateUi("Add a machine")}
          </Button>
        )}
      </header>
      <Tabs
        value={search.tab ?? "machines"}
        onValueChange={(tab) =>
          void navigate({
            to: "/assistant/machines",
            search: { tab: tab === "logins" ? "logins" : undefined },
          })
        }
      >
        <TabsList aria-label={translateUi("Machines and saved logins")}>
          <TabsTrigger value="machines">{translateUi("Machines")}</TabsTrigger>
          <TabsTrigger value="logins">{translateUi("Saved logins")}</TabsTrigger>
        </TabsList>
        <TabsContent value="machines" className="mt-6 space-y-6">
          {nodes.isPending || orgs.isPending ? (
            <p role="status">{translateUi("Loading machines…")}</p>
          ) : null}
          {nodes.error || orgs.error ? <ErrorBanner message={translateUi("Could not load machines.")} onRetry={() => { void nodes.refetch(); void orgs.refetch(); }} /> : null}
          {knownSelfHosted && !selected ? <p role="status" className="type-secondary text-text-tertiary">{translateUi("This machine is available to you, but its settings require the owner or an organization admin.")}</p> : null}
          {!nodes.isPending &&
          !orgs.isPending &&
          !nodes.error &&
          !orgs.error &&
          !machines.length ? (
            <p className="rounded-xl border border-border/50 p-6 text-14 text-muted-foreground">{translateUi("No machines yet.")}</p>
          ) : null}
          <div className="@container">
            <div className="grid gap-4 @min-[680px]:grid-cols-2">
              {machines.map((node) => (
                <SelfHostedMachineCard
                  key={node.id}
                  node={node}
                  update={updates.data?.find((row) => row.node_id === node.id)}
                  onSettings={(event) => openMachine(event.currentTarget, node.id)}
                  onActivity={(event) => openMachine(event.currentTarget, node.id, "activity")}
                />
              ))}
            </div>
          </div>
        </TabsContent>
        <TabsContent value="logins" className="mt-6">
          <SavedLoginsPage />
        </TabsContent>
      </Tabs>
      <Sheet
        open={Boolean(selected)}
        onOpenChange={(open) => { if (!open) closeMachine(); }}
      >
        <SheetContent
          side="panel"
          overlayClassName={ASSISTANT_PANEL_SCRIM}
          className="min-w-0 overflow-y-auto p-[18px]"
          onCloseAutoFocus={(event) => {
            const button = opener.current;
            opener.current = null;
            if (button?.isConnected) {
              event.preventDefault();
              button.focus();
            }
          }}
        >
          <SheetHeader className="sr-only h-0 overflow-hidden p-0">
            <SheetTitle>{translateUi("Machine details")}</SheetTitle>
            <SheetDescription>{translateUi("Overview, access, activity and settings for this machine.")}</SheetDescription>
          </SheetHeader>
          {selected ? (
            <ConnectedMachineDetail
              key={`${userId}:${selected.id}`}
              node={selected}
              onRefresh={() => void nodes.refetch()}
              refreshing={nodes.isFetching}
              section={search.section}
              update={updates.data?.find((row) => row.node_id === selected.id)}
              onClose={closeMachine}
              inSheet
            />
          ) : null}
        </SheetContent>
      </Sheet>
    </div>
  );
}
