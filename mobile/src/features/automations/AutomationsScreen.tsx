import { useAppLanguage } from "../../i18n/LanguageProvider";
import { translateApp } from "../../i18n/appTranslation";
import { useEffect, useRef, useState } from "react";
import {
  Alert,
  AppState,
  Pressable,
  StyleSheet,
  TextInput,
  View,
} from "react-native";
import {
  Bell,
  CalendarClock,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Repeat,
  Search,
  Webhook,
  X,
} from "lucide-react-native";
import {
  useInfiniteQuery,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import type { NativeStackScreenProps } from "@react-navigation/native-stack";
import type {
  WorkspaceContentParamList,
  WorkspaceScreenProps,
} from "../../app/navigationTypes";
import { useOpenWorkspaceChat } from "../../app/WorkspaceHeader";
import { PrimaryButton } from "../../components/PrimaryButton";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { getAuthAccountId } from "../../lib/auth/authAccount";
import { AutomationEditor } from "./AutomationEditor";
import { AgentAvatar } from "../../components/AgentAvatar";
import { SkeletonCards } from "../../components/Skeleton";
import {
  SettingsCheckRow,
  SettingsGroup,
  SettingsPage,
  SettingsRow,
  usePopupMenu,
} from "../../components/settings/SettingsList";
import { DynamicTypeText as Text } from "../../components/DynamicTypeText";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { agentsApi } from "../../lib/api/agentsApi";
import { automationsApi } from "../../lib/api/automationsApi";
import { ApiError } from "../../lib/api/ApiError";
import type { AssistantAgent } from "../agents/agentContracts";
import { radius, spacing, typeScale, fonts } from "../../theme/designTokens";
import { useTheme } from "../../theme/ThemeContext";
import type { ThemeColors } from "../../theme/mobileTheme";
import type {
  Automation,
  AutomationRunsCursor,
} from "./automationContracts";
import { deviceTimezone, formatAutomationTime } from "./automationTime";
import {
  automationListDetail,
  automationPauseReason,
  automationReason,
  automationRunDetail,
  automationRunDuration,
  automationScheduleSummary,
  automationSourceLabel,
  automationStatusLabel,
  automationTarget,
  uniqueAutomationRuns,
} from "./automationPresentation";
import {
  AUTOMATIONS,
  AUTOMATION_SETTINGS,
  AutomationLoading,
  automationError,
  useAutomationRuntime,
  usePullRefresh,
} from "./AutomationUI";
import { UNCERTAIN_AUTOMATION_CREATE } from "./automationCreateOutcome";

const STATUSES = ["all", "active", "disabled"] as const;
const AGENTS_KEY = ["workspace", "agents", "list"] as const;

function useAgents(enabled: boolean) {
  useAppLanguage();
  return useQuery({
    queryKey: AGENTS_KEY,
    queryFn: ({ signal }) => agentsApi.list(signal),
    enabled,
    retry: false,
  });
}

/** Automation times always read in the phone's own local time. */
function useAutomationZone(_enabled: boolean) {
  useAppLanguage();
  return deviceTimezone();
}

function useAutomationRuns(id: string, enabled: boolean) {
  useAppLanguage();
  return useInfiniteQuery({
    queryKey: [...AUTOMATIONS, id, "runs"],
    initialPageParam: undefined as AutomationRunsCursor | undefined,
    queryFn: ({ signal, pageParam }) =>
      automationsApi.runs(id, pageParam, signal),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
    enabled,
    retry: false,
    refetchInterval: enabled ? 5000 : false,
  });
}

/** A failed load: the message, then a tinted Retry row. */
function AutomationRetry({
  error,
  label,
  onRetry,
}: {
  error: unknown;
  label: string;
  onRetry: () => void;
}) {
  useAppLanguage();
  return (
    <>
      <Notice tone="error" message={automationError(error)} />
      <SettingsGroup inset={false}>
        <SettingsRow
          tone="action"
          label={translateApp("Retry")}
          accessibilityLabel={label}
          onPress={onRetry}
        />
      </SettingsGroup>
    </>
  );
}

function useAutomationAction(
  runtime: ReturnType<typeof useAutomationRuntime>,
  isFocused: () => boolean,
) {
  const client = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{
    error: boolean;
    message: string;
  }>();
  const running = useRef(false);
  const mounted = useRef(true);
  const availability = useRef(runtime);
  availability.current = runtime;
  const epoch = useRef(getAuthEpoch());
  const account = useRef(getAuthAccountId());

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  function canAct() {
    return (
      mounted.current &&
      isFocused() &&
      availability.current.active &&
      availability.current.online &&
      AppState.currentState === "active" &&
      epoch.current === getAuthEpoch() &&
      account.current === getAuthAccountId() &&
      !!account.current
    );
  }

  async function perform(
    action: (context: {
      expectedAccountId: string;
      beforeSend: () => void;
    }) => Promise<unknown>,
    message: string,
    after?: () => void,
  ) {
    const accountId = account.current;
    if (running.current || !canAct() || !accountId) return;
    running.current = true;
    setBusy(true);
    setFeedback(undefined);
    try {
      await action({
        expectedAccountId: accountId,
        beforeSend: () => {
          if (!canAct())
            throw new Error(
              translateApp("Return to this automation to continue."),
            );
        },
      });
      if (canAct()) {
        setFeedback({ error: false, message });
        after?.();
      }
    } catch (error) {
      if (canAct())
        setFeedback({ error: true, message: automationError(error) });
    } finally {
      running.current = false;
      if (mounted.current && epoch.current === getAuthEpoch()) setBusy(false);
      if (epoch.current === getAuthEpoch())
        void client.invalidateQueries({ queryKey: AUTOMATIONS });
    }
  }

  function confirm(
    title: string,
    detail: string,
    label: string,
    commit: () => void,
  ) {
    if (!canAct() || running.current) return;
    Alert.alert(title, detail, [
      { text: translateApp("Cancel"), style: "cancel" },
      { text: label, style: "destructive", onPress: commit },
    ]);
  }

  return { busy, feedback, perform, confirm };
}

function AutomationActionFeedback({
  feedback,
}: {
  feedback?: { error: boolean; message: string };
}) {
  return feedback ? (
    <Notice
      tone={feedback.error ? "error" : undefined}
      message={feedback.message}
    />
  ) : null;
}

const STATUS_OPTIONS = [
  {
    value: "all",
    get label() {
      return translateApp("All");
    },
  },
  {
    value: "active",
    get label() {
      return translateApp("Active");
    },
  },
  {
    value: "disabled",
    get label() {
      return translateApp("Paused");
    },
  },
] as const;

export function AutomationsScreen({
  navigation,
  route,
}: WorkspaceScreenProps<"Automations">) {
  useAppLanguage();
  const { colors } = useTheme();
  const runtime = useAutomationRuntime();
  const client = useQueryClient();
  const [editor, setEditor] = useState<{
    watchId?: string;
    prefill?: Awaited<ReturnType<typeof automationsApi.setup>>;
  }>();
  const accountId = getAuthAccountId();
  const [handledSetup, setHandledSetup] = useState<string>();
  const [creationUncertainAt, setCreationUncertainAt] = useState<number>();
  const [reviewingCreate, setReviewingCreate] = useState(false);
  const setupId = route.params?.setupId;
  const setupPending = !!setupId && setupId !== handledSetup && !editor;
  const setup = useQuery({
    queryKey: [...AUTOMATIONS, "setup", setupId, accountId],
    queryFn: ({ signal }) =>
      automationsApi.setup(setupId!, {
        signal,
        expectedAccountId: accountId ?? undefined,
      }),
    enabled: setupPending && runtime.active && runtime.online,
    retry: false,
    gcTime: 0,
  });
  function closeEditor() {
    if (editor?.watchId) setHandledSetup(editor.watchId);
    setEditor(undefined);
  }
  const [search, setSearch] = useState("");
  const [status, setStatus] = useState<(typeof STATUSES)[number]>("all");
  const [agentId, setAgentId] = useState(route.params?.agentId ?? "");
  const statusMenu = usePopupMenu({
    options: STATUS_OPTIONS,
    value: status,
    onChange: setStatus,
  });
  const list = useQuery({
    queryKey: [...AUTOMATIONS, "list"],
    queryFn: ({ signal }) => automationsApi.list(signal),
    enabled: runtime.active,
    retry: false,
    refetchInterval: runtime.active ? 15_000 : false,
  });
  const creationUncertain = creationUncertainAt !== undefined;
  const awaitingCreateReview =
    creationUncertain &&
    (reviewingCreate ||
      !list.isSuccess ||
      list.isFetching ||
      list.dataUpdatedAt === creationUncertainAt);
  useEffect(() => {
    if (
      awaitingCreateReview ||
      !setupPending ||
      !setup.data ||
      !runtime.active ||
      !runtime.online
    )
      return;
    setEditor({ watchId: setupId, prefill: setup.data });
  }, [
    awaitingCreateReview,
    runtime.active,
    runtime.online,
    setup.data,
    setupId,
    setupPending,
  ]);
  const agents = useAgents(runtime.active);
  const zone = useAutomationZone(runtime.active);
  const settings = useQuery({
    queryKey: [...AUTOMATION_SETTINGS, getAuthEpoch()],
    queryFn: ({ signal }) => automationsApi.settings(signal),
    enabled: runtime.active,
    retry: false,
  });
  const pull = usePullRefresh(() => list.refetch());
  useEffect(() => {
    setAgentId(route.params?.agentId ?? "");
  }, [route.params?.agentId]);
  const rows = (list.data?.triggers ?? []).filter(
    (row) =>
      (status === "all" || row.status === status) &&
      (!agentId ||
        (row.delivery.type === "assistant" &&
          row.delivery.agent_id === agentId)) &&
      `${row.label} ${automationTarget(row, agents.data?.agents)}`
        .toLowerCase()
        .includes(search.trim().toLowerCase()),
  );
  const agent = agents.data?.agents.find((item) => item.id === agentId);
  const agentLabel = !agentId
    ? translateApp("All agents")
    : agent
      ? agent.display_name || agent.name
      : translateApp("Selected agent");
  const statusLabel =
    STATUS_OPTIONS.find((option) => option.value === status)?.label ??
    translateApp("All");
  return (
    <SettingsPage refreshing={pull.refreshing} onRefresh={pull.onRefresh}>
      <PrimaryButton
        label={translateApp("Create automation")}
        disabled={
          !runtime.active ||
          !runtime.online ||
          settings.isPending ||
          settings.isError ||
          (setupPending && !setup.error) ||
          awaitingCreateReview
        }
        onPress={() => {
          if (awaitingCreateReview) return;
          setCreationUncertainAt(undefined);
          setHandledSetup(setupId);
          setEditor({});
        }}
      />
      {creationUncertain && (
        <Notice message={translateApp(UNCERTAIN_AUTOMATION_CREATE)} />
      )}
      {settings.error && (
        <AutomationRetry
          error={settings.error}
          label={translateApp("Retry")}
          onRetry={() => void settings.refetch()}
        />
      )}
      {setupPending && setup.error && (
        <AutomationRetry
          error={setup.error}
          label={translateApp("Retry")}
          onRetry={() => void setup.refetch()}
        />
      )}
      {editor && (
        <AutomationEditor
          key={editor.watchId ?? "new"}
          agents={agents.data?.agents ?? []}
          agentId={agentId || undefined}
          defaultTimezone={settings.data?.timezone ?? zone}
          prefill={editor.prefill}
          watchId={editor.watchId}
          onDismiss={closeEditor}
          onCreateUncertain={async () => {
            const epoch = getAuthEpoch();
            setCreationUncertainAt(list.dataUpdatedAt);
            setReviewingCreate(true);
            setSearch("");
            setStatus("all");
            setAgentId("");
            closeEditor();
            try {
              // Refetch can reuse an initial read whose snapshot predates the create.
              await client.cancelQueries({
                queryKey: [...AUTOMATIONS, "list"],
                exact: true,
              });
              if (epoch !== getAuthEpoch() || accountId !== getAuthAccountId())
                return;
              await list.refetch();
            } finally {
              setReviewingCreate(false);
            }
          }}
          onSaved={(automation) => {
            closeEditor();
            void client.invalidateQueries({ queryKey: AUTOMATIONS });
            navigation.push("AutomationDetail", { id: automation.id });
          }}
        />
      )}
      <View style={styles.filters}>
        <View style={[styles.search, { backgroundColor: colors.segmentTrack }]}>
          <Search size={17} color={colors.textMuted} accessible={false} />
          <TextInput
            accessibilityLabel={translateApp("Search automations")}
            placeholder={translateApp("Search by name or agent")}
            placeholderTextColor={colors.textMuted}
            selectionColor={colors.primary}
            value={search}
            onChangeText={setSearch}
            autoCapitalize="none"
            autoCorrect={false}
            returnKeyType="search"
            style={[styles.searchInput, { color: colors.textPrimary }]}
          />
          {search ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={translateApp("Clear search")}
              onPress={() => setSearch("")}
              style={styles.clear}
            >
              <X size={16} color={colors.textMuted} />
            </Pressable>
          ) : null}
        </View>
        <View style={styles.chips}>
          <View ref={statusMenu.anchor} collapsable={false}>
            <FilterChip
              colors={colors}
              label={status === "all" ? translateApp("Status") : statusLabel}
              accessibilityLabel={translateApp("Status, {{status}}", {
                status: statusLabel,
              })}
              active={status !== "all"}
              menu
              onPress={statusMenu.open}
            />
          </View>
          <FilterChip
            colors={colors}
            label={agentLabel}
            accessibilityLabel={translateApp("Agent, {{label}}", {
              label: agentLabel,
            })}
            active={!!agentId}
            onPress={() =>
              navigation.push("AutomationAgentFilter", {
                agentId: agentId || undefined,
              })
            }
          />
        </View>
        {statusMenu.popup}
      </View>
      {!runtime.online && (
        <Notice
          message={translateApp(
            "You’re offline. Reconnect to refresh automations.",
          )}
        />
      )}
      {list.isPending && (
        <SkeletonCards
          accessibilityLabel={translateApp("Loading automations")}
        />
      )}
      {list.error && (
        <AutomationRetry
          error={list.error}
          label={translateApp("Retry automations")}
          onRetry={() => void list.refetch()}
        />
      )}
      {list.data && (
        <View style={styles.cards}>
          {rows.map((row) => (
            <AutomationCard
              key={row.id}
              row={row}
              colors={colors}
              zone={zone}
              agent={
                row.delivery.type === "assistant"
                  ? agents.data?.agents.find(
                      (item) =>
                        row.delivery.type === "assistant" &&
                        item.id === row.delivery.agent_id,
                    )
                  : undefined
              }
              target={automationTarget(row, agents.data?.agents)}
              onPress={() =>
                navigation.push("AutomationDetail", { id: row.id })
              }
            />
          ))}
          {!rows.length && (
            <View
              style={[styles.card, { backgroundColor: colors.groupedFill }]}
            >
              <Text style={[styles.cardTitle, { color: colors.textPrimary }]}>
                {list.data.triggers.length
                  ? translateApp("No matching automations")
                  : translateApp("No automations yet")}
              </Text>
              <Text style={[styles.cardMeta, { color: colors.textMuted }]}>
                {list.data.triggers.length
                  ? translateApp("Try another search, agent or status.")
                  : translateApp(
                      "Create an automation to run on a schedule or when an event arrives.",
                    )}
              </Text>
            </View>
          )}
        </View>
      )}
    </SettingsPage>
  );
}

