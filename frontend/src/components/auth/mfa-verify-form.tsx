import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import type { Control } from "react-hook-form";
import { useRef, useEffect, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { useNavigate } from "@tanstack/react-router";
import { mfaLoginSchema, type MfaVerifyFormData } from "@/schemas/auth";
import { useMfaVerify } from "@/hooks/use-auth";
import { useAuthStore } from "@/stores/auth-store";
import { apiClient, ApiError } from "@/lib/api-client";
import { resolveTrustedAuthReturnTo } from "@/lib/return-url";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { AssistantButton } from "@/components/assistant/ui/button";
import { ASSISTANT_FIELD } from "@/components/assistant/grant-pills";
import { useLoginAppearance } from "./signin-look";
import { AlertTriangle, ShieldCheck } from "lucide-react";

interface MfaVerifyFormProps {
  readonly returnTo?: string;
  readonly cookieChallenge?: boolean;
}

export function MfaVerifyForm({ returnTo, cookieChallenge = false }: MfaVerifyFormProps) {
  useUiTranslation();
  const navigate = useNavigate();
  const verifyMutation = useMfaVerify();
  const mfaToken = useAuthStore((s) => s.mfaToken);
  const clearMfaState = useAuthStore((s) => s.clearMfaState);
  const codeInputRef = useRef<HTMLInputElement>(null);
  const [recoveryMode, setRecoveryMode] = useState(false);

  const form = useAppForm<MfaVerifyFormData>({
    resolver: zodResolver(mfaLoginSchema),
    defaultValues: {
      code: "",
    },
  });

  useEffect(() => {
    codeInputRef.current?.focus();
  }, []);

  async function onSubmit(data: MfaVerifyFormData) {
    if (!cookieChallenge && !mfaToken) return;
    try {
      await verifyMutation.mutateAsync({
        code: data.code,
        ...(!cookieChallenge && mfaToken ? { mfa_token: mfaToken } : {}),
      });
      const trustedReturnTo = resolveTrustedAuthReturnTo(returnTo);
      if (trustedReturnTo) {
        window.location.assign(trustedReturnTo);
        return;
      }
      void navigate({ to: "/assistant" as string });
    } catch (error) {
      if (error instanceof ApiError) {
        const details = error.errorResponse.details;
        if (details && typeof details === "object" && "reason" in details && details.reason === "mfa_challenge_expired") {
          clearMfaState();
          const params = new URLSearchParams({ mfa: "expired" });
          const trustedReturnTo = resolveTrustedAuthReturnTo(returnTo);
          if (trustedReturnTo) params.set("return_to", trustedReturnTo);
          window.location.assign(`/login?${params}`);
          return;
        }
        form.setError("root", { message: error.message });
      } else {
        form.setError("root", {
          message: "Verification failed. Please try again.",
        });
      }
    }
  }

  async function handleCancel() {
    if (cookieChallenge) {
      try {
        await apiClient("/auth/mfa/cancel", { method: "POST" });
      } catch {
        form.setError("root", { message: "Could not cancel verification. Please try again." });
        return;
      }
    }
    clearMfaState();
    if (cookieChallenge) {
      const params = new URLSearchParams();
      const trustedReturnTo = resolveTrustedAuthReturnTo(returnTo);
      if (trustedReturnTo) params.set("return_to", trustedReturnTo);
      window.location.assign(`/login${params.size ? `?${params}` : ""}`);
    }
  }

  return (
    <div className="space-y-[calc(var(--signin-gap,16px)+8px)]">
      <div className="flex flex-col items-center gap-2 text-center">
        <div className="mb-1 flex size-12 items-center justify-center rounded-[14px] bg-lilac-soft">
          <ShieldCheck className="size-[22px] text-violet-deep" aria-hidden="true" />
        </div>
        <h1 className="type-assistant-dialog-title">{translateUi("MFA verification")}</h1>
        <p className="type-body text-muted-foreground">
          {verifyMutation.sessionConfirmationPending
            ? translateUi("Verification was submitted. Confirm your session to continue.")
            : cookieChallenge
              ? translateUi("Your social sign-in needs one more verification step.")
              : translateUi("Enter your authenticator code or a single-use recovery code")}
        </p>
      </div>

      <Form {...form}>
        <form onSubmit={form.handleSubmit(onSubmit)} className="flex flex-col gap-[var(--signin-gap,16px)]">
          {form.formState.errors.root && (
            <div
              role="alert"
              className="flex items-start gap-2.5 rounded-[12px] bg-stop-soft px-3.5 py-2.5 type-body text-stop"
            >
              <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
              <span className="min-w-0">{form.formState.errors.root.message}</span>
            </div>
          )}

          <MfaCodeFields
            control={form.control}
            recoveryMode={recoveryMode}
            onToggleRecovery={() => setRecoveryMode((value) => !value)}
            disabled={verifyMutation.sessionConfirmationPending}
            inputRef={codeInputRef}
          />

          <div className="flex flex-col gap-2">
            <AssistantButton
              type="submit"
              className="w-full"
              isLoading={verifyMutation.isPending}
            >
              {verifyMutation.sessionConfirmationPending ? translateUi("Retry session check") : translateUi("Verify")}
            </AssistantButton>
            <AssistantButton
              variant="quiet"
              size="default"
              className="w-full"
              onClick={handleCancel}
            >{translateUi("Back to Login")}</AssistantButton>
          </div>
        </form>
      </Form>
    </div>
  );
}

/** Shared authenticator/recovery input for sign-in and current-session step-up. */
export function MfaCodeFields({
  control,
  recoveryMode,
  onToggleRecovery,
  disabled = false,
  inputRef,
  appearance: own,
}: {
  control: Control<MfaVerifyFormData>;
  recoveryMode: boolean;
  onToggleRecovery: () => void;
  disabled?: boolean;
  inputRef?: React.Ref<HTMLInputElement>;
  /** "signin" is the sign-in pages' look (DESIGN.md "Sign-in pages"); step-up keeps the default. */
  appearance?: "default" | "signin";
}) {
  useUiTranslation();
  const signin = useLoginAppearance(own) === "signin";
  return (
    <>
      <FormField
        control={control}
        name="code"
        render={({ field }) => (
          <FormItem>
            <FormLabel data-label-size={signin ? "assistant" : undefined} className={signin ? "text-foreground" : undefined}>
              {recoveryMode ? translateUi("Recovery code") : translateUi("Authenticator code")}
            </FormLabel>
            <FormControl>
              {signin ? (
                <input
                  placeholder={recoveryMode ? translateUi("Paste a recovery code") : "000000"}
                  maxLength={32}
                  autoComplete="one-time-code"
                  inputMode={recoveryMode ? "text" : "numeric"}
                  disabled={disabled}
                  aria-label={
                    recoveryMode ? translateUi("Recovery code") : translateUi("Authenticator code")
                  }
                  className={`${ASSISTANT_FIELD} font-mono tracking-[0.04em]`}
                  {...field}
                  ref={inputRef ?? field.ref}
                />
              ) : (
              <Input
                placeholder={recoveryMode ? translateUi("Paste a recovery code") : "000000"}
                maxLength={32}
                autoComplete="one-time-code"
                inputMode={recoveryMode ? "text" : "numeric"}
                disabled={disabled}
                aria-label={
                  recoveryMode ? translateUi("Recovery code") : translateUi("Authenticator code")
                }
                className="min-w-0 font-mono text-14 tracking-normal sm:text-14"
                {...field}
                ref={inputRef ?? field.ref}
              />
              )}
            </FormControl>
            <FormMessage />
          </FormItem>
        )}
      />

      {signin ? (
        <div>
          <AssistantButton variant="text" className="-ml-[9px]" disabled={disabled} onClick={onToggleRecovery}>
            {recoveryMode ? translateUi("Use an authenticator code") : translateUi("Use a recovery code")}
          </AssistantButton>
        </div>
      ) : (
      <Button
        type="button"
        variant="link"
        className="h-auto p-0 text-14 unthemed:text-12"
        disabled={disabled}
        onClick={onToggleRecovery}
      >
        {recoveryMode ? translateUi("Use an authenticator code") : translateUi("Use a recovery code")}
      </Button>
      )}
    </>
  );
}
