import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { api, ApiError } from "@/lib/api-client";
import { ResendVerification } from "@/components/auth/resend-verification";

export function VerifyEmailPage() {
  useUiTranslation();
  const [{ token, fromMobile }] = useState(() => {
    const params = new URLSearchParams(window.location.hash.slice(1));
    const tokens = params.getAll("token");
    return {
      token: tokens.length === 1 && /^[a-f0-9]{64}$/.test(tokens[0] ?? "") ? tokens[0] : undefined,
      fromMobile: params.get("from") === "mobile",
    };
  });
  const [status, setStatus] = useState<"ready" | "pending" | "verified" | "invalid" | "retry">(
    token ? "ready" : "invalid",
  );
  const submitting = useRef(false);

  async function verify() {
    if (!token || submitting.current) return;
    submitting.current = true;
    setStatus("pending");
    try {
      await api.post("/auth/verify-email", { token });
      window.history.replaceState(window.history.state, "", window.location.pathname);
      setStatus("verified");
    } catch (error) {
      setStatus(error instanceof ApiError && [400, 404].includes(error.status) ? "invalid" : "retry");
    } finally {
      submitting.current = false;
    }
  }

  return (
    <div className="space-y-4">
      <h1 className="type-section-heading text-foreground">{translateUi("Verify your email address")}</h1>
      {status === "verified" ? (
        <p role="status" className="type-body text-muted-foreground">
          {translateUi("Email verified. You can now sign in.")}
        </p>
      ) : status === "invalid" ? (
        <p role="alert" className="type-body text-destructive">
          {translateUi("This link is invalid, expired, or already used. If you verified your email earlier, sign in to continue.")}
        </p>
      ) : (
        <>
          {status === "retry" && (
            <p role="alert" className="type-body text-destructive">
              {translateUi("Email verification is temporarily unavailable. Please try again in a minute.")}
            </p>
          )}
          <Button className="w-full" disabled={status === "pending"} onClick={() => void verify()}>
            {translateUi("Verify email")}
          </Button>
        </>
      )}
      {status === "verified" && fromMobile && (
        <Button asChild className="w-full">
          <a href="nyxid://auth/registration-return">{translateUi("Return to the NyxID app")}</a>
        </Button>
      )}
      {(status === "verified" || status === "invalid") && (
        <Button asChild variant={fromMobile && status === "verified" ? "outline" : "default"} className="w-full">
          <a href="/login?enable_email=true">{translateUi("Sign in")}</a>
        </Button>
      )}
      {status === "invalid" && <ResendVerification fromMobile={fromMobile} />}
    </div>
  );
}