function FilterChip({
  colors,
  label,
  accessibilityLabel,
  active,
  menu = false,
  onPress,
}: {
  colors: ThemeColors;
  label: string;
  accessibilityLabel: string;
  active: boolean;
  menu?: boolean;
  onPress: () => void;
}) {
  useAppLanguage();
  const Glyph = menu ? ChevronDown : ChevronRight;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel}
      accessibilityHint={
        menu
          ? translateApp("Opens a menu")
          : translateApp("Opens the agent list")
      }
      onPress={onPress}
      style={({ pressed }) => [
        styles.chip,
        {
          backgroundColor: active ? colors.primaryTone.bg : colors.segmentTrack,
          borderColor: active ? colors.primaryTone.border : "transparent",
        },
        pressed && { opacity: 0.7 },
      ]}
    >
      <Text
        numberOfLines={1}
        style={[
          styles.chipLabel,
          { color: active ? colors.primaryOnTint : colors.textPrimary },
        ]}
      >
        {label}
      </Text>
      <Glyph
        size={14}
        color={active ? colors.primaryOnTint : colors.textSecondary}
      />
    </Pressable>
  );
}

/** One automation as a card: who runs it, its state, when it runs next. */
function AutomationCard({
  row,
  colors,
  zone,
  agent,
  target,
  onPress,
}: {
  row: Automation;
  colors: ThemeColors;
  zone: string;
  agent?: AssistantAgent;
  target: string;
  onPress: () => void;
}) {
  useAppLanguage();
  const status = automationStatusLabel(row.status);
  const active = row.status === "active";
  const schedule = automationScheduleSummary(row, zone);
  const next =
    row.source === "schedule"
      ? active
        ? translateApp("Next {{date}}", {
            date: formatAutomationTime(row.next_run_at, zone),
          })
        : translateApp("No new scheduled runs while paused")
      : undefined;
  const pause = automationPauseReason(row.pause_reason);
  const detail = automationListDetail(row, target, zone);
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={`${row.label}, ${status}. ${detail}`}
      accessibilityHint={translateApp("Opens this automation")}
      onPress={onPress}
      style={({ pressed }) => [
        styles.card,
        { backgroundColor: colors.groupedFill },
        pressed && { backgroundColor: colors.navActive },
      ]}
    >
      <View style={styles.cardHead}>
        {agent ? (
          <AgentAvatar agent={agent} size="sm" />
        ) : (
          <View
            style={[styles.cardIcon, { backgroundColor: colors.segmentTrack }]}
          >
            {row.delivery.type === "notification" ? (
              <Bell size={15} color={colors.textSecondary} />
            ) : (
              <Webhook size={15} color={colors.textSecondary} />
            )}
          </View>
        )}
        <View style={styles.cardHeadText}>
          <Text
            numberOfLines={2}
            style={[styles.cardTitle, { color: colors.textPrimary }]}
          >
            {row.label}
          </Text>
          <Text
            numberOfLines={1}
            style={[styles.cardMeta, { color: colors.textMuted }]}
          >
            {`${target} · ${automationSourceLabel(row)}`}
          </Text>
        </View>
        <View
          style={[
            styles.status,
            {
              backgroundColor: active
                ? colors.successSoft
                : colors.segmentTrack,
            },
          ]}
        >
          <View
            style={[
              styles.statusDot,
              { backgroundColor: active ? colors.success : colors.textMuted },
            ]}
          />
          <Text
            numberOfLines={1}
            style={[
              styles.statusLabel,
              { color: active ? colors.success : colors.textSecondary },
            ]}
          >
            {status}
          </Text>
        </View>
      </View>
      <View style={[styles.cardRule, { backgroundColor: colors.borderSoft }]} />
      <View style={styles.cardLine}>
        <Repeat size={15} color={colors.textMuted} />
        <Text style={[styles.cardLineText, { color: colors.textSecondary }]}>
          {schedule}
        </Text>
      </View>
      {next ? (
        <View style={styles.cardLine}>
          <CalendarClock size={15} color={colors.textMuted} />
          <Text style={[styles.cardLineText, { color: colors.textSecondary }]}>
            {next}
          </Text>
        </View>
      ) : null}
      {pause ? (
        <View style={styles.cardLine}>
          <CircleAlert size={15} color={colors.warning} />
          <Text style={[styles.cardLineText, { color: colors.warning }]}>
            {pause}
          </Text>
        </View>
      ) : null}
    </Pressable>
  );
}

