import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { ASSISTANT_BOX, ASSISTANT_PAGE_WIDTH, ASSISTANT_PANEL_SCRIM } from "@/components/assistant/ui/surfaces";
import {
  GroupedPage,
  GroupedSheet as Sheet,
  GroupedSheetContent as SheetContent,
} from "@/components/ui/grouped-dialog";
import {
  MachineIsolationBadge,
  MachineSharingBadge,
} from "@/components/shared/machine-isolation";
import { useState, type ReactNode } from "react";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { Monitor, History, Plus } from "lucide-react";
import { useMachineUpdates, useRemoteMachines } from "@/hooks/use-machines";
import type { MachineUpdateStatus, RemoteMachine } from "@/schemas/machines";
import { RemoteMachineDetail } from "@/components/machines/remote-machine-detail";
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
  readonly onOpen: () => void;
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

function HostedMachineCard({ machine, onOpen }: { readonly machine: RemoteMachine; readonly onOpen: () => void }) {
  const label = (value: string) => value.replaceAll("_", " ").replace(/^./, (c) => c.toUpperCase());
  const state = machine.resource_state;
  return (
    <MachineCard
      name={machine.name ?? machine.sandbox_name}
      hosting={translateUi("Managed by NyxID")}
      status={<Badge variant={state === "ready" ? "success" : state === "failed" ? "destructive" : "secondary"}>{translateUi(label(state))}</Badge>}
      onOpen={onOpen}
    >
      <p>{translateUi("Billing: ")}{translateUi(label(machine.billing_state))}{translateUi(" · Authorization:")}{" "}{translateUi(label(machine.authorization_state))}</p>
      <p>{translateUi("Generation {{value1}}", { value1: machine.runtime_generation })} · {translateUi("{{value1}} GiB workspace", { value1: machine.profile.workspace_gib })}</p>
    </MachineCard>
  );
}

function connectionLabel(node: NodeInfo) {
  return node.owner.kind === "org" ? translateUi("Organization connection") : translateUi("Personal connection");
}

