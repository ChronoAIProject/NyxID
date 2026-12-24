import { useId, useRef, useState } from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { X } from "lucide-react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { useUiTranslation, translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useAuthStore } from "@/stores/auth-store";
import { readAnalyticsConsent, saveAnalyticsConsent, saveWebPageviewConsent, webPageviewDisclosure } from "@/lib/analytics-consent";
import { isDntActive } from "@/lib/telemetry";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { useConsentStore } from "@/stores/consent-store";
import { usePublicConfig } from "@/hooks/use-public-config";

/** The account remembers this prompt; every device retains its own opt-in. */
export function ConsentBanner({ renewWebPageviews = false }: { renewWebPageviews?: boolean } = {}) {
  useUiTranslation();
  const asked = useConsentStore((s) => s.asked);
  const deviceEnabled = useConsentStore((s) => s.enabled);
  const pageviewsPaused = useConsentStore((s) => s.pendingWebPageviewChoice !== null);
  const deviceAccountId = useConsentStore((s) => s.accountId);
  const user = useAuthStore((s) => s.user);
  const accountId = user?.id;
  const footerRef = useRef<HTMLDivElement>(null);
  const checkboxId = useId();
  const renewalTitleId = useId();
  const [includedFor, setIncludedFor] = useState<string>();
  const [dismissedFor, setDismissedFor] = useState<string>();
  const [pending, setPending] = useState<{ accountId: string; kind: "usage" | "pageviews" }>();
  const saving = pending?.accountId === accountId && pending !== undefined;
  // Read acknowledgement with the authenticated profile so a saved decision
  // never flashes a prompt while a separate preference request is loading.
  // A prior express choice on this browser also counts when an older profile
  // has no account acknowledgement. Neither signal grants a device opt-in.
  const answered = user?.profile_config?.analytics?.prompt_seen === true
    || (deviceAccountId === accountId && asked);
  const canCheckRenewal = renewWebPageviews && answered && deviceEnabled
    && accountId === deviceAccountId && dismissedFor !== accountId;
  const { data: cfg } = usePublicConfig({ analyticsOnly: true, enabled: !!accountId && (!answered || canCheckRenewal) });
  const telemetryActive = !!(cfg?.telemetry_dsn || cfg?.telemetry_share_analytics);
  const offerWebPageviews = cfg?.web_pageviews_offered === true && !isDntActive();
  const discoverRenewal = canCheckRenewal && offerWebPageviews;
  const queryClient = useQueryClient();
  const permission = useQuery({
    queryKey: ["analytics-consent", accountId],
    queryFn: () => readAnalyticsConsent(accountId!),
    enabled: !!accountId && !saving && ((!answered && cfg?.crash_diagnostics_offered === true) || discoverRenewal),
    staleTime: discoverRenewal ? 60_000 : Infinity,
    gcTime: Infinity,
    retry: false,
    retryOnMount: false,
    refetchOnMount: false,
    refetchOnWindowFocus: discoverRenewal,
    refetchOnReconnect: false,
  });
  const offered = cfg?.crash_diagnostics_offered === true && permission.data?.diagnostics_offered === true;
  const policy = offered && permission.data?.current_policy_version === "2" ? 2 : 1;
  const discovering = cfg?.crash_diagnostics_offered === true && permission.isPending;

  const choice = permission.data?.web_pageviews;
  const renewal = dismissedFor !== accountId && (saving ? pending?.kind === "pageviews"
    : discoverRenewal && !pageviewsPaused && permission.isSuccess && permission.data.enabled && choice?.revision === null);
  const showUsage = saving ? pending?.kind === "usage"
    : !(answered || permission.data?.prompt_seen === true) && !discovering && (telemetryActive || policy === 2);

  async function choose(enabled: boolean) {
    if (!accountId || saving) return;
    if (!renewal) footerRef.current?.focus();
    setPending({ accountId, kind: renewal ? "pageviews" : "usage" });
    const queryKey = ["analytics-consent", accountId];
    try {
      if (renewal) {
        const web_pageviews = await saveWebPageviewConsent(accountId, enabled, choice?.revision ?? null);
        await queryClient.cancelQueries({ queryKey, exact: true });
        queryClient.setQueryData(queryKey, { ...permission.data, web_pageviews });
        return;
      }
      const saved = await saveAnalyticsConsent(accountId, enabled, policy);
      await queryClient.cancelQueries({ queryKey, exact: true });
      queryClient.setQueryData(queryKey, saved);
      if (enabled && offerWebPageviews) {
        try {
          const web_pageviews = await saveWebPageviewConsent(accountId, includedFor === accountId, choice?.revision ?? null);
          await queryClient.cancelQueries({ queryKey, exact: true });
          queryClient.setQueryData(queryKey, { ...saved, web_pageviews });
        } catch {
          if (useAuthStore.getState().user?.id === accountId) {
            toast.error(translateUi("Could not save your web pageview choice. Try again in Settings → Privacy."));
            void permission.refetch();
          }
        }
      }
    } catch {
      if (useAuthStore.getState().user?.id === accountId) {
        if (renewal) {
          toast.error(translateUi("Could not save your web pageview choice. Try again in Settings → Privacy."));
          void permission.refetch();
        } else {
          toast.error(translateErrorMessage("Could not save account analytics permission. This browser remains off."));
        }
      }
    } finally {
      setPending((current) => current?.accountId === accountId ? undefined : current);
    }
  }

  if (!accountId) return null;

  if (renewal) {
    return (
      <section
        aria-labelledby={renewalTitleId}
        aria-busy={saving}
        className="fixed inset-x-4 top-[max(1rem,env(safe-area-inset-top))] z-50 ml-auto flex max-h-[45dvh] max-w-md flex-col rounded-xl border border-border bg-surface p-4 shadow-xl sm:p-5"
      >
        <div className="flex shrink-0 items-start justify-between gap-4">
          <h2 id={renewalTitleId} className="type-group-heading text-foreground">{translateUi("Web pageview analytics")}</h2>
          <Button
            variant="ghost"
            size="icon"
            aria-label={translateUi("Dismiss")}
            onClick={() => setDismissedFor(accountId)}
          ><X aria-hidden="true" /></Button>
        </div>
        <p className="mt-2 min-h-0 overflow-y-auto type-body text-muted-foreground">{webPageviewDisclosure()}</p>
        <div className="mt-4 flex shrink-0 justify-end gap-3">
          <Button variant="outline" disabled={saving} onClick={() => void choose(false)}>{translateUi("No Thanks")}</Button>
          <Button disabled={saving} aria-label={translateUi("Allow web pageviews")} onClick={() => void choose(true)}>{translateUi("Allow")}</Button>
        </div>
      </section>
    );
  }

  if (!showUsage) return null;

  return (
    <DialogPrimitive.Root open>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-[199] bg-black/50" />
        <DialogPrimitive.Content
          ref={footerRef}
          aria-modal="true"
          aria-busy={saving}
          onEscapeKeyDown={(event) => event.preventDefault()}
          onPointerDownOutside={(event) => event.preventDefault()}
          className="fixed inset-x-0 bottom-0 z-[200] max-h-[85dvh] overflow-y-auto border-t border-border bg-surface px-5 pt-5 pb-[max(1.25rem,var(--sab,env(safe-area-inset-bottom)))] shadow-xl sm:px-8"
        >
          <div className="mx-auto flex w-full max-w-6xl flex-col gap-4 sm:flex-row sm:items-center sm:justify-between sm:gap-8">
            <div className="min-w-0 space-y-2">
              <DialogPrimitive.Title className="type-group-heading text-foreground">
                {translateUi("Usage analytics")}
              </DialogPrimitive.Title>
              <DialogPrimitive.Description className="type-body text-muted-foreground">
                {policy === 2
                  ? translateUi("Optional usage analytics are linked to your account. Allow enables account permission and this browser. Declining withdraws account permission across devices. Each other device still needs its own opt-in, and Do Not Track or Global Privacy Control always disables collection. Optional crash diagnostics include app version and sanitized code locations, without messages or URLs; reports are kept for up to 30 days. Change this in Settings → Privacy.")
                  : translateUi("Optional usage analytics are linked to your account. Allow enables account permission and this browser. Declining withdraws account permission across devices. Each other device still needs its own opt-in, and Do Not Track or Global Privacy Control always disables collection. Change this in Settings → Privacy.")}
              </DialogPrimitive.Description>
              {offerWebPageviews && (
                <div className="mt-3 flex items-start gap-2">
                  <Checkbox
                    id={checkboxId}
                    checked={includedFor === accountId}
                    disabled={saving}
                    onCheckedChange={(checked) => setIncludedFor(checked === true ? accountId : undefined)}
                    aria-describedby={`${checkboxId}-description`}
                  />
                  <div className="space-y-1">
                    <Label htmlFor={checkboxId}>{translateUi("Allow web pageviews")}</Label>
                    <p id={`${checkboxId}-description`} className="type-body text-muted-foreground">{webPageviewDisclosure()}</p>
                  </div>
                </div>
              )}
            </div>
            <div className="flex shrink-0 items-center gap-3 [&>button]:flex-1 sm:[&>button]:flex-none">
              <Button
                variant="outline"
                disabled={saving}
                onClick={() => void choose(false)}
                aria-label={translateUi("Decline telemetry")}
              >{translateUi("No Thanks")}</Button>
              <Button
                disabled={saving}
                onClick={() => void choose(true)}
                aria-label={translateUi("Accept telemetry")}
              >{translateUi("Allow")}</Button>
            </div>
          </div>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  );
}