/** Automations › Agent: a checkmark list; the choice filters the list it came from. */
export function AutomationAgentFilterScreen({
  navigation,
  route,
}: NativeStackScreenProps<WorkspaceContentParamList, "AutomationAgentFilter">) {
  useAppLanguage();
  const runtime = useAutomationRuntime();
  const agents = useAgents(runtime.active);
  const selected = route.params?.agentId ?? "";
  const choose = (agentId: string) =>
    navigation.popTo(
      "Automations",
      { agentId: agentId || undefined },
      { merge: true },
    );
  const live = (agents.data?.agents ?? []).filter(
    (agent) => agent.status !== "destroyed",
  );
  return (
    <SettingsPage>
      {agents.error && (
        <AutomationRetry
          error={agents.error}
          label={translateApp("Retry agents")}
          onRetry={() => void agents.refetch()}
        />
      )}
      <SettingsGroup>
        <SettingsCheckRow
          label={translateApp("All agents")}
          selected={!selected}
          onPress={() => choose("")}
        />
        {live.map((agent) => (
          <SettingsCheckRow
            key={agent.id}
            leading={<AgentAvatar agent={agent} size="sm" />}
            label={agent.display_name || agent.name}
            selected={agent.id === selected}
            onPress={() => choose(agent.id)}
          />
        ))}
        {selected && !live.some((agent) => agent.id === selected) ? (
          <SettingsCheckRow
            label={translateApp("Selected agent")}
            selected
            onPress={() => choose(selected)}
          />
        ) : null}
      </SettingsGroup>
      {agents.isPending && <AutomationLoading />}
    </SettingsPage>
  );
}

