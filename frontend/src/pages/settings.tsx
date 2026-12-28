import { SegmentedControl, SegmentedControlList, SegmentedControlTrigger } from "@/components/ui/segmented-control";
import { useSectionSearchParam } from "@/hooks/use-section-search-param";
import { ACCOUNT_FIELD_LABELS } from "@/lib/account-settings-sections";
import { ResendVerification } from "@/components/auth/resend-verification";
import { SectionPages } from "@/components/ui/section-pages";
import { SectionWorkspace } from "@/components/ui/section-workspace";
import { useSectionLayout } from "@/hooks/use-section-layout";
import { accountSettingsSearchEntries } from "@/lib/settings-search";
import { ACCOUNT_SETTINGS_SECTIONS, ACCOUNT_SETTINGS_TITLES, accountSettingsPageTitle, accountSettingsSections, type AccountSettingsSection } from "@/lib/account-settings-sections";
import { useThemeStore } from "@/stores/theme-store";
import { UserRound, ShieldCheck, Monitor, Bell, Plug, Palette, LockKeyhole } from "lucide-react";
import { useUpdateDisplayName } from "@/hooks/use-update-display-name";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { Label } from "@/components/ui/label";
import { withErasurePreparation } from "@/lib/erasure-preparation";
import { OwnedOnboardingBindings } from "@/pages/platform-onboarding";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { PageHeader } from "@/components/shared/page-header";
import { lazy, Suspense, useEffect, useState } from "react";
import { Link, useNavigate, useRouterState } from "@tanstack/react-router";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/auth-store";
import { useConsentStore } from "@/stores/consent-store";
import { useUser, useLogout, useMfaDisable, useRevokeSession } from "@/hooks/use-auth";
import { api, apiFetch, apiClient, ApiError } from "@/lib/api-client";
import { validateAccountExport } from "@/lib/account-export";
import { ACCOUNT_DELETION_POLICY_VERSION } from "@/lib/account-deletion-policy";
import { useWorkspaceDeletion } from "@/components/shared/workspace-account-deletion";
import { AccountDeletionDisclosure } from "@/components/shared/account-deletion-disclosure";
import { disableTelemetry, isDntActive } from "@/lib/telemetry";
import {
  readAnalyticsConsent,
  saveAnalyticsConsent,
  saveWebPageviewConsent,
  webPageviewDisclosure,
} from "@/lib/analytics-consent";
import type { User, Session } from "@/types/api";
import { zodResolver } from "@hookform/resolvers/zod";
import {
  changePasswordSchema,
  type ChangePasswordFormData,
} from "@/schemas/auth";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormLabel,
} from "@/components/ui/form";
import { copyToClipboard, formatDate } from "@/lib/utils";
import { openExternal } from "@/lib/navigation";

import { usePublicConfig } from "@/hooks/use-public-config";
import { MfaSetupDialog } from "@/components/auth/mfa-setup-dialog";
import { ApprovedSignInPolicy } from "@/components/settings/approved-sign-in-policy";
import { DisplaySettings } from "@/components/settings/display-settings";
import { LanguageSettings } from "@/components/settings/language-settings";
import {
  GroupedList,
  GroupedDisclosure,
  GroupedRow,
  GroupedInput as Input,
} from "@/components/ui/grouped-list";
import {
  GroupedField as FormItem,
  GroupedMessage as FormMessage,
} from "@/components/ui/grouped-fields";
import {
  GroupedFormActions,
  GroupedFormBar,
  GroupedFormScope,
} from "@/components/ui/grouped-form";
import {
  GroupedPage,
  GroupedDialog as Dialog,
  GroupedDialogContent as DialogContent,
  GroupedDialogCancel,
  GroupedDecisionDraft,
} from "@/components/ui/grouped-dialog";
import { FormViewport } from "@/components/ui/form-viewport";
import { CompactChrome, CompactScroll } from "@/components/ui/compact-title";
import { describeChanges } from "@/lib/grouped-form-changes";
import {
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  Eye,
  EyeOff,
  Pencil,
  Trash2,
  ExternalLink,
  Copy,
  Check,
} from "lucide-react";
import { toast } from "sonner";
import {
  getDeviceIcon,
  humanizeUserAgent,
  humanizeIpAddress,
  buildCursorDeeplink,
  buildClaudeCodeCommand,
  buildCursorConfig,
  buildClaudeCodeConfig,
  buildCodexCommand,
  buildCodexConfig,
} from "./settings.helpers";

const NotificationSettings = lazy(() =>
  import("./notification-settings").then((module) => ({ default: module.NotificationSettings })),
);

interface DeleteAccountResponse {
  readonly status: string;
  readonly accepted_at: string;
  readonly completed_at: string | null;
}

export function SettingsPage({
  presentation = "page",
}: { readonly presentation?: "page" | "panel" } = {}) {
  useUiTranslation();
  const content = <SettingsContent presentation={presentation} />;
  return presentation === "page" ? (
    <GroupedPage>{content}</GroupedPage>
  ) : (
    content
  );
}

