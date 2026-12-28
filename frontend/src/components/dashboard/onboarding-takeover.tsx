import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useState } from "react";
import { useNavigate } from "@tanstack/react-router";
import { toast } from "sonner";
import { ArrowRight, Cable, KeyRound, ShieldCheck, User } from "lucide-react";
import { useAuthStore } from "@/stores/auth-store";
import { useCompleteOnboarding } from "@/hooks/use-onboarding";
import { PrivilegedMfaEnrollmentBanner } from "@/components/auth/privileged-mfa-enrollment-banner";
import { AddKeyDialog } from "@/components/dashboard/add-key-dialog";
import { Button, ButtonIcon } from "@/components/ui/button";
import { GithubGlyph } from "@/components/service-icons/_shared";
import { NyxidLogo } from "@/components/brand/nyxid-logo";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

/**
 * First-run AI-services onboarding. Rendered by `DashboardLayout` in place
 * of the normal dashboard chrome when `useShouldShowOnboarding` reports the
 * user hasn't completed it — no separate route, the wizard wraps over the
 * dashboard. Both actions stamp the server-side flag and refresh the
 * auth-store user, which makes the layout swap back to the real dashboard.
 */
export function OnboardingTakeover() {
  useUiTranslation();
  const user = useAuthStore((s) => s.user);
  const userName = user?.display_name ?? "there";
  const [addServiceOpen, setAddServiceOpen] = useState(false);
  const completeOnboarding = useCompleteOnboarding();

  /**
   * Stamp the server-side flag and refresh the auth-store user. Once the
   * user refreshes, `useShouldShowOnboarding` flips to `hidden` and
   * `DashboardLayout` unmounts this takeover for the real dashboard. On
   * failure we keep the user here to retry rather than stranding them.
   */
  async function markComplete() {
    try {
      await completeOnboarding.mutateAsync({ key: "ai_services" });
      await useAuthStore.getState().checkAuth();
    } catch {
      toast.error(translateErrorMessage("Couldn't save your progress. Please try again."));
    }
  }

  function handleDialogChange(open: boolean) {
    setAddServiceOpen(open);
    // Dialog dismissed (service added or not) — mark onboarding done so the
    // layout drops the takeover and shows the real dashboard.
    if (!open) void markComplete();
  }

  const navigate = useNavigate();
  const logout = useAuthStore((s) => s.logout);

  async function handleLogout() {
    await logout();
    void navigate({ to: "/login" });
  }

  return (
    <div className="flex min-h-dvh flex-col bg-background">
      {/* Top bar */}
      <div className="flex shrink-0 items-center justify-between px-6 py-4 sm:px-10">
        <NyxidLogo className="h-7 w-auto" />
        <div className="flex items-center gap-2">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                className="flex h-8 w-8 items-center justify-center rounded-lg border border-hairline text-text-tertiary transition-colors duration-300 hover:border-hairline-strong hover:text-muted-foreground focus-visible:outline-none"
                aria-label={translateUi("User menu")}
              >
                <User className="h-[14px] w-[14px]" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-48 p-2">
              <div className="px-2 py-1.5">
                <p className="type-row-title text-foreground">{user?.display_name ?? translateUi("User")}</p>
                <p className="text-13 text-text-tertiary">{user?.email ?? ""}</p>
              </div>
              <DropdownMenuItem
                onClick={() => void navigate({ to: "/settings" as string })}
                className="rounded-md text-14"
              >{translateUi("Settings")}</DropdownMenuItem>
              <DropdownMenuItem
                onClick={() => void handleLogout()}
                className="rounded-md text-14 text-destructive focus:text-destructive"
              >{translateUi("Log out")}</DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
          <a
            href="https://github.com/ChronoAIProject"
            target="_blank"
            rel="noopener noreferrer"
            className="flex h-8 w-8 items-center justify-center rounded-lg border border-hairline text-text-tertiary transition-colors duration-300 hover:border-hairline-strong hover:text-muted-foreground"
            aria-label={translateUi("GitHub")}
          >
            <GithubGlyph className="h-[14px] w-[14px]" />
          </a>
        </div>
      </div>

      <div className="px-6 empty:hidden sm:px-10">
        <PrivilegedMfaEnrollmentBanner />
      </div>

      <div className="flex flex-1 flex-col items-center justify-start px-6 pt-[8vh] pb-12">
      <div className="flex w-full max-w-md flex-col items-center gap-8 text-center">
        {/* Brand mark */}
        <div className="flex h-16 w-16 items-center justify-center rounded-2xl border border-nyx-500/30 bg-nyx-500/10">
          <Cable className="h-7 w-7 text-nyx-secondary-400" />
        </div>

        {/* Copy */}
        <div className="space-y-3">
          <h1
            className="type-page-title text-foreground"
            style={{ letterSpacing: "-0.03em" }}
          >{translateUi("Welcome, ")}{userName}
          </h1>
          <p className="text-14 text-muted-foreground">{translateUi("Connect your first AI service to get started with NyxID. Your agents will proxy requests through NyxID so credentials never leave your control.")}</p>
        </div>

        {/* CTA */}
        <Button
          variant="primary"
          size="lg"
          className="w-full max-w-xs"
          onClick={() => setAddServiceOpen(true)}
        >
          <ButtonIcon variant="primary">
            <ArrowRight className="h-4 w-4" />
          </ButtonIcon>{translateUi("Connect a Service")}</Button>

        {/* Skip */}
        <button
          type="button"
          onClick={() => void markComplete()}
          disabled={completeOnboarding.isPending}
          className="text-14 text-text-tertiary transition-colors duration-200 hover:text-foreground disabled:opacity-50"
        >{translateUi("Skip for now")}</button>

        {/* Trust signals */}
        <div className="flex items-center gap-6 text-13 text-text-tertiary">
          <span className="flex items-center gap-1.5">
            <ShieldCheck className="h-3.5 w-3.5" />{translateUi("Encrypted at rest")}</span>
          <span className="flex items-center gap-1.5">
            <KeyRound className="h-3.5 w-3.5" />{translateUi("Zero credential exposure")}</span>
        </div>
      </div>

      <AddKeyDialog open={addServiceOpen} onOpenChange={handleDialogChange} />
      </div>
    </div>
  );
}