export function AutomationDetailScreen({
  navigation,
  route,
}: NativeStackScreenProps<WorkspaceContentParamList, "AutomationDetail">) {
  useAppLanguage();
  const runtime = useAutomationRuntime();
  const [editing, setEditing] = useState(false);
  const client = useQueryClient();
  const actions = useAutomationAction(runtime, navigation.isFocused);
  const detail = useQuery({
    queryKey: [...AUTOMATIONS, "detail", route.params.id],
    queryFn: ({ signal }) => automationsApi.detail(route.params.id, signal),
    enabled: runtime.active,
    retry: false,
    refetchInterval: runtime.active ? 5000 : false,
  });
  const agents = useAgents(runtime.active);
  const zone = useAutomationZone(runtime.active);
  const pull = usePullRefresh(() => detail.refetch());
  const row = detail.data;
  const targetAgentId =
    row?.delivery.type === "assistant" ? row.delivery.agent_id : undefined;
  const restricted = agents.data?.agents.some(
    (agent) => agent.id === targetAgentId && agent.can_use === false,
  );
  const actionsDisabled =
    !runtime.active || !runtime.online || actions.busy || !!detail.error;
  const target = row ? automationTarget(row, agents.data?.agents) : "";
  const nextRuns = row
    ? row.status === "active" && row.source === "schedule"
      ? row.next_runs?.length
        ? row.next_runs
        : row.next_run_at
          ? [row.next_run_at]
          : []
      : []
    : [];
  const pause = row
    ? [
        automationPauseReason(row.pause_reason),
        row.status === "disabled"
          ? translateApp(
              "Future scheduled runs are paused. Existing run threads remain available.",
            )
          : undefined,
      ]
        .filter(Boolean)
        .join("\n\n")
    : "";
  return (
    <SettingsPage refreshing={pull.refreshing} onRefresh={pull.onRefresh}>
      {detail.isPending && <AutomationLoading />}
      {detail.error && (
        <AutomationRetry
          error={detail.error}
          label={translateApp("Retry automation")}
          onRetry={() => void detail.refetch()}
        />
      )}
      {row && (
        <>
          <AutomationActionFeedback feedback={actions.feedback} />
          <SettingsGroup
            title={translateApp("Automation actions")}
            inset={false}
          >
            <SettingsRow
              label={translateApp("Run now")}
              tone="action"
              disabled={
                actionsDisabled || row.status !== "active" || restricted
              }
              onPress={() =>
                void actions.perform(
                  (context) => automationsApi.runNow(row.id, context),
                  translateApp("Run queued"),
                )
              }
            />
            <SettingsRow
              label={translateApp("Edit automation")}
              disabled={actionsDisabled}
              onPress={() => setEditing(true)}
            />
            <SettingsRow
              label={
                row.status === "active"
                  ? translateApp("Pause automation")
                  : translateApp("Resume automation")
              }
              tone="action"
              disabled={
                actionsDisabled || (row.status !== "active" && restricted)
              }
              onPress={() => {
                const status = row.status === "active" ? "disabled" : "active";
                void actions.perform(
                  (context) =>
                    automationsApi.update(row.id, { status }, context),
                  status === "disabled"
                    ? translateApp("Automation paused")
                    : translateApp("Automation resumed"),
                );
              }}
            />
            <SettingsRow
              label={translateApp("Delete automation")}
              tone="danger"
              disabled={actionsDisabled}
              onPress={() =>
                actions.confirm(
                  translateApp("Delete automation"),
                  translateApp("Delete {{label}} and stop future runs?", {
                    label: row.label,
                  }),
                  translateApp("Delete"),
                  () =>
                    void actions.perform(
                      (context) => automationsApi.remove(row.id, context),
                      translateApp("Automation deleted"),
                      () => navigation.goBack(),
                    ),
                )
              }
            />
          </SettingsGroup>
          {editing && (
            <AutomationEditor
              row={row}
              agents={agents.data?.agents ?? []}
              defaultTimezone={zone}
              onDismiss={() => setEditing(false)}
              onSaved={(automation) => {
                client.setQueryData(
                  [...AUTOMATIONS, "detail", automation.id],
                  automation,
                );
                void client.invalidateQueries({ queryKey: AUTOMATIONS });
                setEditing(false);
              }}
            />
          )}
          <SettingsGroup inset={false} footer={pause || undefined}>
            <SettingsRow label={translateApp("Name")} value={row.label} />
            <SettingsRow
              label={translateApp("Status")}
              value={automationStatusLabel(row.status)}
            />
            <SettingsRow label={translateApp("Runs for")} value={target} />
            <SettingsRow
              label={translateApp("Starts")}
              value={automationSourceLabel(row)}
            />
          </SettingsGroup>
          <SettingsGroup
            title={translateApp("Schedule")}
            inset={false}
            footer={
              row.schedule?.kind === "cron" && row.schedule.timezone !== zone
                ? translateApp(
                    "Shown in your local time. This automation follows {{timezone}} time, including daylight saving changes.",
                    { timezone: row.schedule.timezone },
                  )
                : undefined
            }
          >
            <SettingsRow
              label={translateApp("Repeats")}
              value={automationScheduleSummary(row, zone)}
            />
            {row.schedule?.kind === "cron" && (
              <SettingsRow
                label={translateApp("Calendar expression")}
                value={row.schedule.expression}
              />
            )}
            {nextRuns.map((at, index) => (
              <SettingsRow
                key={at}
                label={
                  index === 0 ? translateApp("Next run") : translateApp("Then")
                }
                value={formatAutomationTime(at, zone)}
              />
            ))}
            <SettingsRow
              label={translateApp("Overlap")}
              value={
                row.overlap === "queue"
                  ? translateApp("Queue one run")
                  : translateApp("Skip overlapping runs")
              }
            />
          </SettingsGroup>
          <AutomationDelivery row={row} />
          <SettingsGroup title={translateApp("Runs")} inset={false}>
            {row.last_run ? (
              <SettingsRow
                label={translateApp("Latest run")}
                detail={[
                  formatAutomationTime(row.last_run.scheduled_at, zone),
                  automationReason(row.last_run.reason),
                ]
                  .filter(Boolean)
                  .join("\n")}
                value={automationStatusLabel(row.last_run.outcome)}
                valueTone={
                  row.last_run.outcome === "failed" ? "danger" : "default"
                }
              />
            ) : null}
            <SettingsRow
              label={translateApp("Run history")}
              onPress={() => navigation.push("AutomationRuns", { id: row.id })}
            />
          </SettingsGroup>
          {row.delivery.type === "webhook" && (
            <SettingsGroup inset={false}>
              <SettingsRow
                label={translateApp("Webhook deliveries")}
                onPress={() => navigation.push("AutomationWebhookDeliveries", { id: row.id })}
              />
            </SettingsGroup>
          )}
          {row.delivery.type === "assistant" && (
            <SettingsGroup
              inset={false}
              footer={translateApp(
                "Normal agent usage and billing apply. This automation uses existing agent permissions.",
              )}
            >
              <SettingsRow
                label={translateApp("Agent permissions")}
                onPress={() => {
                  if (row.delivery.type === "assistant")
                    navigation.push("AgentDetail", {
                      agentId: row.delivery.agent_id,
                    });
                }}
              />
            </SettingsGroup>
          )}
        </>
      )}
    </SettingsPage>
  );
}

