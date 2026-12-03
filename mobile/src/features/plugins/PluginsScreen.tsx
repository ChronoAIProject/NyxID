import { translateApp } from "../../i18n/appTranslation";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { useContext, useEffect, useRef, useState } from "react";
import {
  ActivityIndicator,
  AppState,
  SectionList,
  Keyboard,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from "react-native";
import { useIsFocused, useNavigation } from "@react-navigation/native";
import { useQuery } from "@tanstack/react-query";
import { Plus, RefreshCw, Search, X } from "lucide-react-native";
import type { WorkspaceNavigationProp } from "../../app/navigationTypes";
import { useWorkspaceBack } from "../../app/WorkspaceHeader";
import * as WebBrowser from "expo-web-browser";
import { AssistantLinkContext } from "../assistant/AssistantLinkContext";
import { assistantLinkTarget } from "../assistant/assistantLinkTarget";
import { firstPartyFrontendUrls, getFrontendUrl } from "../../lib/env";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { connectLinksApi } from "../../lib/api/connectLinksApi";
import { WorkspaceSelectionSheet } from "../../components/workspace/WorkspaceSelectionField";
import { ServiceIcon } from "../../components/ServiceIcon";
import { SkeletonRows } from "../../components/Skeleton";
import { OfflineBanner } from "../../components/OfflineBanner";
import { SegmentControl } from "../../components/SegmentControl";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { Notice, WorkspacePage } from "../../components/workspace/WorkspaceUI";
import { usePullRefresh } from "../../hooks/usePullRefresh";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { servicesApi } from "../../lib/api/servicesApi";
import { radius, spacing, typeScale } from "../../theme/designTokens";
import { useTheme } from "../../theme/ThemeContext";
import {
  connectionOwner,
  validateBrowserUrl,
} from "../services/serviceContracts";
import {
  connectionAuthLabel,
  deriveConnectorItems,
  matchesPluginQuery,
  type ConnectorCardItem,
} from "./pluginConnectors";
import { PluginSkills } from "./PluginSkills";
import { useRailScrollIndicator } from "../../components/workspace/workspaceFloatingInset";

type Tab = "connectors" | "skills";
const ROOT = ["workspace", "services"] as const;
const errorText = (error: unknown) =>
  error instanceof Error
    ? error.message
    : translateApp("Could not load plugins. Try again.");

export function PluginsScreen({
  agentId,
  initialTab = "connectors",
  connectorId,
}: { agentId?: string; initialTab?: Tab; connectorId?: string } = {}) {
  const railIndicator = useRailScrollIndicator();
  const appLanguage = useAppLanguage().language;
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const navigation = useNavigation<WorkspaceNavigationProp>();
  const focused = useIsFocused();
  const { isConnected } = useNetworkStatus();
  const [foreground, setForeground] = useState(
    AppState.currentState === "active",
  );
  const [tab, setTab] = useState<Tab>(initialTab);
  const [query, setQuery] = useState("");
  const canFetch = focused && foreground && isConnected;
  const currentCanFetch = useRef(canFetch);
  currentCanFetch.current = canFetch;
  const manageId = connectorId;
  const showLink = useContext(AssistantLinkContext);
  const [modelPicker, setModelPicker] = useState(false);
  const [actionError, setActionError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const pending = useRef<AbortController | null>(null);
  useEffect(() => {
    setBusy(false);
    return () => {
      pending.current?.abort();
      pending.current = null;
    };
  }, [canFetch, tab]);

  const connections = useQuery({
    queryKey: [...ROOT, "plugins"],
    queryFn: ({ signal }) => servicesApi.pluginConnections(signal),
    enabled: canFetch,
    retry: false,
  });
  const catalog = useQuery({
    queryKey: [...ROOT, "catalog"],
    queryFn: ({ signal }) => servicesApi.catalog(signal),
    enabled: canFetch,
    staleTime: 60_000,
    retry: false,
  });
  const items = deriveConnectorItems(
    connections.data ?? [],
    catalog.data ?? [],
  );
  const manageItem = items.added.find((item) => item.id === manageId);
  const added = items.added.filter((item) => matchesPluginQuery(item, query));
  const inventoryReady = connections.data !== undefined && !connections.isError;
  const catalogReady = catalog.data !== undefined && !catalog.isError;
  // Browse excludes existing connections, so it needs both reads. Models only needs the catalog.
  const available =
    inventoryReady && catalogReady
      ? items.available.filter((item) => matchesPluginQuery(item, query))
      : [];
  const loadError = connections.error ?? catalog.error;
  // Offline queries remain pending while paused; that is not active loading.
  const loadingConnections = isConnected && connections.isPending;
  const cached = connections.data !== undefined || catalog.data !== undefined;
  const offlineBanner = !isConnected ? (
    <OfflineBanner
      subtitle={
        cached
          ? t("Showing cached plugins. Reconnect to refresh.")
          : t("Reconnect to load your plugins.")
      }
    />
  ) : null;
  // Only the user's own pull or Refresh tap shows a spinner; background
  // refocus and foreground refetches never do.
  const pull = usePullRefresh(() =>
    Promise.all([connections.refetch(), catalog.refetch()]),
  );
  const refreshing = canFetch && pull.refreshing;
  const refresh = () => {
    if (currentCanFetch.current) pull.onRefresh();
  };

  useEffect(() => {
    setTab(initialTab);
  }, [initialTab, agentId]);
  useEffect(() => {
    const subscription = AppState.addEventListener("change", (state) => {
      setForeground(state === "active");
      if (state === "active" && focused && isConnected) {
        void connections.refetch();
        void catalog.refetch();
      }
    });
    return () => subscription.remove();
  }, [focused, isConnected, connections.refetch, catalog.refetch]);
  useEffect(() => {
    navigation.setOptions({
      title: manageItem?.name ?? translateApp("Plugins"),
    });
  }, [navigation, manageItem?.name, appLanguage]);
  useWorkspaceBack({
    active: false,
    defaultRole: manageId ? "back" : "menu",
    label: translateApp("Back to plugins"),
    onBack: navigation.goBack,
  });

  function openConnector(item: ConnectorCardItem) {
    Keyboard.dismiss();
    if (item.added) {
      if (item.manageKeyIds?.length === 1)
        navigation.push("ServiceSetup", { connectionId: item.manageKeyIds[0] });
      else navigation.push("PluginConnections", { connectorId: item.id });
    } else if (item.advancedSetupSlug)
      void openAdvanced(item.advancedSetupSlug);
    else if (item.connectSlug) void connect(item.connectSlug, false);
  }

  async function runAction(
    action: (signal: AbortSignal, current: () => boolean) => Promise<void>,
  ) {
    if (!currentCanFetch.current || pending.current) return;
    const controller = new AbortController();
    const epoch = getAuthEpoch();
    const current = () =>
      !controller.signal.aborted &&
      currentCanFetch.current &&
      epoch === getAuthEpoch();
    pending.current = controller;
    setBusy(true);
    setActionError(undefined);
    try {
      await action(controller.signal, current);
    } catch (error) {
      if (current()) setActionError(errorText(error));
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        setBusy(false);
      }
    }
  }

  function connect(slug: string, personal: boolean) {
    return runAction(async (signal, current) => {
      const link = await connectLinksApi.create(slug, signal, undefined, {
        personal,
      });
      if (!current()) return;
      const target = assistantLinkTarget(
        link.connect_url,
        firstPartyFrontendUrls(),
      );
      if (target?.kind !== "connect" || !showLink?.(target.href))
        throw new Error(t("Could not create connection link"));
    });
  }

  function openAdvanced(slug?: string) {
    return runAction(async (_signal, current) => {
      const url = new URL("/keys", validateBrowserUrl(getFrontendUrl()));
      url.searchParams.set("tab", "services");
      url.searchParams.set("action", "add-service");
      if (slug) url.searchParams.set("slug", slug);
      await WebBrowser.openBrowserAsync(url.href);
      if (current())
        await Promise.all([connections.refetch(), catalog.refetch()]);
    });
  }

  if (manageId)
    return (
      <WorkspacePage
        title={manageItem?.name ?? translateApp("Connections")}
        showHeading={false}
        contentStyle={styles.grouped}
        refreshing={refreshing}
        onRefresh={refresh}
      >
        {offlineBanner}
        {isConnected && loadError && (
          <Notice message={errorText(loadError)} tone="error" />
        )}
        {loadingConnections && !manageItem ? (
          <SkeletonRows
            rows={3}
            title
            accessibilityLabel={t("Loading plugins")}
          />
        ) : manageItem ? (
          <SettingsGroup
            title={manageItem.name}
            footer={translateApp("Choose a connection to manage.")}
          >
            {manageItem.connections.map((connection) => (
              <SettingsRow
                key={connection.id}
                leading={
                  <ServiceIcon
                    iconUrl={
                      connection.icon_url ||
                      connection.catalog_icon_url ||
                      manageItem.iconUrl
                    }
                    slug={
                      connection.catalog_service_slug ??
                      manageItem.iconSlug ??
                      connection.slug
                    }
                    size="md"
                    color={colors.textSecondary}
                  />
                }
                label={connection.label}
                detail={`${connectionOwner(connection)} · ${connectionAuthLabel(connection)}`}
                value={
                  connection.is_active
                    ? sentence(connection.status.replaceAll("_", " "))
                    : translateApp("Disabled")
                }
                accessibilityLabel={translateApp("Manage {{slug}}", {
                  slug: connection.label,
                })}
                onPress={() =>
                  navigation.push("ServiceSetup", {
                    connectionId: connection.id,
                  })
                }
              />
            ))}
          </SettingsGroup>
        ) : (
          <SettingsGroup
            footer={
              !isConnected
                ? t("Reconnect to load these connections.")
                : connections.isError
                  ? t("Your connections could not be loaded.")
                  : translateApp(
                      "These connections are no longer in your list. Refresh Plugins to see the current catalog.",
                    )
            }
          >
            <SettingsRow
              label={translateApp("Refresh plugins")}
              tone="action"
              disabled={!canFetch || refreshing}
              onPress={refresh}
            />
          </SettingsGroup>
        )}
      </WorkspacePage>
    );

  const searching = !!query.trim();
  const modelCard = {
    name: t("Add a model connection"),
    category: t("Models"),
    description: t(
      "Use your own provider account or a custom OpenAI-compatible endpoint.",
    ),
  };
  const showModels =
    !searching ||
    matchesPluginQuery(modelCard, query) ||
    items.models.some((item) => matchesPluginQuery(item, query));
  const sections: {
    key: string;
    title: string;
    data: ConnectorCardItem[];
    empty?: string;
  }[] = [];
  if (added.length || !searching || !inventoryReady)
    sections.push({
      key: "added",
      title: t("Connected"),
      data: added,
      empty:
        !isConnected && !connections.data
          ? t("Reconnect to load your added connectors.")
          : connections.isError
            ? t("Connected services could not be loaded right now.")
            : t(
                "No connected services yet. Connect one below and your assistant can call it through the NyxID proxy.",
              ),
    });
  if (showModels)
    sections.push({ key: "models", title: t("Models"), data: [] });
  if (available.length || !searching || !catalogReady || !inventoryReady) {
    let empty = t("No services available.");
    if (!isConnected && (!catalogReady || !inventoryReady))
      empty = t("Reconnect to load available connectors.");
    else if (catalog.isError)
      empty = t(
        "The available catalog could not be confirmed. Retry loading plugins.",
      );
    else if (!catalogReady) empty = t("Loading service catalog…");
    else if (connections.isError)
      empty = t("Your connections could not be loaded.");
    else if (!inventoryReady) empty = t("Loading connections…");
    sections.push({
      key: "discover",
      title: t("Browse"),
      data: available,
      empty,
    });
  }
  const canPickModel = canFetch && !busy && catalogReady;
  const canAdd = canPickModel && inventoryReady;
  const customModel = "custom:model-endpoint";

  return (
    <WorkspacePage title={t("Plugins")} showHeading={false} scroll={false}>
      <SegmentControl
        segments={[
          { label: translateApp("Connectors") },
          { label: translateApp("Skills") },
        ]}
        activeIndex={tab === "connectors" ? 0 : 1}
        onPress={(index) => {
          Keyboard.dismiss();
          setTab(index === 0 ? "connectors" : "skills");
        }}
        style={styles.tabs}
      />
      {tab === "skills" ? (
        <ScrollView
          key="skills"
          style={styles.body}
          contentContainerStyle={styles.skillContent}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          {...railIndicator}
        >
          <PluginSkills agentId={agentId} />
        </ScrollView>
      ) : (
        <View style={styles.connectorBody}>
          <View style={styles.searchRow}>
            <PluginSearch value={query} onChange={setQuery} />
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={translateApp("Refresh plugins")}
              accessibilityState={{ disabled: !canFetch || refreshing }}
              disabled={!canFetch || refreshing}
              onPress={refresh}
              style={styles.refresh}
            >
              {refreshing ? (
                <ActivityIndicator size="small" color={colors.primary} />
              ) : (
                <RefreshCw color={colors.textSecondary} size={18} />
              )}
            </Pressable>
          </View>
          {actionError && <Notice message={actionError} tone="error" />}
          <SectionList
            style={styles.body}
            contentContainerStyle={styles.listContent}
            accessibilityLabel={translateApp("Connectors")}
            sections={sections}
            keyExtractor={(item) => item.id}
            stickySectionHeadersEnabled={false}
            renderSectionHeader={({ section }) => (
              <Text
                accessibilityRole="header"
                style={[styles.sectionTitle, { color: colors.textMuted }]}
              >
                {section.title}
              </Text>
            )}
            renderSectionFooter={({ section }) => (
              <View style={styles.sectionGap}>
                {section.key === "added" &&
                !section.data.length &&
                loadingConnections ? (
                  <SkeletonRows
                    rows={3}
                    title
                    accessibilityLabel={t("Loading plugins")}
                  />
                ) : section.key === "models" ? (
                  <SettingsGroup>
                    <SettingsRow
                      icon={Plus}
                      label={modelCard.name}
                      detail={modelCard.description}
                      disabled={!canPickModel}
                      onPress={() => {
                        Keyboard.dismiss();
                        setModelPicker(true);
                      }}
                    />
                  </SettingsGroup>
                ) : !section.data.length && section.empty ? (
                  <Text style={[styles.empty, { color: colors.textMuted }]}>
                    {section.empty}
                  </Text>
                ) : null}
              </View>
            )}
            renderItem={({ item, index, section }) => (
              <View
                style={[
                  { backgroundColor: colors.groupedFill },
                  index === 0 && styles.firstRow,
                  index === section.data.length - 1 && styles.lastRow,
                ]}
              >
                <ConnectorRow
                  item={item}
                  disabled={!item.added && !canAdd}
                  onPress={() => openConnector(item)}
                />
                {item.connectOwnSlug && (
                  <SettingsRow
                    label={t("Connect your own")}
                    accessibilityLabel={t("Connect your own {{name}}", {
                      name: item.name,
                    })}
                    tone="action"
                    disabled={!canAdd}
                    onPress={() => void connect(item.connectOwnSlug!, true)}
                  />
                )}
              </View>
            )}
            ItemSeparatorComponent={RowSeparator}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            initialNumToRender={14}
            refreshing={refreshing}
            onRefresh={refresh}
            ListHeaderComponent={
              !isConnected || loadError ? (
                <View style={styles.listHeader}>
                  {offlineBanner}
                  {isConnected && loadError ? (
                    <>
                      <Notice
                        message={translateApp(
                          "Some plugins could not be loaded. {{errorText}}",
                          { errorText: errorText(loadError) },
                        )}
                        tone="error"
                      />
                      <SettingsGroup>
                        <SettingsRow
                          label={translateApp("Retry loading plugins")}
                          tone="action"
                          disabled={!canFetch || refreshing}
                          onPress={refresh}
                        />
                      </SettingsGroup>
                    </>
                  ) : null}
                </View>
              ) : null
            }
            ListEmptyComponent={
              searching && inventoryReady && catalogReady ? (
                <Text style={[styles.empty, { color: colors.textMuted }]}>
                  {t("No plugins match this search.")}
                </Text>
              ) : null
            }
            {...railIndicator}
          />
          {modelPicker && (
            <WorkspaceSelectionSheet
              label={modelCard.name}
              description={t(
                "Use your own provider account or model endpoint.",
              )}
              confirmLabel={t("Continue")}
              value={[]}
              disabled={!canPickModel}
              scopeKey={String(getAuthEpoch())}
              options={[
                ...items.models.map((item) => ({
                  value: item.connectSlug!,
                  label: item.name,
                  leading: (
                    <ServiceIcon
                      slug={item.iconSlug}
                      iconUrl={item.iconUrl}
                      size="md"
                    />
                  ),
                })),
                {
                  value: customModel,
                  label: t("Custom OpenAI-compatible endpoint"),
                  leading: <ServiceIcon slug="custom" size="md" />,
                },
              ]}
              onClose={() => setModelPicker(false)}
              onChange={([value]) => {
                if (value === customModel) void openAdvanced();
                else if (
                  value &&
                  items.models.some((item) => item.connectSlug === value)
                )
                  void connect(value, true);
              }}
            />
          )}
        </View>
      )}
    </WorkspacePage>
  );
}

export function AgentSkillsScreen({ agentId }: { agentId: string }) {
  useAppLanguage();
  return (
    <WorkspacePage
      title={translateApp("Agent skills")}
      showHeading={false}
      contentStyle={styles.grouped}
    >
      <PluginSkills agentId={agentId} />
    </WorkspacePage>
  );
}

function PluginSearch({
  value,
  onChange,
}: {
  value: string;
  onChange: (value: string) => void;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <View style={[styles.search, { backgroundColor: colors.segmentTrack }]}>
      <Search size={17} color={colors.textMuted} accessible={false} />
      <TextInput
        accessibilityLabel={translateApp("Search connectors")}
        value={value}
        onChangeText={onChange}
        placeholder={translateApp("Search connectors")}
        placeholderTextColor={colors.textMuted}
        selectionColor={colors.primary}
        autoCapitalize="none"
        autoCorrect={false}
        returnKeyType="search"
        onSubmitEditing={Keyboard.dismiss}
        style={[styles.input, { color: colors.textPrimary }]}
      />
      {value.length > 0 && (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={translateApp("Clear connector search")}
          onPress={() => onChange("")}
          hitSlop={8}
          style={styles.clearSearch}
        >
          <X size={16} color={colors.textMuted} />
        </Pressable>
      )}
    </View>
  );
}

const sentence = (value: string) =>
  value.charAt(0).toUpperCase() + value.slice(1);

// Discover rows tag how the service authenticates, beside its name.
const authLabel = (meta: string) =>
  meta === "ssh"
    ? "SSH"
    : meta === "oauth"
      ? "OAuth"
      : meta === "api key"
        ? translateApp("API key")
        : sentence(meta);

function ConnectorRow({
  item,
  disabled,
  onPress,
}: {
  item: ConnectorCardItem;
  disabled: boolean;
  onPress: () => void;
}) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const badge = item.added ? item.status : authLabel(item.meta);
  const action = item.added
    ? t("Manage")
    : item.advancedSetupSlug
      ? t("Advanced setup")
      : t("Connect");
  return (
    <SettingsRow
      leading={
        <ServiceIcon
          iconUrl={item.iconUrl}
          slug={item.iconSlug ?? "custom"}
          size="md"
          color={colors.textSecondary}
        />
      }
      label={item.name}
      detail={item.added ? item.summary : item.description}
      detailLines={2}
      badge={badge}
      badgeTone={
        item.statusTone === "error"
          ? "danger"
          : item.statusTone === "warning"
            ? "warning"
            : "default"
      }
      accessibilityLabel={`${action} ${item.name}, ${[badge, item.connectionCountLabel].filter(Boolean).join(" · ")}`}
      accessibilityHint={item.description}
      disabled={disabled}
      onPress={onPress}
    />
  );
}

