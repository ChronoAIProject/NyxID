import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { isEligibleMachineSpecialist } from "@/lib/machine-agent-eligibility";
import { useAuthStore } from "@/stores/auth-store";
import { Label, FieldHelp } from "@/components/ui/label";
import { useEffect, useRef, useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { zodResolver } from "@hookform/resolvers/zod";
import { OrgScopeSelect } from "@/components/shared/org-scope-select";
import { WorkspacePageHeader as PageHeader } from "@/components/assistant/workspace-page-header";
import { CopyableField } from "@/components/shared/copyable-field";
import {
  GroupedInput as Input,
  GroupedList,
  GroupedRow,
  GroupedSelectTrigger as SelectTrigger,
} from "@/components/ui/grouped-list";
import {
  GroupedField as FormItem,
  GroupedLabel as FormLabel,
  GroupedMessage as FormMessage,
} from "@/components/ui/grouped-fields";
import { GroupedDialogActions } from "@/components/ui/grouped-form";
import { Checkbox } from "@/components/ui/checkbox";
import { Switch } from "@/components/ui/switch";
import {
  SegmentedControl as Tabs,
  SegmentedControlList as TabsList,
  SegmentedControlTrigger as TabsTrigger,
} from "@/components/ui/segmented-control";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectValue,
} from "@/components/ui/select";
import { Form, FormField, FormControl, useAppForm } from "@/components/ui/form";
import { usePublicConfig } from "@/hooks/use-public-config";
import { useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import {
  useMachineSetup,
  useCreateMachineSetup,
  issueMachineSetup,
  useVerifiedUpdaterImage,
} from "@/hooks/use-machines";
import {
  SHARED_LEGACY_WARNING,
  SINGLE_USER_WARNING,
  machineChoicesSchema,
  machineSetupCommand,
  type MachineChoices,
} from "@/schemas/machines";
import { labels, SetupProgress, SetupSafety } from "./machine-setup-shared";
import { MachineSetupRecovery, selectSetupRecovery } from "./machine-setup-recovery";

export type SetupSearch = { setup?: string; where?: MachineChoices["where"] };

export function MachineSetupContent({ search, focusName, onStartNew }: {
  readonly search: SetupSearch;
  readonly focusName: boolean;
  readonly onStartNew: (where: MachineChoices["where"]) => Promise<void>;
}) {
  useUiTranslation();
  const navigate = useNavigate();
  const initialSelfHostedWhere: MachineChoices["where"] | undefined =
    search.where === "this_computer" ||
    search.where === "vm" ||
    search.where === "docker"
      ? search.where
      : undefined;
  const [id, setId] = useState(search.setup);
  const setup = useMachineSetup(id);
  const create = useCreateMachineSetup();
  const config = usePublicConfig();
  const agents = useNyxBotAgents();
  const [command, setCommand] = useState<string>();
  const [issuing, setIssuing] = useState(false);
  const [error, setError] = useState<string>();
  const initialDefaults: MachineChoices = {
    owner_id: null,
    separation: "automatic",
    legacy_warning_acknowledged: false,
    name: "my-machine",
    where: initialSelfHostedWhere ?? "this_computer",
    capabilities: [],
    grant_to: null,
    automatic_updates: true,
  };
  const baseline = useRef<MachineChoices>(initialDefaults);
  const form = useAppForm<MachineChoices>({
    resolver: zodResolver(machineChoicesSchema),
    defaultValues: initialDefaults,
  });
  const { setFocus } = form;
  useEffect(() => {
    if (focusName) setFocus("name");
  }, [focusName, setFocus]);
  const savedChoices = setup.data?.choices;
  const reviewing = setup.data?.status === "review";
  const prefilledReview = useRef(false);
  useEffect(() => {
    if (!savedChoices || (reviewing && prefilledReview.current)) return;
    prefilledReview.current = reviewing;
    const next: MachineChoices = {
      ...savedChoices,
      owner_id: savedChoices.owner_id ?? null,
      separation: savedChoices.separation ?? "automatic",
      legacy_warning_acknowledged: !reviewing && savedChoices.legacy_warning_acknowledged === true,
      automatic_updates: savedChoices.automatic_updates ?? true,
    };
    baseline.current = next;
    form.reset(next);
  }, [savedChoices, reviewing, form]);
  useEffect(() => {
    if (
      setup.data &&
      ["connected", "expired", "failed"].includes(setup.data.status)
    )
      setCommand(undefined);
  }, [setup.data]);
  const updater = useVerifiedUpdaterImage();
  const where = form.watch("where");
  const organizationOwned = Boolean(form.watch("owner_id"));
  const capabilities = form.watch("capabilities");
  const ownerId = form.watch("owner_id");
  const actorId = useAuthStore(state => state.user?.id);
  const selectedSpecialist = form.watch("grant_to");
  const locked =
    issuing ||
    Boolean(command) ||
    Boolean(id && !reviewing);
  const recovery = selectSetupRecovery({
    activeId: id,
    setup: setup.data,
    hasCommand: Boolean(command),
    issuing,
  });
  const visibleError =
    recovery.kind === "issued-unavailable"
      ? setup.error?.message
      : error ?? setup.error?.message;
  useEffect(() => {
    if (locked || !selectedSpecialist || !agents.data) return;
    const eligible = agents.data.agents.some(agent =>
      agent.id === selectedSpecialist && isEligibleMachineSpecialist(agent, ownerId, actorId),
    );
    if (!eligible) form.setValue("grant_to", null);
  }, [locked, selectedSpecialist, ownerId, actorId, agents.data, form]);
  async function submit(choices: MachineChoices) {
    setError(undefined);
    setIssuing(true);
    try {
      if (choices.where === "docker" && !config.data?.version)
        throw new Error(
          "Server release version is unavailable. Reload before creating the Docker command.",
        );
      if (
        choices.where === "docker" &&
        (!updater.data?.image || updater.data.version !== config.data?.version)
      )
        throw new Error("Verifying the updater image, try again shortly.");
      const row = id ? { id } : await create.mutateAsync(choices);
      setId(row.id);
      const issued = await issueMachineSetup(row.id, choices);
      const wsUrl =
        config.data?.node_ws_url ??
        `${window.location.protocol === "https:" ? "wss" : "ws"}://${window.location.host}/api/v1/nodes/ws`;
      setCommand(
        machineSetupCommand(
          choices,
          issued.token,
          wsUrl,
          config.data?.version,
          updater.data?.image ?? undefined,
        ),
      );
      issued.token = "";
      baseline.current = choices;
      form.reset(choices);
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "Could not create setup command",
      );
    } finally {
      setIssuing(false);
    }
  }
  return (
    <div
      className="ph-no-capture max-w-2xl space-y-6"
      data-private="true"
      data-ph-no-capture
    >
      <PageHeader
        title={translateUi("Add a machine")}
        description={translateUi("Choose where the machine runs.")}
      />
      <Tabs
        value={where}
        onValueChange={(value) => {
          const wasDirty = form.formState.isDirty;
          const nextBaseline: MachineChoices = {
            ...baseline.current,
            where: value as MachineChoices["where"],
          };
          baseline.current = nextBaseline;
          form.reset(nextBaseline, {
            keepDirtyValues: true,
            keepDirty: wasDirty,
            keepErrors: true,
            keepTouched: true,
          });
        }}
      >
        <TabsList aria-label={translateUi("Choose where the machine runs.")}>
          <TabsTrigger
            value="this_computer"
            disabled={locked}
            className="px-2 sm:px-3"
          >{translateUi("This computer")}</TabsTrigger>
          <TabsTrigger value="vm" disabled={locked} className="px-2 sm:px-3">{translateUi("Remote VM")}</TabsTrigger>
          <TabsTrigger
            value="docker"
            disabled={locked}
            className="px-2 sm:px-3"
          >{translateUi("Docker")}</TabsTrigger>
        </TabsList>
      </Tabs>
      <div className="space-y-1">
        <h2 className="type-card-title">{organizationOwned ? translateUi("Organization connection") : translateUi("Personal connection")}</h2>
        <p className="text-14 text-muted-foreground">{{
          this_computer: translateUi("Connect this computer by running the setup command on it."),
          vm: translateUi("Connect a VM you already manage by running the setup command inside it."),
          docker: translateUi("Run the setup command on your Docker host to start a machine container."),
        }[where]}</p>
      </div>
      <SetupSafety docker={where === "docker"} />
      <Form {...form}>
          <form onSubmit={form.handleSubmit(submit)} className="space-y-6">
            <GroupedList title={translateUi("Machine")}>
              <FormField
                control={form.control}
                name="owner_id"
                render={({ field }) => (
                  <FormItem inline>
                    <FormLabel>{translateUi("Machine owner")}</FormLabel>
                    <FormControl>
                      <OrgScopeSelect
                        grouped
                        value={field.value ?? null}
                        onChange={(value) => field.onChange(value || null)}
                        disabled={locked}
                        label={translateUi("Machine owner")}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              <FormField
                control={form.control}
                name="name"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Machine name")}</FormLabel>
                    <FormControl>
                      <Input {...field} disabled={locked} autoComplete="off" />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
            </GroupedList>
            <GroupedList
              title={translateUi("Agent separation")}
              footer={
                <>
                  <p>{translateUi("Automatic and required refuse when the real host probes cannot confirm support. macOS and browserless nodes need an informed legacy choice or a supported Linux host.")}</p>
                  {where !== "docker" && (
                    <p>{translateUi("On Linux, provision distinct OS users by running the generated setup command with sudo and --separate-users. Separation also needs a managed browser; enable Browser only if you want to grant that capability. The command preserves your selected capabilities.")}</p>
                  )}
                  {form.watch("separation") === "shared_legacy" && (
                    <p className="text-warning">{translateUi(SHARED_LEGACY_WARNING)}</p>
                  )}
                </>
              }
            >
              <FormField
                control={form.control}
                name="separation"
                render={({ field }) => (
                  <FormItem inline>
                    <FormLabel className="flex-1 text-foreground">{translateUi("Agent separation")}</FormLabel>
                    <Select value={field.value ?? "automatic"} disabled={locked} onValueChange={value => {
                      // The hidden select can emit an empty value during reset.
                      // Preserve the reviewed choice until a valid option is selected.
                      if (!["automatic", "require_separated", "shared_legacy"].includes(value)) return;
                      field.onChange(value);
                      form.setValue("legacy_warning_acknowledged", false);
                    }}>
                      <FormControl><SelectTrigger><SelectValue /></SelectTrigger></FormControl>
                      <SelectContent>
                        <SelectItem value="automatic">{translateUi("Automatic — require confirmed supported separation")}</SelectItem>
                        <SelectItem value="require_separated">{translateUi("Require separated workspaces and browsers")}</SelectItem>
                        <SelectItem value="shared_legacy">{translateUi("Explicit shared legacy access")}</SelectItem>
                      </SelectContent>
                    </Select>
                    <FormMessage />
                  </FormItem>
                )}
              />
              {form.watch("separation") === "shared_legacy" && (
                <GroupedRow asChild>
                  <Label>
                    <span className="flex-1">{translateUi("I explicitly accept shared legacy access and this warning.")}</span>
                    <Switch disabled={locked} checked={form.watch("legacy_warning_acknowledged") === true} onCheckedChange={value => form.setValue("legacy_warning_acknowledged", value === true)} />
                    <FormField control={form.control} name="legacy_warning_acknowledged" render={() => <FormMessage />} />
                  </Label>
                </GroupedRow>
              )}
            </GroupedList>
            <GroupedList title={translateUi("Enable on this machine")} footer={translateUi("Choose at least one tool to connect this machine. Commands run with the operating system user’s permissions.")}>
              {(["shell", "files", "browser", "computer"] as const).map(
                (capability) => (
                  <GroupedRow key={capability} asChild>
                    <Label>
                      <span className="flex-1">{translateUi(labels[capability])}{capability === "computer" && !capabilities.includes("browser") ? <FieldHelp className="block">{translateUi("Enable Browser first")}</FieldHelp> : null}</span>
                      <Checkbox
                        disabled={locked || (capability === "computer" && !capabilities.includes("browser"))}
                        checked={capabilities.includes(capability)}
                        onCheckedChange={(checked) =>
                          form.setValue(
                            "capabilities",
                            checked
                              ? [...capabilities, capability]
                              : capabilities.filter((c) => c !== capability && !(capability === "browser" && c === "computer")),
                          )
                        }
                      />
                    </Label>
                  </GroupedRow>
                ),
              )}
            </GroupedList>
            <GroupedList
              title={translateUi("Specialist access")}
              footer={translateUi("After the machine connects, open Details in Machines to review the specialist’s workspace and allowed tools.")}
            >
              <FormField
                control={form.control}
                name="grant_to"
                render={({ field }) => (
                  <FormItem inline>
                    <FormLabel>{translateUi("Select a specialist for this machine")}</FormLabel>
                    <Select
                      value={field.value ?? "none"}
                      disabled={locked}
                      onValueChange={(value) =>
                        field.onChange(!value || value === "none" ? null : value)
                      }
                    >
                      <FormControl>
                        <SelectTrigger>
                          <SelectValue />
                        </SelectTrigger>
                      </FormControl>
                      <SelectContent>
                        <SelectItem value="none">{translateUi("No specialist assignment")}</SelectItem>
                        {agents.data?.agents
                          .filter(
                            (agent) =>
                              isEligibleMachineSpecialist(agent, ownerId, actorId),
                          )
                          .map((agent) => (
                            <SelectItem key={agent.id} value={agent.id}>
                              {agent.display_name ?? agent.name}
                            </SelectItem>
                          ))}
                      </SelectContent>
                    </Select>
                    <FormMessage />
                  </FormItem>
                )}
              />
            </GroupedList>
            <GroupedList
              title={translateUi("Updates")}
              footer={
                <>
                  <p>{translateUi("Update automatically when idle (recommended). Updates wait for work and desktop sessions to end, and notify you.")}</p>
                  {where === "docker" && (
                    <p>{translateUi("The command also installs a small updater companion. Its Docker socket grants host-root access; only the node supervisor can request an update, and the helper accepts only a release version, verifies the official image attestation and restores the previous container if reconnection fails. Your identity and workspace volumes are preserved.")}</p>
                  )}
                  {where !== "docker" &&
                    (capabilities.includes("computer") ||
                      capabilities.includes("browser")) && (
                      <p>
                        {translateUi(SINGLE_USER_WARNING)}{translateUi(" To enable saved-login typing later, open Machines → Details → Settings and rules. Setup asks once for administrator access to install browser policies. On macOS, also allow Screen Recording and Accessibility.")}</p>
                    )}
                </>
              }
            >
              <GroupedRow asChild>
                <Label>
                  <Switch
                    className="order-last shrink-0"
                    checked={form.watch("automatic_updates") ?? true}
                    disabled={locked}
                    onCheckedChange={(value) =>
                      form.setValue("automatic_updates", value === true)
                    }
                  />
                  <span className="flex-1">{translateUi("Update automatically when idle")}</span>
                </Label>
              </GroupedRow>
            </GroupedList>
            {!locked && (
              <GroupedDialogActions
                inline
                intent="create"
                cancel={() => void navigate({ to: "/assistant/machines" })}
                label={translateUi("machine setup")}
                dirty={form.formState.isDirty}
                pending={issuing}
                disabled={!capabilities.length || !form.watch("name")}
                save={form.handleSubmit(submit)}
                discard={() => {
                  form.reset(baseline.current);
                  setError(undefined);
                }}
                saveLabel={translateUi("Create my setup command")}
              />
            )}
          </form>
        </Form>
      {command ? (
        <GroupedList
          title={translateUi("Run on your machine")}
          footer={translateUi("Single-use command, shown only here. Do not paste it into chat. It expires in 15 minutes.")}
        >
          <GroupedRow>
            <CopyableField
              grouped
              label={translateUi("Run on your machine")}
              value={command}
            />
          </GroupedRow>
        </GroupedList>
      ) : null}
      {setup.data ? <SetupProgress setup={setup.data} /> : null}
      {recovery.kind !== "none" && (
        <MachineSetupRecovery
          recovery={recovery}
          onStartNew={() => onStartNew(where)}
        />
      )}
      {visibleError ? (
        <GroupedList
          footer={
            <p role="alert" className="text-destructive">
              {visibleError}
            </p>
          }
        />
      ) : null}
    </div>
  );
}