function SettingsContent({
  presentation,
}: {
  readonly presentation: "page" | "panel";
}) {
  useUiTranslation();
  const searchParams = useRouterState({
    select: (s) => s.location.search as Record<string, unknown>,
  });
  const navigate = useNavigate();
  const account = useAccountPanel();
  const { value: raw, settled } = useSectionSearchParam(presentation === "panel" ? "panelTab" : "tab");
  const selected = accountSettingsSections.normalize(raw);
  const user = useUser();
  const mode = useThemeStore(state => state.mode);
  const [setLayoutContainer, wideLayout] = useSectionLayout();
  const wide = wideLayout === true;
  const sessions = useQuery({ queryKey: ["sessions"], queryFn: () => api.get<readonly Session[]>("/sessions"), enabled: wideLayout === false });
  const [revealRequest, setRevealRequest] = useState<{ setting?: string }>();
  const availability = {};
  const canonical = accountSettingsSections.available(selected, availability);
  const current = canonical ?? (wide ? "profile" : undefined);
  function go(section?: AccountSettingsSection, ifUnchanged = false) {
    if (presentation === "panel") void account.update({ panelTab: section }, "replace", { force: true, ifUnchanged });
    else void navigate({ to: "/settings", search: { ...searchParams, tab: section }, replace: true });
  }
  useEffect(() => {
    if (settled && raw !== canonical) go(canonical, true);
  });
  const icons = { profile: UserRound, security: ShieldCheck, sessions: Monitor, notifications: Bell, mcp: Plug, display: Palette, privacy: LockKeyhole };
  function disclosures(parent?: AccountSettingsSection, roots?: readonly AccountSettingsSection[]) {
    const sections = roots ?? ACCOUNT_SETTINGS_SECTIONS;
    return <GroupedList>{sections.filter(section => accountSettingsSections.parent(section) === parent && (!roots || roots.includes(section)) && availability[section as keyof typeof availability] !== false).map(section => {
      const Icon = icons[section.split("/")[0] as keyof typeof icons];
      const summary = section === "display" ? translateUi(mode === "system" ? "System" : mode === "light" ? "Light" : "Dark")
        : section === "security" && user.isSuccess && !user.error ? translateUi(user.data.mfa_enabled ? "MFA on" : "MFA off")
        : section === "profile" && user.isSuccess && !user.error ? user.data.display_name || user.data.email
        : section === "sessions" && sessions.isSuccess && !sessions.error ? String(sessions.data.length) : undefined;
      return <GroupedDisclosure key={section} leading={parent ? undefined : <Icon aria-hidden />} accessory={summary ? <span className="text-13 text-text-tertiary">{summary}</span> : undefined} data-drawer-page-trigger={section} onClick={() => go(section)}>{translateUi(section === "display" ? "Display" : ACCOUNT_SETTINGS_TITLES[section])}</GroupedDisclosure>;
    })}</GroupedList>;
  }
  function page(section: AccountSettingsSection) {
    if (section === "profile") return <><ProfileTab /><LanguageSettings /></>;
    if (section === "sessions") return <SessionsTab />;
    if (section === "notifications") return <Suspense fallback={<Skeleton className="h-48 w-full" />}><NotificationSettings /></Suspense>;
    if (section === "privacy") return <PrivacyTab />;
    if (section === "security") return <><SecurityTab section={section} /><OwnedOnboardingBindings />{disclosures(section)}</>;
    if (section === "security/delete") return <SecurityTab section={section} />;
    if (section === "mcp") return <McpTab reveal={revealRequest} />;
    return <DisplayViews section={current?.startsWith("display/") ? current : "display"} navigate={go} />;
  }
  return <GroupedFormScope viewport>
    <section aria-label={translateUi("Account settings")} data-page-viewport={presentation === "page" ? "" : undefined} className="flex min-h-0 flex-1 flex-col data-page-viewport:h-full">
      {presentation === "page" && <PageHeader className="shrink-0" title={translateUi("Account Settings")} description={translateUi("Manage your account settings and preferences.")} />}
      {presentation === "panel" && !current && <CompactChrome className="shrink-0 pr-6"><h2 className="type-card-title">{translateUi("Account Settings")}</h2></CompactChrome>}
      <FormViewport className={`flex flex-1 flex-col ${presentation === "page" ? "min-h-120" : "min-h-0"}`}>
        <div ref={setLayoutContainer} className="relative flex min-h-0 flex-1 flex-col">
          <SectionWorkspace wide={wide} selected={current} title={translateUi("Account Settings")} searchLabel={translateUi("Search settings")}
            groups={[["profile", "security", "sessions", "notifications", "privacy"], ["display", "mcp"]].map(group => group.map(value => {
              const section = value as keyof typeof icons;
              const Icon = icons[section];
              return { section, label: translateUi(accountSettingsPageTitle(section)), icon: <Icon aria-hidden className="size-[1.125em] shrink-0 text-text-tertiary" /> };
            }))}
            searchItems={accountSettingsSearchEntries(user.data?.has_password === true).map(entry => ({ ...entry, target: () => accountSettingTarget(entry.label, entry.section) }))}
            navigate={(section, setting) => { setRevealRequest({ setting }); go(section); }}>
            <CompactScroll active={!current} hidden={Boolean(current)} style={current ? { display: "none" } : undefined} className="assistant-scrollbar flex-1 space-y-6 pb-6">
              {disclosures(undefined, ["profile", "security", "sessions", "notifications", "privacy"])}
              {disclosures(undefined, ["display", "mcp"])}
            </CompactScroll>
            <SectionPages sections={ACCOUNT_SETTINGS_SECTIONS.filter(section => !section.startsWith("display/"))} titles={{ ...ACCOUNT_SETTINGS_TITLES, display: accountSettingsPageTitle("display") }} selected={current?.startsWith("display/") ? "display" : current} rootTitle="Account Settings" available={availability} navigate={go} render={page} showRootBack={!wide} />
          </SectionWorkspace>
        </div>
      </FormViewport>
      <div className={wide ? "pl-56" : undefined}><GroupedFormBar viewport /></div>
    </section>
  </GroupedFormScope>;
}

/** Resolve actual rendered labels, including non-input rows and native labelled controls. */
function accountSettingTarget(label: string, section: AccountSettingsSection) {
  const page = document.querySelector<HTMLElement>(`[data-section-pane] [data-grouped-section="${section.split("/")[0] === "display" ? "display" : section}"]:not([hidden])`);
  if (!page) return null;
  const candidates = [...page.querySelectorAll<HTMLElement>("label,[aria-label],h3,p,button,span")]
    .filter(element => !element.closest("[hidden],[inert]") && (element.getAttribute("aria-label") === label || element.textContent?.trim() === label));
  const target = candidates.find(element => element.tagName === "LABEL") ?? candidates[0];
  if (!target) return [accountSettingsPageTitle(section), ACCOUNT_SETTINGS_TITLES[section]].map(value => translateUi(value)).includes(label) ? page.querySelector<HTMLElement>("h2") : null;
  const control = target instanceof HTMLLabelElement ? target.control : null;
  return control instanceof HTMLElement && !control.matches(":disabled") ? control : target;
}

function DisplayViews({ section, navigate }: { readonly section: AccountSettingsSection; readonly navigate: (section: AccountSettingsSection) => void }) {
  const views = ["display", "display/layout", "display/colors"] as const;
  const [visited, setVisited] = useState(() => new Set([section]));
  if (!visited.has(section)) setVisited(new Set([...visited, section]));
  return <>
    <SegmentedControl value={section} onValueChange={value => navigate(value as AccountSettingsSection)}>
      <SegmentedControlList aria-label={translateUi("Display")}>
        {views.map(value => <SegmentedControlTrigger key={value} value={value}>{translateUi(ACCOUNT_SETTINGS_TITLES[value])}</SegmentedControlTrigger>)}
      </SegmentedControlList>
    </SegmentedControl>
    {views.filter(value => visited.has(value)).map(value => <div key={value} hidden={value !== section} data-settings-view={value}><DisplaySettings section={value} /></div>)}
  </>;
}

