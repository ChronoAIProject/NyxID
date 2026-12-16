import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState } from "react";
import { AuthFlow } from "@/components/auth/auth-flow";
import { MfaVerifyForm } from "@/components/auth/mfa-verify-form";
import { WebDeviceLogin } from "@/components/auth/web-device-login";
import { useAuthStore } from "@/stores/auth-store";
import { Button } from "@/components/ui/button";
import { Clock3 } from "lucide-react";
import { SIGNIN_LIST_CLASS } from "@/components/auth/login-provider-row";
import { useLoginAppearance } from "@/components/auth/signin-look";
import { resolveTrustedAuthReturnTo } from "@/lib/return-url";

export function LoginPage() {
  useUiTranslation();
  const mfaRequired = useAuthStore((s) => s.mfaRequired);
  const signinLook = useLoginAppearance() === "signin";
  const mfaToken = useAuthStore((s) => s.mfaToken);
  const unavailable = useAuthStore((s) => s.sessionVerificationUnavailable);
  const checkAuth = useAuthStore((s) => s.checkAuth);
  const [retrying, setRetrying] = useState(false);
  const [appLoginOpen, setAppLoginOpen] = useState(false);

  const params = new URLSearchParams(window.location.search);
  const cookieMfaRequired = params.get("mfa") === "required" || (mfaRequired && !mfaToken);
  const returnTo = params.get("return_to") ?? undefined;
  const socialError = params.get("error") ?? undefined;
  const browserSsoError = params.get("browser_sso_error");
  const inviteCode = params.get("code") ?? undefined;

  if (import.meta.env.DEV && import.meta.env.VITE_ROUTING_PREVIEW === "1") {
    return <div className="space-y-4"><h1 className="type-metric">{translateUi("View your real connections")}</h1><p className="text-14 text-muted-foreground">{translateUi("Sign in on NyxID, then return here to explore the local routing proposal with your production account data.")}</p><Button asChild><a href="/__routing-preview/login">{translateUi("Continue to NyxID")}</a></Button></div>;
  }

  if (unavailable && params.get("direct") !== "true" && !cookieMfaRequired) {
    const retry = async () => {
      setRetrying(true);
      try {
        if (await checkAuth()) {
          window.location.assign(resolveTrustedAuthReturnTo(returnTo) ?? "/services");
        }
      } finally {
        setRetrying(false);
      }
    };
    return (
      <div className="space-y-4">
        <p role="alert">{translateUi("Your session cannot be verified right now.")}</p>
        <Button type="button" disabled={retrying} onClick={() => void retry()}>{translateUi("Try again")}</Button>
      </div>
    );
  }

  // Keep QR mounted while profile restoration clears the pending MFA state,
  // so its completion effect can finish navigation.
  if (mfaRequired || cookieMfaRequired || appLoginOpen) {
    return (
      <div className="space-y-[calc(var(--signin-gap,16px)+8px)]">
        {!appLoginOpen && (
          <>
            <MfaVerifyForm returnTo={returnTo} cookieChallenge={cookieMfaRequired} />
            <p className="border-t border-line pt-[calc(var(--signin-gap,16px)+6px)] text-center type-body text-muted-foreground">{translateUi("You can also sign in by approving from your NyxID app.")}</p>
          </>
        )}
        <div className={appLoginOpen || !signinLook ? undefined : SIGNIN_LIST_CLASS}>
          <WebDeviceLogin
            allowAppHandoff
            returnTo={returnTo}
            isOpen={appLoginOpen}
            onOpenChange={setAppLoginOpen}
          />
        </div>
      </div>
    );
  }

  return (
    <>
      {browserSsoError && (
        <p role="alert" className="mb-4 rounded-lg bg-destructive/10 p-3 text-14 text-destructive">
          {browserSsoError === "unavailable"
            ? translateUi("Production sign-in is temporarily unavailable. Try again or sign in here.")
            : translateUi("Production sign-in could not be completed. Try again or sign in here.")}
        </p>
      )}
      {params.get("mfa") === "expired" && (
        <p role="alert" className="mb-4 flex items-start gap-2.5 rounded-[12px] bg-ask-soft px-3.5 py-2.5 type-body text-ask"><Clock3 className="mt-0.5 size-4 shrink-0" aria-hidden="true" />{translateUi("Your verification expired. Please sign in again.")}</p>
      )}
      <AuthFlow
        allowAppHandoff
        initialPanel={0}
        enableEmailLogin={params.get("enable_email") === "true" || undefined}
        returnTo={returnTo}
        socialError={socialError}
        initialInviteCode={inviteCode}
      />
    </>
  );
}