function AutomationDelivery({ row }: { row: Automation }) {
  useAppLanguage();
  const d = row.delivery;
  if (d.type === "assistant")
    return (
      <>
        <SettingsGroup title={translateApp("Instruction")} inset={false}>
          <SettingsRow label={d.instruction} selectable />
        </SettingsGroup>
        <SettingsGroup title={translateApp("Delivery")} inset={false}>
          <SettingsRow
            label={translateApp("Thread")}
            value={
              d.thread_policy ??
              translateApp("Default for this agent and source")
            }
          />
          <SettingsRow
            label={translateApp("Result")}
            value={
              d.deliver_to.type === "chat"
                ? translateApp("Channel chat")
                : d.deliver_to.type === "notification"
                  ? translateApp("Notification")
                  : translateApp("Thread")
            }
          />
          <SettingsRow
            label={translateApp("Confirmation")}
            value={
              d.confirmation_policy === "destructive"
                ? translateApp("Destructive actions")
                : translateApp("Every changing action")
            }
          />
        </SettingsGroup>
      </>
    );
  return (
    <SettingsGroup title={translateApp("Delivery")} inset={false}>
      {d.type === "webhook" ? (
        <SettingsRow label={d.url} selectable />
      ) : d.type === "agent" ? (
        <SettingsRow label={d.conversation_id} mono selectable />
      ) : (
        <SettingsRow label={translateApp("Send a reminder notification.")} />
      )}
    </SettingsGroup>
  );
}

