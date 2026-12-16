import { localizedToast } from "../../i18n/localizedToast";
import { translateApp } from "../../i18n/appTranslation";
import { LANGUAGES } from "../../i18n/language";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  Alert,
  Image,
  Linking,
  StyleSheet,
  View,
  useWindowDimensions,
  type TextProps,
} from "react-native";
import * as WebBrowser from "expo-web-browser";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AudioLines,
  Bell,
  CalendarClock,
  FileText,
  Lock,
  Mail,
  Palette,
  Languages,
  PanelRight,
  ScrollText,
  ShieldCheck,
  SlidersHorizontal,
  Wallet,
  Watch,
} from "lucide-react-native";
import type { WorkspaceScreenProps } from "../../app/navigationTypes";
import { DynamicTypeText as Text } from "../../components/DynamicTypeText";
import { OfflineBanner } from "../../components/OfflineBanner";
import {
  ToastOverlay,
  type ToastKind,
  type ToastState,
} from "../../components/ToastOverlay";
import {
  SettingsGroup,
  SettingsPage,
  SettingsRow,
  useSettingsStacked,
} from "../../components/settings/SettingsList";
import { useAuthSession } from "../auth/AuthSessionContext";
import { capture } from "../../lib/telemetry";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { mobileApi } from "../../lib/api/mobileApi";
import { assistantVoiceFeatures } from "../../lib/api/assistantVoiceApi";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { getFrontendUrl } from "../../lib/env";
import { nativeWatchLink } from "../../lib/watch/watchLink";
import { AccountDeletionSheet } from "./AccountDeletionSheet";
import { managementWebUrl } from "./accountWebHandoff";
import { useAccountSecurityRefresh } from "./useAccountSecurityRefresh";
import { WorkspaceRailWindowContext } from "../../components/workspace/WorkspaceLayoutContext";
import { isApiError } from "../../lib/api/ApiError";
import { useTheme } from "../../theme/ThemeContext";
import type { ThemeColors } from "../../theme/mobileTheme";
import { fonts, radius, spacing, typeScale } from "../../theme/designTokens";

type Props = WorkspaceScreenProps<"AccountSettings">;

/** Deep links name a Settings area; each one lives on its own sub-page. */
const SECTION_PAGES = {
  notifications: "NotificationSettings",
  display: "DisplaySettings",
  privacy: "PrivacySettings",
} as const;

export function AccountSettingsTitle({
  children,
  tintColor,
  allowFontScaling,
  onLayout,
}: Pick<TextProps, "allowFontScaling" | "onLayout"> & {
  children: string;
  tintColor?: string;
}) {
  useAppLanguage();
  return (
    <Text
      role="heading"
      aria-level={1}
      numberOfLines={1}
      allowFontScaling={allowFontScaling}
      onLayout={onLayout}
      style={{ color: tintColor, fontFamily: fonts.displaySemi, fontSize: 18 }}
    >
      {children}
    </Text>
  );
}

/** Published support contact (App Review guideline 1.2), as on the legal pages. */
const SUPPORT_EMAIL = "contact@chrono-ai.fun";

function resolveDeleteAccountError(error: unknown): {
  message: string;
  shouldForceSignOut: boolean;
} {
  // Use errorKey for reliable matching when available (machine-readable, stable)
  if (isApiError(error)) {
    const key = error.errorKey;
    if (
      key === "unauthorized" ||
      key === "authentication_failed" ||
      key === "token_expired"
    ) {
      return {
        message: translateApp("Session expired. Please sign in again."),
        shouldForceSignOut: true,
      };
    }
    if (key === "not_found" || error.statusCode === 404) {
      return {
        message: translateApp("Account not found or already deleted."),
        shouldForceSignOut: true,
      };
    }
  }

  const raw = error instanceof Error ? error.message : "";
  const lower = raw.toLowerCase();

  if (
    lower.includes("auth_session_missing") ||
    lower.includes("request_failed_401")
  ) {
    return {
      message: translateApp("Session expired. Please sign in again."),
      shouldForceSignOut: true,
    };
  }

  if (
    lower.includes("network request failed") ||
    lower.includes("failed to fetch")
  ) {
    return {
      message: translateApp("Network error. Check API server and try again."),
      shouldForceSignOut: false,
    };
  }

  const fallback =
    __DEV__ && raw ? raw : translateApp("Failed to delete account. Please try again.");
  return { message: fallback, shouldForceSignOut: false };
}

