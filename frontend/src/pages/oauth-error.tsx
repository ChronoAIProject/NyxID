import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useNavigate } from "@tanstack/react-router";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { ExternalLink, RotateCcw, ShieldAlert } from "lucide-react";
import { useApplyTheme } from "@/hooks/use-theme";
import { NyxidLogo } from "@/components/brand/nyxid-logo";
import { ServiceIcon } from "@/components/service-icon";

const ERROR_LABELS: Record<string, string> = {
  get invalid_request() { return translateUi("Invalid Request"); },
  get invalid_redirect_uri() { return translateUi("Invalid Redirect URI"); },
  get not_found() { return translateUi("Client Not Found"); },
  get bad_request() { return translateUi("Bad Request"); },
  get pkce_verification_failed() { return translateUi("PKCE Verification Failed"); },
  get invalid_scope() { return translateUi("Invalid Scope"); },
  get consent_required() { return translateUi("Consent Required"); },
  get login_required() { return translateUi("Login Required"); },
  get required_service_not_connected() { return translateUi("Connect a Required Service"); },
};

// Query strings carry identifiers only. Public copy comes from this allowlist.
const ERROR_MESSAGES = new Map<string, () => string>([
  ["invalid_request", () => translateUi("The authorization request is invalid.")],
  ["invalid_redirect_uri", () => translateUi("Contact the application developer to verify its registered redirect URI.")],
  ["not_found", () => translateUi("Confirm you are using the correct application and restart authorization.")],
  ["bad_request", () => translateUi("Restart authorization from the application and try again.")],
  ["validation_error", () => translateUi("Restart authorization from the application and try again.")],
  ["unauthorized", () => translateUi("Sign in and retry authorization.")],
  ["authentication_failed", () => translateUi("Sign in and retry authorization.")],
  ["login_required", () => translateUi("Sign in and retry authorization.")],
  ["forbidden", () => translateUi("Use an account with access to the requested application or service.")],
  ["mfa_required", () => translateUi("Complete multi-factor authentication and restart authorization.")],
  ["mfa_step_up_required", () => translateUi("Complete multi-factor authentication and restart authorization.")],
  ["invalid_scope", () => translateUi("The requested scope is invalid. Contact the application developer.")],
  ["invalid_target", () => translateUi("Use an account with access to the requested application or service.")],
  ["pkce_verification_failed", () => translateUi("PKCE verification failed. Restart authorization.")],
  ["consent_required", () => translateUi("Restart authorization and review the requested permissions.")],
  ["conflict", () => translateUi("Your authorization details changed. Start a new authorization request.")],
  ["social_auth_deactivated", () => translateUi("Contact your administrator to restore account access before retrying.")],
  ["required_service_not_connected", () => translateUi("Connect the required service, then retry authorization.")],
  ["oauth_authority_unavailable", () => translateUi("Authorization is temporarily unavailable. Try again shortly.")],
  ["rate_limited", () => translateUi("Wait a moment and retry authorization.")],
]);

export function OAuthErrorPage() {
  useUiTranslation();
  useApplyTheme();
  const navigate = useNavigate();
  const search = new URLSearchParams(window.location.search);
  const requestedCode = search.get("code") ?? "unknown_error";
  const code = ERROR_MESSAGES.has(requestedCode)
    ? requestedCode
    : "unknown_error";
  const message = ERROR_MESSAGES.get(code)?.()
    ?? translateUi("An unexpected error occurred during authorization.");
  const requestedSlug = search.get("service_slug") ?? "";
  const serviceSlug = /^[a-z0-9_-]+$/.test(requestedSlug) ? requestedSlug : "";
  const isMissingRequiredService =
    code === "required_service_not_connected" && serviceSlug.length > 0;

  const title = Object.prototype.hasOwnProperty.call(ERROR_LABELS, code)
    ? ERROR_LABELS[code]
    : translateUi("Authorization Error");
  const connectServiceUrl = `/keys?tab=services&slug=${encodeURIComponent(serviceSlug)}`;

  return (
    <div
      className="flex min-h-dvh flex-col items-center justify-center bg-background p-4"
      style={{
        paddingTop: "max(1rem, var(--sat))",
        paddingBottom: "max(1rem, var(--sab))",
      }}
    >
      <div className="flex w-full max-w-[460px] flex-col items-center gap-8">
        <div className="flex items-center">
          <NyxidLogo className="h-9 w-auto" />
        </div>

        <Card className="w-full">
          <CardHeader className="space-y-3">
            <div className="flex h-8 w-8 items-center justify-center rounded-md bg-destructive/10">
              {isMissingRequiredService ? (
                <ServiceIcon slug={serviceSlug} size="xs" />
              ) : (
                <ShieldAlert className="h-4 w-4 text-destructive" />
              )}
            </div>
            <CardTitle>{title}</CardTitle>
          </CardHeader>
          <CardContent className="space-y-4">
            <p className="text-14 text-muted-foreground">
              {message}
            </p>
            {isMissingRequiredService && (
              <div className="flex items-center gap-3 rounded-lg border border-border bg-muted px-3 py-3">
                <ServiceIcon slug={serviceSlug} size="md" />
                <div className="min-w-0">
                  <p className="truncate text-13 text-text-tertiary">
                    {serviceSlug}
                  </p>
                </div>
              </div>
            )}
            <div className="rounded-lg border border-border bg-muted px-3 py-2">
              <p className="text-13 text-text-tertiary">{translateUi("Error code")}</p>
              <p className="text-13 text-foreground">{code}</p>
            </div>
            {isMissingRequiredService ? (
              <div className="flex flex-col-reverse gap-2 pt-2 sm:flex-row sm:justify-end">
                <Button
                  variant="outline"
                  onClick={() => window.history.back()}
                  className="w-full sm:w-auto"
                >
                  <RotateCcw />{translateUi("Retry authorization")}</Button>
                <Button asChild variant="primary" className="w-full sm:w-auto">
                  <a
                    href={connectServiceUrl}
                    target="_blank"
                    rel="noreferrer"
                  >{translateUi("Connect service")}<ExternalLink />
                  </a>
                </Button>
              </div>
            ) : (
              <div className="flex justify-end gap-3 pt-2">
                <Button variant="outline" onClick={() => window.history.back()}>{translateUi("Go Back")}</Button>
                <Button onClick={() => void navigate({ to: "/dashboard" })}>{translateUi("Home")}</Button>
              </div>
            )}
          </CardContent>
        </Card>

        <p className="text-center text-13 text-text-tertiary">{translateUi("If this issue persists, contact the application developer.")}</p>
      </div>
    </div>
  );
}