export function AutomationRunsScreen({
  navigation,
  route,
}: NativeStackScreenProps<WorkspaceContentParamList, "AutomationRuns">) {
  useAppLanguage();
  const runtime = useAutomationRuntime();
  const zone = useAutomationZone(runtime.active);
  const history = useAutomationRuns(route.params.id, runtime.active);
  const pull = usePullRefresh(() => history.refetch());
  const runs = uniqueAutomationRuns(history.data?.pages ?? []);
  return (
    <SettingsPage refreshing={pull.refreshing} onRefresh={pull.onRefresh}>
      {history.isPending && <AutomationLoading />}
      {history.error && (
        <AutomationRetry
          error={history.error}
          label={translateApp("Retry run history")}
          onRetry={() => void history.refetch()}
        />
      )}
      {history.data && (
        <SettingsGroup
          inset={false}
          footer={translateApp(
            "Up to 1,000 recent runs are retained for 90 days.",
          )}
        >
          {runs.map((run) => {
            const value = automationStatusLabel(run.outcome);
            const label = formatAutomationTime(run.scheduled_at, zone);
            const detail = automationRunDetail(run) || undefined;
            return (
              <SettingsRow
                key={run.id}
                label={label}
                detail={detail}
                value={value}
                valueTone={run.outcome === "failed" ? "danger" : "default"}
                accessibilityLabel={
                  detail
                    ? translateApp(
                        "Run scheduled {{label}}, {{amount}}. {{details}}",
                        { label: label, amount: value, details: detail },
                      )
                    : translateApp("Run scheduled {{label}}, {{amount}}", {
                        label: label,
                        amount: value,
                      })
                }
                accessibilityHint={translateApp("Opens this run")}
                onPress={() =>
                  navigation.push("AutomationRunDetail", {
                    id: route.params.id,
                    runId: run.id,
                  })
                }
              />
            );
          })}
          {!runs.length && (
            <SettingsRow
              label={translateApp("No runs yet")}
              detail={translateApp(
                "Scheduled, requested and event runs will appear here.",
              )}
            />
          )}
          {history.hasNextPage && (
            <SettingsRow
              tone="action"
              label={
                history.isFetchingNextPage
                  ? translateApp("Loading…")
                  : translateApp("Load Older Runs")
              }
              accessibilityLabel={translateApp("Load older runs")}
              accessibilityState={{ busy: history.isFetchingNextPage }}
              disabled={!runtime.online || history.isFetchingNextPage}
              onPress={() => void history.fetchNextPage()}
            />
          )}
        </SettingsGroup>
      )}
    </SettingsPage>
  );
}