function ProfileTab() {
  useUiTranslation();
  const { data: user, isLoading } = useUser();
  if (isLoading || !user) return <Skeleton className="h-32 w-full" />;
  return <ProfileForm key={user.id} user={user} />;
}

function ProfileForm({ user }: { readonly user: User }) {
  useUiTranslation();
  const form = useAppForm({
    defaultValues: { display_name: user.display_name ?? "" },
  });
  const updateName = useUpdateDisplayName(user.id);
  const logout = useLogout();
  const navigate = useNavigate();

  async function handleLogout() {
    await logout.mutateAsync();
    void navigate({ to: "/login" });
  }

  async function save(values: { display_name: string }) {
    form.clearErrors("root");
    try {
      const updated = await updateName.mutateAsync(values);
      const draft = form.getValues("display_name");
      form.reset({ display_name: updated.display_name ?? "" });
      if (draft !== values.display_name) form.setValue("display_name", draft);
      toast.success(translateUi("Profile updated successfully"));
    } catch (error) {
      form.setError("root", {
        message:
          error instanceof ApiError
            ? error.message
            : "Failed to update profile",
      });
    }
  }
  return (
    <Form {...form}>
      <form
        aria-label={translateUi("Profile")}
        onSubmit={form.handleSubmit(save)}
        className="space-y-6"
      >
        <GroupedList
          footer={
            <>
              <p>{translateUi("Update your personal information.")}</p>
              {form.formState.errors.root && (
                <p role="alert" className="text-destructive">
                  {form.formState.errors.root.message}
                </p>
              )}
            </>
          }
        >
          <FormField
            control={form.control}
            name="display_name"
            rules={{ required: "Name is required" }}
            render={({ field }) => (
              <FormItem>
                <FormLabel>{translateUi(ACCOUNT_FIELD_LABELS.name)}</FormLabel>
                <div className="relative">
                  <FormControl>
                    <Input
                      {...field}
                      className="pr-8"
                      placeholder={translateUi("Your name")}
                    />
                  </FormControl>
                  <Pencil
                    aria-hidden="true"
                    className="pointer-events-none absolute right-0 top-1/2 size-4 -translate-y-1/2 text-text-tertiary"
                  />
                </div>
                <FormMessage />
              </FormItem>
            )}
          />
          <GroupedRow className="block space-y-0.5">
            <div className="flex items-center justify-between gap-3">
              <Label htmlFor="profile-email">{translateUi(ACCOUNT_FIELD_LABELS.email)}</Label>
              <Badge variant={user.email_verified ? "success" : "warning"}>
                {user.email_verified ? translateUi("Verified") : translateUi("Not verified")}
              </Badge>
            </div>
            <Input
              id="profile-email"
              value={user.email}
              disabled
              aria-readonly="true"
              title={user.email}
              className="truncate text-text-tertiary disabled:opacity-100"
            />
          </GroupedRow>
          {!user.email_verified && (
            <GroupedRow>
              <ResendVerification key={user.id} email={user.email} />
            </GroupedRow>
          )}
          <GroupedRow asChild interactive>
            <button
              type="button"
              disabled={logout.isPending}
              onClick={() => void handleLogout()}
            >
              {translateUi("Log out")}
            </button>
          </GroupedRow>
        </GroupedList>
        <GroupedFormActions
          label={translateUi("Profile")}
          dirty={form.formState.isDirty}
          pending={form.formState.isSubmitting}
          disabled={!form.watch("display_name")}
          save={form.handleSubmit(save)}
          discard={() => form.reset()}
          changes={() =>
            describeChanges(form.formState.defaultValues, form.getValues(), [
              { key: "display_name", get label() { return translateUi("Name"); } },
            ])
          }
        />
      </form>
    </Form>
  );
}