function getInitials(name?: string | null, email?: string): string {
  const trimmedName = name?.trim();
  if (trimmedName) {
    return trimmedName
      .split(" ")
      .map((w) => w[0])
      .join("")
      .toUpperCase()
      .slice(0, 2);
  }
  return (email?.[0] ?? "?").toUpperCase();
}

function getIdentityName(
  name?: string | null,
  provider?: string | null,
): string {
  const trimmedName = name?.trim();
  if (trimmedName) return trimmedName;
  if (provider === "apple") return translateApp("Apple account");
  return translateApp("User");
}

function formatSignInMethod(provider?: string | null): string {
  if (!provider) return translateApp("Email/Password");
  switch (provider.toLowerCase()) {
    case "google":
      return "Google";
    case "github":
      return "GitHub";
    case "apple":
      return "Apple";
    default:
      return provider.charAt(0).toUpperCase() + provider.slice(1);
  }
}

/**
 * Settings root: a menu of grouped rows (icon, label, chevron). Each row opens a
 * sub-page that holds the actual controls; only Sign Out and Delete Account act here.
 */
export function AccountSettingsScreen({ navigation, route }: Props) {
  useAppLanguage();
  const { language, t } = useAppLanguage();
  // Quick access customises the Duo's rail: offered where the rail exists.
  const railWindow = useContext(WorkspaceRailWindowContext);
  const section = route?.params?.section;
  useEffect(() => {
    if (section) navigation.push(SECTION_PAGES[section]);
  }, [navigation, section]);
  const { colors } = useTheme();
  const [identityWidth, setIdentityWidth] = useState<number>();
  const stacked = useSettingsStacked(identityWidth);
  const { fontScale } = useWindowDimensions();
  const styles = useMemo(
    () => createStyles(colors, stacked, fontScale),
    [colors, stacked, fontScale],
  );
  const signingOutRef = useRef(false);
  const [signingOut, setSigningOut] = useState(false);
  const [signOutFailed, setSignOutFailed] = useState(false);
  const [toast, setToast] = useState<ToastState | null>(null);
  // Only iOS builds that include the watch app can set it up.
  const watchSupported = useMemo(() => nativeWatchLink() !== null, []);
  const queryClient = useQueryClient();
  const { signOut } = useAuthSession();
  const { isConnected, recheckConnection } = useNetworkStatus();
  const studioPending = useRef(false);
  const [openingStudio, setOpeningStudio] = useState(false);
  const current = useAccountSecurityRefresh(refreshAfterStudio);

  const { data: profile, refetch: refetchProfile } = useQuery({
    queryKey: ["account", "profile"],
    queryFn: () => mobileApi.getAccountProfile(),
  });
  // Same key as the chat's voice gate, so Settings and chat agree.
  const voiceFeatures = useQuery({
    queryKey: ["workspace", "voice-features", getAuthEpoch()],
    queryFn: ({ signal }) => assistantVoiceFeatures(signal),
    enabled: isConnected,
    retry: false,
    staleTime: 30000,
  });
  const voiceEnabled = !!voiceFeatures.data?.includes("assistant:voice");

  const showToast = (message: () => string, kind: ToastKind) =>
    setToast(localizedToast(() => ({ message: message(), kind })));

  function refreshAfterStudio() {
    if (!studioPending.current) return;
    studioPending.current = false;
    const epoch = getAuthEpoch();
    void queryClient.invalidateQueries({
      queryKey: ["account", "organizations"],
    });
    void queryClient.invalidateQueries({
      queryKey: ["workspace", "machines", epoch],
    });
  }

  async function openStudio() {
    if (!current() || !isConnected || studioPending.current) return;
    setOpeningStudio(true);
    studioPending.current = true;
    try {
      const result = await WebBrowser.openBrowserAsync(
        managementWebUrl(getFrontendUrl(), "/dashboard"),
      );
      if (result.type !== "opened" && current()) refreshAfterStudio();
    } catch {
      studioPending.current = false;
      if (current())
        showToast(() => translateApp("Could not open Studio."), "error");
    } finally {
      setOpeningStudio(false);
    }
  }

  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(null), 2400);
    return () => clearTimeout(timer);
  }, [toast]);

  const deleteAccountMutation = useMutation({
    mutationFn: () => mobileApi.deleteAccount(),
    onSuccess: async (result) => {
      showToast(
        () => (result.status === "complete"
          ? translateApp("Account erasure complete. You have been signed out.")
          : translateApp(
              "Account deletion accepted. Cleanup continues until verified. You have been signed out.",
            )),
        "success",
      );
      try {
        await signOut();
      } catch {}
      queryClient.clear();
    },
    onError: (error) => {
      const resolved = resolveDeleteAccountError(error);
      showToast(() => (resolveDeleteAccountError(error).message), "error");
      if (resolved.shouldForceSignOut) {
        void signOut()
          .then(() => queryClient.clear())
          .catch(() => {});
      }
    },
  });

  const runSignOut = async () => {
    if (signingOutRef.current) return;
    signingOutRef.current = true;
    setSigningOut(true);
    setSignOutFailed(false);
    setToast(null);
    try {
      await signOut();
      queryClient.clear();
      showToast(() => translateApp("You are signed out."), "info");
    } catch {
      setSignOutFailed(true);
      showToast(() => translateApp("Couldn't sign out on this device. Please try again."), "error");
    } finally {
      signingOutRef.current = false;
      setSigningOut(false);
    }
  };
  const handleSignOut = () => {
    if (signingOutRef.current) return;
    Alert.alert(
      translateApp("Sign Out"),
      translateApp("Do you want to sign out from this account?"), [
      { text: translateApp("Cancel"), style: "cancel" },
      { text: translateApp("Sign Out"), style: "destructive", onPress: () => { void runSignOut(); } },
    ]);
  };

  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const handleDeleteAccount = () => {
    // Opening the confirmation sheet counts as opening the
    // delete_account_confirm dialog. Cancelling ends it on step 1 without an
    // abandonment event; the confirm path emits destructive_confirmed.
    capture({
      name: "ui.mobile_dialog_opened",
      props: {
        dialog_id: "delete_account_confirm",
        entry_point: "account_settings",
      },
    });
    setConfirmingDelete(true);
  };
  const confirmDeleteAccount = () => {
    setConfirmingDelete(false);
    capture({
      name: "ui.mobile_destructive_confirmed",
      props: { domain: "account", action: "delete_account" },
    });
    setToast(null);
    deleteAccountMutation.mutate();
  };

  const initials = getInitials(profile?.display_name, profile?.email);
  const identityName = getIdentityName(
    profile?.display_name,
    profile?.social_provider,
  );
  const isOffline = !isConnected;
  const deleting = deleteAccountMutation.isPending;

  return (
    <>
      <SettingsPage>
        {isOffline && (
          <OfflineBanner
            subtitle={translateApp("Some features unavailable")}
            onRetry={async () => {
              const online = await recheckConnection();
              if (online) void refetchProfile();
              else
                showToast(
                  () => (translateApp("Still offline — will retry when connected")), "error");
            }}
          />
        )}

        <SettingsGroup inset={false}>
          <View
            style={styles.identity}
            onLayout={({ nativeEvent: { layout } }) => {
              if (layout.width > 0) setIdentityWidth(layout.width);
            }}
          >
            <View style={styles.avatarCircle}>
              {profile?.avatar_url ? (
                <Image
                  source={{ uri: profile.avatar_url }}
                  style={styles.avatarImage}
                />
              ) : (
                <Text style={styles.avatarText}>{initials}</Text>
              )}
            </View>
            <View style={styles.identityInfo}>
              <Text style={styles.identityName}>{identityName}</Text>
              <Text style={styles.identityEmail}>
                {profile?.email ?? "..."}
              </Text>
              {profile ? (
                <Text style={styles.identityMethod}>
                  {t("Signs in with {{method}}", {
                    method: formatSignInMethod(profile.social_provider),
                  })}
                </Text>
              ) : null}
            </View>
            <View
              style={[
                styles.statusBadge,
                isOffline && styles.statusBadgeOffline,
              ]}
            >
              <Text
                style={[
                  styles.statusBadgeText,
                  isOffline && styles.statusBadgeTextOffline,
                ]}
              >
                {isOffline ? t("Offline") : t("Active")}
              </Text>
            </View>
          </View>
        </SettingsGroup>

        <SettingsGroup title={t("Account")}>
          <SettingsRow
            icon={ShieldCheck}
            label={t("Account & security")}
            onPress={() => navigation.push("AccountSecurity")}
          />
          <SettingsRow
            icon={Wallet}
            label={t("Usage & credits")}
            onPress={() => navigation.push("UsageCredits")}
          />
          <SettingsRow
            icon={SlidersHorizontal}
            label={t("Open Studio")}
            value={t("Website")}
            accessibilityRole="link"
            disabled={isOffline || openingStudio}
            onPress={() => void openStudio()}
          />
        </SettingsGroup>

        <SettingsGroup title={t("Preferences")}>
          {profile?.capabilities?.enabled_features?.includes("assistant:nyxagent-engine") && (
            <SettingsRow
              icon={SlidersHorizontal}
              label={t("NyxBot limits")}
              onPress={() => navigation.push("NyxbotLimits")}
            />
          )}
          <SettingsRow
            icon={Bell}
            label={t("Notifications")}
            onPress={() => navigation.push("NotificationSettings")}
          />
          {profile?.capabilities?.enabled_features?.includes("assistant:nyxagent-engine") && (
            <SettingsRow
              icon={CalendarClock}
              label={t("Automation preferences")}
              onPress={() => navigation.push("AutomationPreferences")}
            />
          )}
          <SettingsRow
            icon={Palette}
            label={t("Display")}
            onPress={() => navigation.push("DisplaySettings")}
          />
          <SettingsRow
            icon={Languages}
            label={t("Language")}
            value={LANGUAGES.find(({ code }) => code === language)?.label}
            onPress={() => navigation.push("LanguageSettings")}
          />
          {/* The Duo only: the rail beside the status column (synced list). */}
          {railWindow ? (
            <SettingsRow
              icon={PanelRight}
              label={t("Quick access")}
              onPress={() => navigation.push("QuickAccessSettings")}
            />
          ) : null}
          {/* Dictation is available to everyone; live voice only with its flag. */}
          <SettingsRow
            icon={AudioLines}
            label={voiceEnabled ? t("Voice") : t("Dictation")}
            onPress={() =>
              navigation.push("VoiceSettings", { voice: voiceEnabled })
            }
          />
          {watchSupported ? (
            <SettingsRow
              icon={Watch}
              label={t("Apple Watch")}
              onPress={() => navigation.push("AppleWatchSettings")}
            />
          ) : null}
          <SettingsRow
            icon={Lock}
            label={t("Privacy")}
            onPress={() => navigation.push("PrivacySettings")}
          />
        </SettingsGroup>

        <SettingsGroup title={t("Support")}>
          <SettingsRow
            icon={ScrollText}
            label={t("Terms of Service")}
            onPress={() => {
              capture({
                name: "ui.mobile_legal_page_opened",
                props: { page: "terms" },
              });
              navigation.push("TermsOfService");
            }}
          />
          <SettingsRow
            icon={FileText}
            label={t("Privacy Policy")}
            onPress={() => {
              capture({
                name: "ui.mobile_legal_page_opened",
                props: { page: "privacy" },
              });
              navigation.push("PrivacyPolicy");
            }}
          />
          <SettingsRow
            icon={ScrollText}
            label={t("Open-source notices")}
            onPress={() => navigation.push("OpenSourceNotices")}
          />
          <SettingsRow
            icon={Mail}
            label={t("Contact support")}
            value={SUPPORT_EMAIL}
            accessibilityRole="link"
            accessibilityHint={translateApp("Email {{email}}", {
              email: SUPPORT_EMAIL,
            })}
            onPress={() => {
              const subject = encodeURIComponent(translateApp("NyxID app support"));
              Linking.openURL(
                `mailto:${SUPPORT_EMAIL}?subject=${subject}`,
              ).catch(() =>
                Alert.alert(
                  translateApp("Contact support"),
                  translateApp("Email us at {{email}}.", {
                    email: SUPPORT_EMAIL,
                  }),
                ),
              );
            }}
          />
        </SettingsGroup>

        <SettingsGroup footer={signOutFailed ? t("Couldn't sign out on this device. Please try again.") : undefined}>
          <SettingsRow
            centered
            label={signingOut ? t("Signing out...") : t("Sign Out")}
            disabled={deleting || signingOut}
            onPress={handleSignOut}
          />
        </SettingsGroup>

        <SettingsGroup
          footer={t(
            "Permanently deletes your account and personal data. Necessary security and financial records are retained. This cannot be undone.",
          )}
        >
          <SettingsRow
            centered
            destructive
            label={deleting ? t("Deleting...") : t("Delete Account")}
            disabled={deleting || signingOut || isOffline}
            onPress={handleDeleteAccount}
          />
        </SettingsGroup>
      </SettingsPage>
      <AccountDeletionSheet
        visible={confirmingDelete}
        onCancel={() => setConfirmingDelete(false)}
        onConfirm={confirmDeleteAccount}
      />
      <ToastOverlay toast={toast} />
    </>
  );
}