/** Run history › one run: its times, outcome and thread. */
export function AutomationRunDetailScreen({
  navigation,
  route,
}: NativeStackScreenProps<WorkspaceContentParamList, "AutomationRunDetail">) {
  useAppLanguage();
  const openChat = useOpenWorkspaceChat();
  const runtime = useAutomationRuntime();
  const zone = useAutomationZone(runtime.active);
  const actions = useAutomationAction(runtime, navigation.isFocused);
  const { id, runId } = route.params;
  const detail = useQuery({
    queryKey: [...AUTOMATIONS, id, "run", runId],
    queryFn: ({ signal }) => automationsApi.runDetail(id, runId, signal),
    enabled: runtime.active,
    retry: false,
    refetchInterval: (query) => {
      const outcome = query.state.data?.outcome;
      return runtime.active && !query.state.error &&
        (outcome === "started" || outcome === "waiting" || outcome === "pending")
        ? 5000
        : false;
    },
  });
  const run = detail.data;
  const unavailable = detail.error instanceof ApiError &&
    (detail.error.statusCode === 403 || detail.error.statusCode === 404);
  if (!run || unavailable)
    return (
      <SettingsPage>
        {detail.isPending ? (
          <AutomationLoading />
        ) : detail.error && !unavailable ? (
          <AutomationRetry
            error={detail.error}
            label={translateApp("Retry run")}
            onRetry={() => void detail.refetch()}
          />
        ) : (
          <Notice
            message={translateApp(
              "This run is unavailable.",
            )}
          />
        )}
      </SettingsPage>
    );
  const duration = automationRunDuration(run);
  const reason = automationReason(run.reason ?? run.failure_reason?.code);
  return (
    <SettingsPage>
      <AutomationActionFeedback feedback={actions.feedback} />
      {run.can_cancel && (
        <SettingsGroup inset={false}>
          <SettingsRow
            label={translateApp("Cancel run")}
            tone="danger"
            disabled={
              !runtime.active ||
              !runtime.online ||
              actions.busy ||
              !!detail.error
            }
            onPress={() =>
              actions.confirm(
                translateApp("Cancel this automation run?"),
                translateApp(
                  "Stop this run and its delegated work. Completed actions remain completed.",
                ),
                translateApp("Cancel run"),
                () =>
                  void actions.perform(
                    (context) =>
                      automationsApi.cancelRun(
                        route.params.id,
                        run.id,
                        context,
                      ),
                    translateApp("Run cancellation requested"),
                  ),
              )
            }
          />
        </SettingsGroup>
      )}
      <SettingsGroup
        inset={false}
        footer={
          run.outcome === "waiting" && run.reason === "confirmation_required"
            ? translateApp(
                "Open the thread to review the required action card.",
              )
            : undefined
        }
      >
        <SettingsRow
          label={translateApp("Outcome")}
          value={automationStatusLabel(run.outcome)}
          valueTone={run.outcome === "failed" ? "danger" : "default"}
        />
        <SettingsRow
          label={translateApp("Scheduled")}
          value={formatAutomationTime(run.scheduled_at, zone)}
        />
        {run.started_at ? (
          <SettingsRow
            label={translateApp("Started")}
            value={formatAutomationTime(run.started_at, zone)}
          />
        ) : null}
        {run.finished_at ? (
          <SettingsRow
            label={translateApp("Finished")}
            value={formatAutomationTime(run.finished_at, zone)}
          />
        ) : null}
        {duration ? (
          <SettingsRow label={translateApp("Duration")} value={duration} />
        ) : null}
        {reason ? (
          <SettingsRow label={translateApp("Reason")} value={reason} />
        ) : null}
      </SettingsGroup>
      {run.missed && (
        <SettingsGroup title={translateApp("Missed")} inset={false}>
          <SettingsRow
            label={translateApp(
              "Missed {{count}} occurrences between {{startDate}} and {{endDate}}.",
              {
                count: run.missed.count,
                startDate: formatAutomationTime(run.missed.from, zone),
                endDate: formatAutomationTime(run.missed.through, zone),
              },
            )}
          />
        </SettingsGroup>
      )}
      {run.thread_id && (
        <SettingsGroup inset={false}>
          <SettingsRow
            tone="action"
            label={translateApp("Open Thread")}
            onPress={() => openChat({ conversationId: run.thread_id! })}
          />
        </SettingsGroup>
      )}
    </SettingsPage>
  );
}