function SecurityTab({ section }: { readonly section: string }) {
  useUiTranslation();
  const user = useAuthStore((s) => s.user);
  const logout = useAuthStore((s) => s.logout);
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [mfaDialogOpen, setMfaDialogOpen] = useState(false);
  const [disableMfaDialogOpen, setDisableMfaDialogOpen] = useState(false);
  const [disableMfaCode, setDisableMfaCode] = useState("");
  const [disableMfaPassword, setDisableMfaPassword] = useState("");
  const [disableMfaError, setDisableMfaError] = useState<string | null>(null);
  const [deleteAccountOpen, setDeleteAccountOpen] = useState(false);
  const workspaceDeletion = useWorkspaceDeletion(deleteAccountOpen);
  const [deleteConfirmEmail, setDeleteConfirmEmail] = useState("");
  const [isDeletingAccount, setIsDeletingAccount] = useState(false);

  // Email comparison is case-insensitive (addresses are), and requires the
  // user to actually be loaded — otherwise an empty input would match an
  // empty `?? ""` fallback and arm the destructive button.
  const deleteEmailMatches =
    Boolean(user?.email) &&
    deleteConfirmEmail.trim().toLowerCase() === user?.email.toLowerCase();
  const deleteEmailError =
    deleteConfirmEmail.trim().length > 0 && !deleteEmailMatches
      ? "That does not match your account email."
      : null;
  const disableMfa = useMfaDisable();

  const [showCurrentPw, setShowCurrentPw] = useState(false);
  const [showNewPw, setShowNewPw] = useState(false);
  const [showConfirmPw, setShowConfirmPw] = useState(false);

  // MFA disable keeps the legacy credential inference for older servers.
  // The password-change card below requires explicit credential availability.
  const isPasswordUser = user?.has_password ?? !user?.social_provider;

  const passwordForm = useAppForm<ChangePasswordFormData>({
    resolver: zodResolver(changePasswordSchema),
    defaultValues: {
      currentPassword: "",
      newPassword: "",
      confirmNewPassword: "",
    },
  });

  async function handleChangePassword(data: ChangePasswordFormData) {
    try {
      await api.post<void>("/auth/password/change", {
        current_password: data.currentPassword,
        new_password: data.newPassword,
      });
      toast.success(translateUi("Password changed successfully"));
      passwordForm.reset();
    } catch (error) {
      if (error instanceof ApiError) {
        passwordForm.setError("root", { message: error.message });
      } else {
        toast.error(translateErrorMessage("Failed to change password"));
      }
    }
  }

  async function handleDisableMfa() {
    if (!disableMfaCode.trim()) {
      setDisableMfaError("Enter your authenticator or recovery code");
      return;
    }
    if (isPasswordUser && !disableMfaPassword) {
      setDisableMfaError("Password is required for this account");
      return;
    }
    setDisableMfaError(null);
    try {
      await disableMfa.mutateAsync({
        code: disableMfaCode.trim(),
        ...(isPasswordUser ? { password: disableMfaPassword } : {}),
      });
      toast.success(translateUi("MFA disabled"));
      setDisableMfaDialogOpen(false);
      setDisableMfaCode("");
      setDisableMfaPassword("");
      setDisableMfaError(null);
    } catch (error) {
      if (error instanceof ApiError) {
        setDisableMfaError(error.message);
      } else {
        setDisableMfaError(translateUi("Failed to disable MFA"));
      }
    }
  }

  function handleDisableMfaClose() {
    setDisableMfaDialogOpen(false);
    setDisableMfaCode("");
    setDisableMfaPassword("");
    setDisableMfaError(null);
  }

  async function handleDeleteAccount() {
    if (workspaceDeletion.blocked || !user?.email) return;
    if (!deleteEmailMatches) {
      toast.error(translateErrorMessage("Please enter your email to confirm"));
      return;
    }
    setIsDeletingAccount(true);
    try {
      const result = await withErasurePreparation(() =>
        apiClient<DeleteAccountResponse>("/users/me", {
          method: "DELETE",
          body: workspaceDeletion.body,
          headers: {
            "X-NyxID-Account-Deletion-Policy": ACCOUNT_DELETION_POLICY_VERSION,
          },
        }),
      );
      toast.success(
        translateUi(result.status === "complete"
          ? "Account erasure complete"
          : "Account deletion accepted. Cleanup continues until verified."),
      );
      try {
        await logout();
      } catch {
        // Logout may fail if session is already invalidated by account deletion
      }
      queryClient.clear();
      void navigate({ to: "/login" });
    } catch (error) {
      if (error instanceof ApiError) {
        toast.error(translateErrorMessage(error.message));
      } else {
        toast.error(translateErrorMessage("Failed to delete account"));
      }
    } finally {
      setIsDeletingAccount(false);
    }
  }

  function handleDeleteAccountDialog(open: boolean) {
    setDeleteAccountOpen(open);
    if (!open) {
      workspaceDeletion.reset();
      setDeleteConfirmEmail("");
    }
  }

  return (
    <div className="space-y-6">
      {section === "security" && <GroupedList
        title={translateUi(ACCOUNT_FIELD_LABELS.twofactorAuthentication)}
        footer={
          user?.mfa_enabled
            ? translateUi("Your account is protected with two-factor authentication.")
            : translateUi("Add an extra layer of security to your account.")
        }
      >
        <GroupedRow
          title={translateUi(ACCOUNT_FIELD_LABELS.twofactorAuthentication)}
          accessory={
            <Switch
              checked={user?.mfa_enabled ?? false}
              disabled={disableMfa.isPending}
              onCheckedChange={(checked) => {
                if (checked) setMfaDialogOpen(true);
                else setDisableMfaDialogOpen(true);
              }}
              aria-label={translateUi("Toggle two-factor authentication")}
            />
          }
          description={user?.mfa_enabled ? translateUi("Enabled") : translateUi("Disabled")}
        />
      </GroupedList>}
      {section === "security" && <ApprovedSignInPolicy key={user?.id} />}

      <MfaSetupDialog open={mfaDialogOpen} onOpenChange={setMfaDialogOpen} />

      <Dialog open={disableMfaDialogOpen} onOpenChange={handleDisableMfaClose}>
        <DialogContent>
          <GroupedDecisionDraft
            dirty={Boolean(disableMfaCode || disableMfaPassword)}
            pending={disableMfa.isPending}
            discard={() => {
              setDisableMfaCode("");
              setDisableMfaPassword("");
              setDisableMfaError(null);
            }}
          />
          <DialogHeader>
            <DialogTitle>{translateUi("Disable Two-Factor Authentication")}</DialogTitle>
            <DialogDescription>{translateUi("Enter a current authenticator or recovery code to confirm.")}{" "}
              {isPasswordUser && "Enter your password too. "}{translateUi("This will make your account less secure.")}</DialogDescription>
          </DialogHeader>
          <GroupedList
            aria-busy={disableMfa.isPending}
            footer={
              disableMfaError && (
                <p role="alert" className="text-destructive">
                  {translateUi(disableMfaError)}
                </p>
              )
            }
          >
            <GroupedRow className="block space-y-1">
              <Label htmlFor="disable-mfa-code">{translateUi("Authenticator or recovery code")}</Label>
              <Input
                id="disable-mfa-code"
                disabled={disableMfa.isPending}
                value={disableMfaCode}
                onChange={(e) => setDisableMfaCode(e.target.value)}
                placeholder={translateUi("000000 or recovery code")}
                autoComplete="one-time-code"
                inputMode="text"
                autoFocus
              />
            </GroupedRow>
            {isPasswordUser && (
              <GroupedRow className="block space-y-1">
                <Label htmlFor="disable-mfa-password">{translateUi("Password")}</Label>
                <Input
                  id="disable-mfa-password"
                  disabled={disableMfa.isPending}
                  type="password"
                  autoComplete="current-password"
                  value={disableMfaPassword}
                  onChange={(e) => setDisableMfaPassword(e.target.value)}
                  placeholder={translateUi("Enter your password")}
                />
              </GroupedRow>
            )}
          </GroupedList>
          {disableMfa.isPending && (
            <p role="status" className="px-4 text-13 text-text-tertiary">{translateUi("Disabling two-factor authentication…")}</p>
          )}
          <DialogFooter className="bg-background">
            <GroupedDialogCancel
              variant="outline"
              disabled={disableMfa.isPending}
            >{translateUi("Cancel")}</GroupedDialogCancel>
            <Button
              variant="destructive"
              onClick={() => void handleDisableMfa()}
              isLoading={disableMfa.isPending}
            >{translateUi("Disable MFA")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {section === "security" && user?.has_password === true && (
        <Form {...passwordForm}>
          <form
            aria-label={translateUi("Change password")}
            onSubmit={passwordForm.handleSubmit(handleChangePassword)}
            className="space-y-6"
          >
            <GroupedList
              title={translateUi("Change password")}
              footer={
                <>
                  <p>{translateUi("Use 8–128 UTF-8 bytes. Other sessions will be signed out.")}</p>
                  {passwordForm.formState.errors.root && (
                    <p role="alert" className="text-destructive">
                      {passwordForm.formState.errors.root.message}
                    </p>
                  )}
                </>
              }
            >
              {(
                [
                  [
                    "currentPassword",
                    ACCOUNT_FIELD_LABELS.currentPassword,
                    showCurrentPw,
                    setShowCurrentPw,
                    "current-password",
                  ],
                  [
                    "newPassword",
                    ACCOUNT_FIELD_LABELS.newPassword,
                    showNewPw,
                    setShowNewPw,
                    "new-password",
                  ],
                  [
                    "confirmNewPassword",
                    ACCOUNT_FIELD_LABELS.confirmNewPassword,
                    showConfirmPw,
                    setShowConfirmPw,
                    "new-password",
                  ],
                ] as const
              ).map(([name, label, shown, setShown, autoComplete]) => (
                <FormField
                  key={name}
                  control={passwordForm.control}
                  name={name}
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{label}</FormLabel>
                      <div className="relative">
                        <FormControl>
                          <Input
                            {...field}
                            type={shown ? "text" : "password"}
                            autoComplete={autoComplete}
                            placeholder={
                              name === "currentPassword"
                                ? translateUi("Enter current password")
                                : name === "newPassword"
                                  ? translateUi("Enter new password")
                                  : translateUi("Re-enter new password")
                            }
                            className="pr-10"
                          />
                        </FormControl>
                        <button
                          type="button"
                          onClick={() => setShown((v) => !v)}
                          className="absolute inset-y-0 right-0 flex items-center px-3 text-muted-foreground hover:text-foreground"
                          aria-label={`${shown ? "Hide" : "Show"} ${label.toLowerCase()}`}
                        >
                          {shown ? (
                            <Eye className="h-4 w-4" />
                          ) : (
                            <EyeOff className="h-4 w-4" />
                          )}
                        </button>
                      </div>
                      <FormMessage />
                    </FormItem>
                  )}
                />
              ))}
            </GroupedList>
            <GroupedFormActions
              label={translateUi("Password")}
              dirty={passwordForm.formState.isDirty}
              pending={passwordForm.formState.isSubmitting}
              save={passwordForm.handleSubmit(handleChangePassword)}
              discard={() => passwordForm.reset()}
              changes={() =>
                passwordForm.formState.isDirty
                  ? [
                      {
                        get label() { return translateUi("Password"); },
                        get before() { return translateUi("Current password"); },
                        get after() { return translateUi("Changed"); },
                      },
                    ]
                  : []
              }
            />
          </form>
        </Form>
      )}

      {section === "security/delete" && <GroupedList
        footer={translateUi("Permanently delete your account and queue managed Machine workspace cleanup. Necessary security and financial records are retained.")}
      >
        <GroupedRow asChild interactive>
          <button
            type="button"
            className="text-destructive"
            onClick={() => setDeleteAccountOpen(true)}
          >
            <Trash2 aria-hidden className="size-[1.125em]" />{translateUi(ACCOUNT_FIELD_LABELS.deleteMyAccount)}</button>
        </GroupedRow>
      </GroupedList>}

      <Dialog open={deleteAccountOpen} onOpenChange={handleDeleteAccountDialog}>
        <DialogContent>
          <GroupedDecisionDraft
            dirty={Boolean(deleteConfirmEmail)}
            pending={isDeletingAccount}
            discard={() => setDeleteConfirmEmail("")}
          />
          <DialogHeader>
            <DialogTitle>{translateUi("Delete Account")}</DialogTitle>
            <DialogDescription>{translateUi("Enter your email address to confirm deletion of your account and the Machine data described below.")}</DialogDescription>
          </DialogHeader>

          <AccountDeletionDisclosure />
          {workspaceDeletion.content}

          <GroupedList
            footer={
              deleteEmailError && (
                <p className="text-destructive">{translateUi(deleteEmailError)}</p>
              )
            }
          >
            <GroupedRow className="block space-y-1">
              <Label htmlFor="delete-account-email">{translateUi(ACCOUNT_FIELD_LABELS.email)}</Label>
              <Input
                id="delete-account-email"
                value={deleteConfirmEmail}
                onChange={(e) => setDeleteConfirmEmail(e.target.value)}
                placeholder={user?.email ?? translateUi("your@email.com")}
                aria-invalid={deleteEmailError ? true : undefined}
                autoFocus
              />
            </GroupedRow>
          </GroupedList>

          <DialogFooter className="bg-background">
            <GroupedDialogCancel variant="outline" disabled={isDeletingAccount}>{translateUi("Cancel")}</GroupedDialogCancel>
            <Button
              variant="destructive"
              isLoading={isDeletingAccount}
              disabled={!deleteEmailMatches || isDeletingAccount || workspaceDeletion.blocked}
              onClick={() => void handleDeleteAccount()}
            >{translateUi("Permanently Delete")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

// ---------------------------------------------------------------------------
// MCP Install Tab
// ---------------------------------------------------------------------------

function CopyInlineButton({
  text,
  label,
}: {
  readonly text: string;
  readonly label: string;
}) {
  useUiTranslation();
  const [copied, setCopied] = useState(false);

  async function handleCopy() {
    try {
      await copyToClipboard(text);
      setCopied(true);
      toast.success(translateUi("{{value1}} copied to clipboard", { value1: label }));
      setTimeout(() => setCopied(false), 2000);
    } catch {
      toast.error(translateErrorMessage("Failed to copy to clipboard"));
    }
  }

  return (
    <Button
      variant="ghost"
      size="icon"
      className="absolute right-2 top-2 h-6 w-6"
      onClick={() => void handleCopy()}
    >
      {copied ? (
        <Check className="h-3 w-3 text-success" aria-hidden="true" />
      ) : (
        <Copy className="h-3 w-3" aria-hidden="true" />
      )}
      <span className="sr-only">{translateUi("Copy ")}{label}</span>
    </Button>
  );
}

function McpTab({ reveal }: { readonly reveal?: { setting?: string } }) {
  useUiTranslation();
  const { data: config, isLoading } = usePublicConfig();
  const requestedClient = reveal?.setting === ACCOUNT_FIELD_LABELS.installToCursor ? "cursor"
    : reveal?.setting === ACCOUNT_FIELD_LABELS.installToClaudeCode ? "claude-code"
    : reveal?.setting === ACCOUNT_FIELD_LABELS.installToCodex ? "codex" : undefined;
  const [client, setClient] = useState(requestedClient ?? "cursor");
  const [previousReveal, setPreviousReveal] = useState(reveal);
  if (previousReveal !== reveal) {
    setPreviousReveal(reveal);
    if (requestedClient) setClient(requestedClient);
  }

  if (isLoading) {
    return <Skeleton className="h-64 w-full" />;
  }

  const mcpUrl = config?.mcp_url ?? `${window.location.origin}/mcp`;
  const cursorDeeplink = buildCursorDeeplink(mcpUrl);
  const claudeCommand = buildClaudeCodeCommand(mcpUrl);
  const cursorConfig = buildCursorConfig(mcpUrl);
  const claudeConfig = buildClaudeCodeConfig(mcpUrl);
  const codexCommand = buildCodexCommand(mcpUrl);
  const codexConfig = buildCodexConfig(mcpUrl);

  return (
    <div className="space-y-6">
      <p className="px-4 text-13 text-text-tertiary">{translateUi("Install NyxID as an MCP (Model Context Protocol) server in your client of choice.")}</p>
      <SegmentedControl value={client} onValueChange={setClient}><SegmentedControlList aria-label={translateUi("MCP client")}><SegmentedControlTrigger value="cursor">{translateUi("Cursor")}</SegmentedControlTrigger><SegmentedControlTrigger value="claude-code">{translateUi("Claude Code")}</SegmentedControlTrigger><SegmentedControlTrigger value="codex">{translateUi("Codex")}</SegmentedControlTrigger></SegmentedControlList></SegmentedControl>
      {client === "cursor" && <GroupedList
        title={translateUi(ACCOUNT_FIELD_LABELS.installToCursor)}
        footer={translateUi("One-click install via Cursor's deeplink protocol. Cursor will open and prompt you to confirm the MCP server installation.")}
      >
        <GroupedRow asChild interactive>
          <button
            type="button"
            onClick={() => void openExternal(cursorDeeplink)}
          >
            <ExternalLink aria-hidden className="size-[1.125em]" />{translateUi(ACCOUNT_FIELD_LABELS.installToCursor)}</button>
        </GroupedRow>
        <McpCode
          title={translateUi("Or copy manually · .cursor/mcp.json")}
          text={cursorConfig}
          label={translateUi("Cursor config")}
        />
      </GroupedList>}
      {client === "claude-code" && <GroupedList
        title={translateUi(ACCOUNT_FIELD_LABELS.installToClaudeCode)}
        footer={translateUi("Run this command in your terminal to add NyxID as an MCP server in Claude Code.")}
      >
        <McpCode
          title={translateUi("Terminal command")}
          text={claudeCommand}
          label={translateUi("CLI command")}
        />
        <McpCode
          title={translateUi("Or add manually · .claude/settings.json or .mcp.json")}
          text={claudeConfig}
          label={translateUi("Claude Code config")}
        />
      </GroupedList>}
      {client === "codex" && <GroupedList
        title={translateUi(ACCOUNT_FIELD_LABELS.installToCodex)}
        footer={translateUi("Run this command in your terminal to add NyxID as an MCP server in Codex CLI.")}
      >
        <McpCode
          title={translateUi("Terminal command")}
          text={codexCommand}
          label={translateUi("CLI command")}
        />
        <McpCode
          title={translateUi("Or add manually · ~/.codex/config.toml")}
          text={codexConfig}
          label={translateUi("Codex config")}
        />
      </GroupedList>}
      <GroupedList
        title={translateUi("How it works")}
        footer={translateUi("When your MCP client connects for the first time, NyxID will open an OAuth flow in your browser to authenticate. Once authenticated, the proxy exposes tools from all your connected services. Tool calls are forwarded to each service's API with your credentials injected automatically.")}
      />
    </div>
  );
}

function McpCode({
  title,
  text,
  label,
}: {
  readonly title: string;
  readonly text: string;
  readonly label: string;
}) {
  useUiTranslation();
  return (
    <GroupedRow className="relative block space-y-1 pr-12">
      <p className="text-13 text-text-tertiary">{title}</p>
      <pre className="font-mono type-code whitespace-pre-wrap break-all">
        {text}
      </pre>
      <CopyInlineButton text={text} label={label} />
    </GroupedRow>
  );
}

// ---------------------------------------------------------------------------
// Sessions Tab
// ---------------------------------------------------------------------------

function SessionsTab() {
  useUiTranslation();
  const { data: sessions, isLoading } = useQuery({
    queryKey: ["sessions"],
    queryFn: async (): Promise<readonly Session[]> => {
      return api.get<readonly Session[]>("/sessions");
    },
  });

  // The backend now stamps `is_current=true` on the row this request came
  // from, so the dialog copy + Current pill can vary per session. Revoking
  // the current session still works — the next request 401s and the auth
  // interceptor bounces to /login (GitHub-style trust parity). The dialog
  // calls that out explicitly so it isn't a surprise.
  const [revokeTarget, setRevokeTarget] = useState<Session | null>(null);
  const revokeMutation = useRevokeSession();

  async function handleRevoke() {
    if (!revokeTarget) return;
    try {
      await revokeMutation.mutateAsync(revokeTarget.id);
      toast.success(
        translateUi(revokeTarget.is_current
          ? "Session revoked. Signing you out…"
          : "Session revoked"),
      );
    } catch (err) {
      toast.error(
        translateErrorMessage(err instanceof ApiError ? err.message : "Failed to revoke session"),
      );
    } finally {
      setRevokeTarget(null);
    }
  }

  if (isLoading) {
    return <Skeleton className="h-64 w-full" />;
  }

  return (
    <div className="space-y-6">
      <GroupedList
        title={translateUi(ACCOUNT_FIELD_LABELS.activeSessions)}
        footer={translateUi("Manage your active sessions across devices.")}
      >
        <GroupedRow asChild interactive>
          <Link to="/login/code">{translateUi("Generate terminal login code")}</Link>
        </GroupedRow>
        {!sessions?.length ? (
          <GroupedRow
            title={translateUi("No Active Sessions")}
            description={translateUi("Your active sessions across devices will appear here.")}
          />
        ) : (
          sessions.map((session) => {
            const deviceLabel = humanizeUserAgent(session.user_agent);
            return (
              <GroupedRow
                key={session.id}
                leading={getDeviceIcon(session.user_agent)}
                title={
                  <span className="flex flex-wrap items-center gap-2">
                    {deviceLabel}
                    {session.is_current && (
                      <Badge variant="success">{translateUi("Current")}</Badge>
                    )}
                  </span>
                }
                description={
                  <div className="space-y-1">
                    <p>{translateUi("IP Address: ")}{humanizeIpAddress(session.ip_address)}</p>
                    <p>{translateUi("Signed in: ")}{formatDate(session.created_at)}</p>
                    <p>{translateUi("Expires: ")}{formatDate(session.expires_at)}</p>
                  </div>
                }
                accessory={
                  <Button
                    variant="ghost"
                    size="icon"
                    className="text-destructive"
                    onClick={() => setRevokeTarget(session)}
                    aria-label={
                      session.is_current
                        ? translateUi("Revoke current session and sign out")
                        : translateUi("Revoke session on {{value1}}", { value1: deviceLabel })
                    }
                  >
                    <Trash2 className="h-4 w-4" />
                  </Button>
                }
              />
            );
          })
        )}
      </GroupedList>

      <Dialog
        open={revokeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRevokeTarget(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {revokeTarget?.is_current
                ? translateUi("Sign out of this session?")
                : translateUi("Revoke session?")}
            </DialogTitle>
            <DialogDescription>
              {revokeTarget?.is_current ? (
                <>{translateUi("This is the session you're currently using on")}{" "}
                  <span className="font-medium">
                    {humanizeUserAgent(revokeTarget?.user_agent)}
                  </span>
                  {translateUi(". Revoking it will sign you out immediately and you'll need to sign in again. ")}</>
              ) : (
                <>{translateUi("This will immediately invalidate the session on")}{" "}
                  <span className="font-medium">
                    {humanizeUserAgent(revokeTarget?.user_agent)}
                  </span>
                  {translateUi(". The person using it will be signed out next time they load a page. ")}</>
              )}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter className="bg-background">
            <Button variant="outline" onClick={() => setRevokeTarget(null)}>{translateUi("Cancel")}</Button>
            <Button
              variant="destructive"
              onClick={() => void handleRevoke()}
              isLoading={revokeMutation.isPending}
            >
              {revokeTarget?.is_current ? translateUi("Revoke and sign out") : translateUi(ACCOUNT_FIELD_LABELS.revoke)}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function PrivacyTab() {
  useUiTranslation();
  const [reviewDiagnostics, setReviewDiagnostics] = useState(false);
  const devicePolicy = useConsentStore((s) => s.policy);
  const consentEnabled = useConsentStore((s) => s.enabled);
  const persistenceError = useConsentStore((s) => s.persistenceError);
  const setConsent = useConsentStore((s) => s.setConsent);
  const accountId = useAuthStore((s) => s.user?.id);
  const { data: config } = usePublicConfig({ analyticsOnly: true });
  const pendingPageviewChoice = useConsentStore((s) => s.pendingWebPageviewChoice);
  const [savingPageviews, setSavingPageviews] = useState(false);
  const [saving, setSaving] = useState(false);
  const [exporting, setExporting] = useState(false);
  const permission = useQuery({
    queryKey: ["analytics-consent", accountId],
    queryFn: () => readAnalyticsConsent(accountId!),
    enabled: Boolean(accountId),
    staleTime: 0,
  });
  const diagnosticsEnabled =
    permission.data?.diagnostics_available &&
    consentEnabled &&
    devicePolicy === 2;
  const canEnablePageviews = config?.web_pageviews_offered === true
    && permission.data?.enabled === true && consentEnabled && !isDntActive();
  const canWritePageviews = !savingPageviews && !permission.isFetching && !permission.isError;
  async function handleToggle(next: boolean, policy: 1|2 = 1) {
    if (!accountId) return;
    setSaving(true);
    try {
      await saveAnalyticsConsent(accountId, next, policy);
      await permission.refetch();
    } catch {
      toast.error(
        translateErrorMessage(next && policy === 2 && consentEnabled ? "Could not save updated analytics permission." : "Could not save account analytics permission. This browser remains off; retry to withdraw across devices."),
      );
    } finally {
      setSaving(false);
    }
  }

  async function handlePageviewToggle(next: boolean) {
    if (!accountId || !permission.data?.web_pageviews || savingPageviews) return;
    setSavingPageviews(true);
    try {
      await saveWebPageviewConsent(accountId, next, permission.data.web_pageviews.revision);
    } catch {
      toast.error(translateUi("Could not save your web pageview choice. Try again in Settings → Privacy."));
    } finally {
      await permission.refetch();
      setSavingPageviews(false);
    }
  }

  async function handleExport() {
    if (exporting) return;
    setExporting(true);
    try {
      const response = await apiFetch("/users/me/export", { method: "POST" });
      const blob = await response.blob();
      await validateAccountExport(blob, response.headers);
      const filename = response.headers.get("Content-Disposition")?.match(/filename="([^"]+)"/i)?.[1];
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download =
        filename ??
        `nyxid-account-export-${new Date().toISOString().slice(0, 10)}.json`;
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast.success(translateUi("Your data export is ready."));
    } catch (error) {
      if (error instanceof ApiError) {
        if (error.status === 429) {
          const seconds = error.retryAfter;
          const minutes = error.retryAfter
            ? Math.max(1, Math.ceil(error.retryAfter / 60))
            : undefined;
          toast.error(
            translateUi(
              minutes === undefined
                ? "Your data export is temporarily rate limited."
                : seconds && seconds < 60
                  ? seconds === 1
                    ? "Your data export is temporarily rate limited. Try again in 1 second."
                    : "Your data export is temporarily rate limited. Try again in {{seconds}} seconds."
                  : minutes === 1
                  ? "Your data export is temporarily rate limited. Try again in 1 minute."
                  : "Your data export is temporarily rate limited. Try again in {{minutes}} minutes.",
              minutes === undefined ? undefined : { minutes, seconds },
            ),
          );
        } else if (error.status === 404 || error.status === 405) {
          toast.error(
            translateUi("Data export is not available on this server yet."),
          );
        } else {
          toast.error(
            translateUi("We couldn't create your data export. Please try again."),
          );
        }
      } else {
        toast.error(
          translateUi("We couldn't create your data export. Please try again."),
        );
      }
    } finally {
      setExporting(false);
    }
  }

  return (
    <>
      <GroupedList
        title={translateUi("Your data")}
        footer={translateUi(
          "Download a JSON copy of your account profile, services, activity, your assistant inputs, private assistant replies to web/mobile turns without platform routing, and channel metadata, session metadata, machine metadata and billing summary. Passwords, tokens, keys, secrets, raw files and transient coordination records are excluded; large sections may be truncated.",
        )}
      >
        <GroupedRow
          title={translateUi("Download your data")}
          description={translateUi(
            "Creates a bounded JSON export. You can request one up to three times per hour.",
          )}
          accessory={
            <Button
              variant="outline"
              size="sm"
              isLoading={exporting}
              onClick={() => void handleExport()}
            >
              {translateUi("Download")}
            </Button>
          }
        />
      </GroupedList>
      <GroupedList
      title={translateUi("Usage analytics")}
      footer={
        <>
          <p>{translateUi("Optional usage events are linked to your account. Account permission applies across devices. Each device must also opt in locally; Do Not Track or Global Privacy Control always disables collection. Security audit and billing records have separate retention rules.")}</p>
          {persistenceError && (
            <div role="alert" className="space-y-2">
              <p>{translateUi("This browser's choice could not be saved. Analytics is off in this session; retry before closing this page.")}</p>
              <Button
                variant="outline"
                size="sm"
                onClick={() => setConsent(false)}
              >{translateUi("Retry saving browser choice")}</Button>
            </div>
          )}
          <p>{translateUi("For the full disclosure of what we collect, how it's stored, and retention windows, see the")}{" "}
            <a
              href="/privacy"
              className="underline underline-offset-2 hover:text-foreground"
            >{translateUi("privacy policy")}</a>
            .
          </p>
        </>
      }
    >
      <GroupedRow
        title={translateUi(ACCOUNT_FIELD_LABELS.allowAccountUsageAnalytics)}
        description={
          <span role="status">
            {permission.isFetching
              ? translateUi("Loading account permission…")
              : permission.isError
                ? translateUi("Account permission unavailable")
                : permission.data?.enabled
                  ? translateUi("Account permission enabled")
                  : translateUi("Account permission disabled")}
          </span>
        }
        accessory={
          <>
            {permission.isError && (
              <Button
                variant="ghost"
                size="sm"
                isLoading={permission.isFetching}
                onClick={() => void permission.refetch()}
              >{translateUi("Retry")}</Button>
            )}
            <Switch
              checked={permission.data?.enabled === true}
              disabled={
                saving ||
                !accountId ||
                !permission.data ||
                permission.isError ||
                permission.isFetching
              }
              onCheckedChange={(next) => void handleToggle(next, permission.data?.diagnostics_offered && (permission.data?.policy_version === "2" || devicePolicy === 2) ? 2 : 1)}
              aria-label={translateUi("Allow account usage analytics")}
            />
          </>
        }
      />
      <GroupedRow
        title={translateUi(ACCOUNT_FIELD_LABELS.allowOnThisBrowser)}
        accessory={
          <Switch
            checked={consentEnabled}
            disabled={
              !consentEnabled &&
              (permission.data?.enabled !== true ||
                permission.isError ||
                permission.isFetching)
            }
            onCheckedChange={(next) => {
              setConsent(next, useConsentStore.getState().policy ?? 1);
              if (!next) disableTelemetry();
            }}
            aria-label={translateUi("Allow usage analytics on this browser")}
          />
        }
      />
      {permission.data?.web_pageviews && (config?.web_pageviews_offered || permission.data.web_pageviews.revision || pendingPageviewChoice !== null) && (
        <GroupedRow
          title={translateUi("Web pageview analytics")}
          description={
            <>
              <span>{webPageviewDisclosure()}</span>
              {permission.data.web_pageviews.enabled && !canEnablePageviews && (
                <span role="status" className="mt-1 block">
                  {translateUi("Web pageviews are enabled in your account but inactive in this browser.")}
                </span>
              )}
            </>
          }
          accessory={
            <>
              {pendingPageviewChoice !== null && (
                <Button
                  variant="ghost"
                  size="sm"
                  isLoading={savingPageviews}
                  disabled={!canWritePageviews || (pendingPageviewChoice && !canEnablePageviews)}
                  onClick={() => void handlePageviewToggle(pendingPageviewChoice)}
                >{translateUi("Retry web pageview choice")}</Button>
              )}
              <Switch
                checked={permission.data.web_pageviews.enabled && pendingPageviewChoice === null}
                disabled={!canWritePageviews || pendingPageviewChoice === false || (!permission.data.web_pageviews.enabled && !canEnablePageviews)}
                onCheckedChange={(next) => void handlePageviewToggle(next)}
                aria-label={translateUi("Allow web pageviews")}
              />
            </>
          }
        />
      )}
        {permission.data?.diagnostics_offered === true && (
          <GroupedRow
            title={translateUi("Crash diagnostics")}
            description={translateUi(
              diagnosticsEnabled
                ? "Crash diagnostics enabled"
                : "Crash diagnostics need updated permission",
            )}
            accessory={
              diagnosticsEnabled ? undefined : (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={
                    saving || permission.data?.current_policy_version !== "2"
                  }
                  onClick={() => setReviewDiagnostics(true)}
                >
                  {translateUi("Review updated analytics")}
                </Button>
              )
            }
          />
        )}
      </GroupedList>
      {permission.data?.diagnostics_offered === true && (
        <Dialog open={reviewDiagnostics} onOpenChange={setReviewDiagnostics}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>
                {translateUi("Review updated analytics")}
              </DialogTitle>
              <DialogDescription>
                {translateUi(
                  "Analytics updated: optional crash diagnostics include app version and sanitized code locations, without messages or URLs. Reports are kept for up to 30 days. Allow updated analytics for this account and browser, or keep your current choice.",
                )}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="outline"
                onClick={() => setReviewDiagnostics(false)}
              >
                {translateUi("Not now")}
              </Button>
              <Button
                disabled={saving}
                onClick={() => {
                  void handleToggle(true, 2);
                  setReviewDiagnostics(false);
                }}
              >
                {translateUi("Allow updated analytics")}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