function RowSeparator() {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <View style={{ backgroundColor: colors.groupedFill }}>
      <View
        style={[styles.separator, { backgroundColor: colors.borderSoft }]}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  grouped: {
    paddingHorizontal: spacing.xxl,
    paddingTop: spacing.sm,
    paddingBottom: spacing.huge * 2,
    gap: spacing.huge,
  },
  body: { flex: 1 },
  skillContent: { paddingBottom: spacing.huge },
  connectorBody: { flex: 1, minHeight: 0, gap: spacing.lg },
  searchRow: { flexDirection: "row", alignItems: "center", gap: spacing.sm },
  search: {
    flex: 1,
    flexDirection: "row",
    alignItems: "center",
    minHeight: 40,
    borderRadius: radius.md + 2,
    paddingLeft: spacing.md,
    gap: spacing.sm - 2,
  },
  input: {
    flex: 1,
    minWidth: 0,
    minHeight: 40,
    paddingVertical: spacing.sm,
    paddingRight: spacing.sm,
    ...typeScale.label,
  },
  tabs: { marginBottom: 0 },
  listContent: { paddingBottom: spacing.huge, flexGrow: 1 },
  firstRow: {
    borderTopLeftRadius: radius.lg,
    borderTopRightRadius: radius.lg,
    overflow: "hidden",
  },
  lastRow: {
    borderBottomLeftRadius: radius.lg,
    borderBottomRightRadius: radius.lg,
    overflow: "hidden",
  },
  // Past the 30pt icon slot, as SettingsGroup insets its own separators.
  separator: {
    height: StyleSheet.hairlineWidth,
    marginLeft: spacing.xxl + 30 + spacing.lg,
  },
  listHeader: { gap: spacing.lg, paddingBottom: spacing.lg },
  sectionTitle: {
    ...typeScale.groupLabel,
    paddingHorizontal: spacing.xxl,
    paddingBottom: spacing.sm,
  },
  sectionGap: { paddingBottom: spacing.huge },
  empty: {
    ...typeScale.small,
    paddingHorizontal: spacing.xxl,
  },
  clearSearch: {
    minWidth: 44,
    minHeight: 44,
    alignItems: "center",
    justifyContent: "center",
  },
  refresh: {
    minWidth: 44,
    minHeight: 44,
    alignItems: "center",
    justifyContent: "center",
  },
});