const styles = StyleSheet.create({
  filters: { gap: spacing.md },
  search: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm - 2,
    borderRadius: radius.md + 2,
    paddingLeft: spacing.md,
    paddingRight: spacing.xs,
  },
  searchInput: {
    flex: 1,
    minWidth: 0,
    minHeight: 40,
    paddingVertical: spacing.sm,
    ...typeScale.label,
  },
  clear: {
    minWidth: 44,
    minHeight: 44,
    alignItems: "center",
    justifyContent: "center",
  },
  chips: { flexDirection: "row", flexWrap: "wrap", gap: spacing.sm },
  chip: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs,
    minHeight: 36,
    maxWidth: 260,
    paddingHorizontal: spacing.md + 2,
    borderRadius: 18,
    borderWidth: 1,
  },
  chipLabel: {
    ...typeScale.small,
    fontSize: 15,
    lineHeight: 20,
    flexShrink: 1,
  },
  cards: { gap: spacing.md },
  card: {
    borderRadius: radius.lg,
    padding: spacing.lg + 2,
    gap: spacing.sm,
  },
  cardHead: { flexDirection: "row", alignItems: "center", gap: spacing.md },
  cardIcon: {
    width: 28,
    height: 28,
    borderRadius: 14,
    alignItems: "center",
    justifyContent: "center",
  },
  cardHeadText: { flex: 1, minWidth: 0, gap: 2 },
  cardTitle: {
    ...typeScale.label,
    fontFamily: fonts.bodySemi,
    fontWeight: "600",
  },
  cardMeta: { ...typeScale.small },
  cardRule: { height: StyleSheet.hairlineWidth, marginVertical: spacing.xs },
  cardLine: { flexDirection: "row", alignItems: "flex-start", gap: spacing.sm },
  cardLineText: { ...typeScale.small, flex: 1, minWidth: 0 },
  status: {
    flexDirection: "row",
    alignItems: "center",
    gap: 5,
    borderRadius: 10,
    paddingHorizontal: spacing.sm,
    paddingVertical: 3,
  },
  statusDot: { width: 7, height: 7, borderRadius: 4 },
  statusLabel: { ...typeScale.small, fontSize: 13, lineHeight: 17 },
  footnote: { ...typeScale.small, paddingHorizontal: spacing.xxl },
});