function ConnectedMachineDetail({ node, update, initialSection, onClose, onRefresh, refreshing, inSheet }: {
  readonly node: NodeInfo;
  readonly update?: MachineUpdateStatus;
  readonly initialSection?: MachineDetailSection;
  readonly onClose: () => void;
  readonly onRefresh: () => void;
  readonly refreshing: boolean;
  readonly inSheet?: boolean;
}) {
  const [tab, setTab] = useState<string>(initialSection ?? "overview");
  return (
    <MachineDetailLayout
      name={node.name}
      hosting={connectionLabel(node)}
      status={<NodeStatusBadge status={node.status} isConnected={node.is_connected} />}
      capabilities={node.machine ? nodeCapabilities(node.machine) : undefined}
      sharing={<MachineSharingBadge />}
      onRefresh={onRefresh}
      refreshing={refreshing}
      tab={tab}
      onTabChange={setTab}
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
  readonly onSettings: () => void;
  readonly onActivity: () => void;
  readonly update?: MachineUpdateStatus;
}) {
  useUiTranslation();
  const machine = node.machine!;
  const desktopEnabled = machine.computer || machine.browser;
  return (
    <MachineCard
      name={node.name}
      hosting={connectionLabel(node)}
      status={<NodeStatusBadge status={node.status} isConnected={node.is_connected} />}
      onOpen={onSettings}
      actions={
        <>
          {!desktopEnabled ? (
            <Button onClick={onSettings}>{translateUi("Set up remote desktop")}</Button>
          ) : node.is_connected ? (
            <Button asChild>
              <Link to="/assistant/machines/$nodeId/desktop" params={{ nodeId: node.id }}>
                {translateUi("Watch / Take over desktop")}
              </Link>
            </Button>
          ) : (
            <Button disabled>{translateUi("Watch / Take over desktop")}</Button>
          )}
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
  const remote = useRemoteMachines();
  const orgs = useOrgs();
  const userId = useAuthStore((state) => state.user?.id);
  const [selectedId, setSelectedId] = useState<string | undefined>(
    search.machine,
  );
  const [linkedMachine, setLinkedMachine] = useState(search.machine);
  if (linkedMachine !== search.machine) {
    setLinkedMachine(search.machine);
    setSelectedId(search.machine);
  }
  const adminOrgs = new Set(
    orgs.data?.filter((org) => org.your_role === "admin").map((org) => org.id),
  );
  const hostedMachines = remote.data ?? [];
  const hostedIds = new Set(hostedMachines.map((machine) => machine.node_id));
  const machines = (nodes.data ?? []).filter(
    (node) =>
      node.machine &&
      node.metadata?.provisioning_source !== "remote_machine" &&
      !hostedIds.has(node.id) &&
      (node.owner.id === userId ||
        (node.owner.kind === "org" && adminOrgs.has(node.owner.id))),
  );
  const selected = machines.find((node) => node.id === selectedId);
  const selectedRemote = hostedMachines.find(
    (machine) => machine.node_id === selectedId,
  );
  // Deleted resources leave the active list but retain an owner-readable
  // tombstone. Resolve direct links independently so cleanup stays reviewable.
  const knownSelfHosted = (nodes.data ?? []).some(node => node.id === selectedId && node.machine && node.metadata?.provisioning_source !== "remote_machine" && !hostedIds.has(node.id));
  const remoteDetailId =
    selectedRemote?.node_id ??
    (selectedId &&
    selectedId === search.machine &&
    !knownSelfHosted &&
    !selected &&
    !nodes.isPending
      ? selectedId
      : undefined);
  function openMachine(machineId: string, section?: MachineDetailSection) {
    setSelectedId(machineId);
    void navigate({
      to: "/assistant/machines",
      search: { machine: machineId, section },
    });
  }
  function closeMachine() {
    setSelectedId(undefined);
    void navigate({ to: "/assistant/machines", search: search.tab === "logins" ? { tab: "logins" } : {} });
  }
  return (
    <div className={`${ASSISTANT_PAGE_WIDTH} w-full min-w-0 pt-2.5`}>
      <header className="mb-8 flex flex-wrap items-end gap-4">
        <div className="min-w-0 flex-1">
          <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            {translateUi("Workspace · Machines")}
          </div>
          <h1 className="type-assistant-headline text-foreground">
            {translateUi("Computers your agents")} <em>{translateUi("can use")}</em>.
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("Computers your agents can work on: ours in the cloud, or your own.")}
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
          {remote.error && (
            <ErrorBanner
              message={translateUi("Remote machine management could not be loaded. This deployment may not expose it yet.")}
              onRetry={() => void remote.refetch()}
            />
          )}
          {!remote.isPending && !remote.error && !remote.discoveryComplete && (
            <p role="status" className="text-14 text-muted-foreground">{translateUi("Complete remote Machine discovery is not confirmed by this server.")}</p>
          )}
          {remote.isPending || nodes.isPending || orgs.isPending ? (
            <p role="status">{translateUi("Loading machines…")}</p>
          ) : null}
          {nodes.error || orgs.error ? <ErrorBanner message={translateUi("Could not load machines.")} onRetry={() => { void nodes.refetch(); void orgs.refetch(); }} /> : null}
          {knownSelfHosted && !selected ? <p role="status" className="type-secondary text-text-tertiary">{translateUi("This machine is available to you, but its settings require the owner or an organization admin.")}</p> : null}
          {!nodes.isPending &&
          !orgs.isPending &&
          !nodes.error &&
          !orgs.error &&
          !remote.isPending && !remote.error && remote.discoveryComplete &&
          !hostedMachines.length && !machines.length ? (
            <p className="rounded-xl border border-border/50 p-6 text-14 text-muted-foreground">{translateUi("No machines yet.")}</p>
          ) : null}
          <div className="grid gap-4 xl:grid-cols-2">
            {!remote.error && hostedMachines.map((machine) => (
              <HostedMachineCard key={machine.node_id} machine={machine} onOpen={() => openMachine(machine.node_id)} />
            ))}
            {machines.map((node) => (
              <SelfHostedMachineCard
                key={node.id}
                node={node}
                update={updates.data?.find((row) => row.node_id === node.id)}
                onSettings={() => openMachine(node.id)}
                onActivity={() => openMachine(node.id, "activity")}
              />
            ))}
          </div>
        </TabsContent>
        <TabsContent value="logins" className="mt-6">
          <SavedLoginsPage />
        </TabsContent>
      </Tabs>
      <Sheet
        open={Boolean(selected || remoteDetailId)}
        onOpenChange={(open) => { if (!open) closeMachine(); }}
      >
        <SheetContent side="panel" overlayClassName={ASSISTANT_PANEL_SCRIM} className="min-w-0 overflow-y-auto p-[18px]">
          <SheetHeader className="sr-only h-0 overflow-hidden p-0">
            <SheetTitle>{translateUi("Machine details")}</SheetTitle>
            <SheetDescription>{translateUi("Overview, access, activity and settings for this machine.")}</SheetDescription>
          </SheetHeader>
          {selected ? (
            <ConnectedMachineDetail
              key={`${userId}:${selected.id}:${search.section ?? ""}`}
              node={selected}
              onRefresh={() => void nodes.refetch()}
              refreshing={nodes.isFetching}
              initialSection={search.section}
              update={updates.data?.find((row) => row.node_id === selected.id)}
              onClose={closeMachine}
              inSheet
            />
          ) : remoteDetailId ? (
            <RemoteMachineDetail
              key={`${userId}:${remoteDetailId}:${search.section ?? ""}:${search.operation ?? ""}:${search.confirmation ?? ""}`}
              initialSection={search.section}
              operationId={search.operation}
              confirmationId={search.confirmation}
              machineId={remoteDetailId}
              onClose={closeMachine}
              initialMachine={selectedRemote}
              node={
                nodes.error
                  ? undefined
                  : nodes.data?.find(
                      (node) =>
                        node.id === remoteDetailId && node.owner.id === userId,
                    )
              }
              inSheet
            />
          ) : null}
        </SheetContent>
      </Sheet>
    </div>
  );
}