const createStyles = (
  c: ThemeColors,
  stacked: boolean,
  fontScale: number,
  avatarSize = Math.ceil(44 * Math.max(1, fontScale)),
) =>
  StyleSheet.create({
    identity: {
      flexDirection: stacked ? "column" : "row",
      alignItems: stacked ? "flex-start" : "center",
      gap: spacing.lg,
      padding: spacing.xxl,
    },
    avatarCircle: {
      width: avatarSize,
      height: avatarSize,
      borderRadius: radius.full,
      backgroundColor: c.primary,
      alignItems: "center",
      justifyContent: "center",
    },
    avatarImage: {
      width: avatarSize,
      height: avatarSize,
      borderRadius: radius.full,
    },
    avatarText: {
      ...typeScale.h2,
      color: c.onPrimary,
    },
    identityInfo: {
      flex: stacked ? undefined : 1,
      width: stacked ? "100%" : undefined,
      minWidth: 0,
    },
    identityName: {
      ...typeScale.h2,
      color: c.textPrimary,
    },
    identityEmail: {
      ...typeScale.caption,
      color: c.textMuted,
      marginTop: 1,
    },
    // DESIGN.md §Badges: rounded-md (6px), px-2 py-0.5, text-[10px] font-medium.
    // Theme-aware via `successTone` / `dangerTone` so light + dark both render correctly.
    statusBadge: {
      maxWidth: "100%",
      flexShrink: 0,
      paddingHorizontal: spacing.sm,
      paddingVertical: 2,
      borderRadius: radius.sm,
      backgroundColor: c.successTone.bg,
      borderWidth: 1,
      borderColor: c.successTone.border,
    },
    statusBadgeOffline: {
      backgroundColor: c.dangerTone.bg,
      borderColor: c.dangerTone.border,
    },
    statusBadgeText: {
      ...typeScale.badge,
      color: c.successTone.text,
    },
    statusBadgeTextOffline: {
      color: c.dangerTone.text,
    },
    identityMethod: {
      ...typeScale.small,
      color: c.textMuted,
      marginTop: 1,
    },
  });
