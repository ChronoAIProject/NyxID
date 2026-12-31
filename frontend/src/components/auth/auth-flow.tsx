import { useUiTranslation } from "@/i18n/use-ui-translation";
import { ResendVerification } from "./resend-verification";
import { translateUi } from "@/i18n/use-ui-translation";
import { useEffect, useState, useRef } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { useNavigate, Link } from "@tanstack/react-router";
import {
  loginSchema,
  type LoginFormData,
  registerSchema,
  type RegisterFormData,
} from "@/schemas/auth";
import { useLogin, useRegister } from "@/hooks/use-auth";
import { api, ApiError } from "@/lib/api-client";
import { openExternal } from "@/lib/navigation";
import { returnOfferId } from "@/lib/credit-offer-url";
import { authDestination, resumeAuthReturnTo } from "@/lib/return-url";
import {
  useAppForm,
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { AssistantButton } from "@/components/assistant/ui/button";
import { ASSISTANT_FIELD } from "@/components/assistant/grant-pills";
import { toast } from "sonner";
import { AlertTriangle, ArrowLeft, Check, Lock, Mail } from "lucide-react";
import { usePublicConfig } from "@/hooks/use-public-config";
import { AUTH_PROVIDER_ICONS } from "@/components/auth/provider-icons";
import { LoginMethods } from "@/components/auth/login-methods";
import { LoginProviderRow, SIGNIN_LIST_CLASS } from "@/components/auth/login-provider-row";
import { useLoginAppearance } from "@/components/auth/signin-look";
import { beginSkillSetupSso } from "@/lib/assistant/skill-template-handoff";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function getPasswordStrength(password: string): {
  score: number;
  label: string;
  color: string;
} {
  let score = 0;
  if (password.length >= 8) score += 1;
  if (password.length >= 12) score += 1;
  if (/[A-Z]/.test(password)) score += 1;
  if (/[a-z]/.test(password)) score += 1;
  if (/[0-9]/.test(password)) score += 1;
  if (/[^A-Za-z0-9]/.test(password)) score += 1;

  if (score <= 2) return { score, label: "Weak", color: "bg-stop" };
  if (score <= 4) return { score, label: "Fair", color: "bg-ask-dot" };
  return { score, label: "Strong", color: "bg-done" };
}

const INVITE_PATTERN = /^NYX-[A-Z0-9]{8,}$/;

// Sign-in pages (DESIGN.md "Sign-in pages"): the New agent window's calm form language.
const FIELD = ASSISTANT_FIELD;
const FIELD_LABEL_CLASS = "text-foreground";
const NOTICE_CLASS = "flex items-start gap-2.5 rounded-[12px] bg-stop-soft px-3.5 py-2.5 type-body text-stop";
const TEXT_LINK_CLASS =
  "-mr-[9px] inline-flex h-7 items-center rounded-lg px-[9px] type-secondary-emphasis text-muted-foreground transition-colors duration-150 hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep";
const INLINE_LINK_CLASS =
  "cursor-pointer font-medium text-foreground underline decoration-line-strong underline-offset-[3px] hover:decoration-current";

function Notice({ children, testId }: { readonly children: React.ReactNode; readonly testId?: string }) {
  return (
    <div role="alert" data-testid={testId} className={NOTICE_CLASS}>
      <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
      <span className="min-w-0">{children}</span>
    </div>
  );
}

/** Map backend social-auth error keys to user-friendly messages. */
const SOCIAL_ERROR_MESSAGES: Record<string, string> = {
  social_auth_conflict:
    "This social account is already linked elsewhere. Please use your original sign-in method or contact support.",
  social_auth_no_email:
    "Your provider did not share a verified email address. Verify an email address in your provider settings and allow NyxID to read it, then try again.",
  social_auth_deactivated:
    "Your account has been deactivated. Please contact support for assistance.",
  social_auth_registration_closed:
    "To create a NyxID account, choose Sign up, enter your invite code, and select your sign-in provider.",
  social_auth_failed: "Social sign-in failed. Please try again.",
  social_auth_exchange:
    "Social sign-in failed due to a temporary error. Please try again.",
  invite_code_invalid: "Invalid invite code",
  invite_code_deactivated: "Invite code has been deactivated",
  invite_code_exhausted: "Invite code has been used up",
  invite_code_already_redeemed:
    "This invite code has already been redeemed with this account.",
};

// Social provider rows for the register methods panel (same rows as login)
const REGISTER_PROVIDERS = [
  {
    id: "google",
    label: "Continue with Google",
    icon: AUTH_PROVIDER_ICONS.google,
  },
  {
    id: "github",
    label: "Continue with GitHub",
    icon: AUTH_PROVIDER_ICONS.github,
  },
  {
    id: "apple",
    label: "Continue with Apple",
    icon: AUTH_PROVIDER_ICONS.apple,
  },
] as const;

// ---------------------------------------------------------------------------
// Component
// ---------------------------------------------------------------------------

type AuthPanel = 0 | 1 | 2;

interface AuthFlowProps {
  readonly initialPanel?: AuthPanel;
  readonly returnTo?: string;
  readonly socialError?: string;
  readonly initialInviteCode?: string;
  readonly enableEmailLogin?: boolean;
  readonly allowAppHandoff?: boolean;
  readonly fromMobile?: boolean;
}

export function AuthFlow({
  initialPanel = 0,
  returnTo,
  socialError,
  initialInviteCode,
  enableEmailLogin = false,
  allowAppHandoff = false,
  fromMobile = false,
}: AuthFlowProps) {
  useUiTranslation();
  const offerId = returnOfferId(returnTo);
  const normalizedInitialInviteCode =
    initialInviteCode?.trim().toUpperCase() ?? "";
  const signinLook = useLoginAppearance() === "signin";
  const { data: publicConfig } = usePublicConfig({ refetchInterval: 30_000 });
  const inviteRequired = publicConfig?.invite_code_required ?? true;
  const emailAuthEnabled = publicConfig?.email_auth_enabled ?? false;
  const review = authDestination(returnTo)?.review;

  function startProvider(url: string) {
    beginSkillSetupSso(returnTo);
    if (review) window.location.replace(url);
    else openExternal(url);
  }

  const [panel, setPanel] = useState<AuthPanel>(
    initialPanel === 2 && !emailAuthEnabled ? 1 : initialPanel,
  );
  const [startingSocial, setStartingSocial] = useState(false);
  const [inviteError, setInviteError] = useState(false);
  const [checkInbox, setCheckInbox] = useState(false);
  const [fadeOpacity, setFadeOpacity] = useState(1);
  const fadingRef = useRef(false);
  const navigate = useNavigate();
  const isLogin = panel === 0;
  const showEmailForm = panel === 2;
  // Refs for focus after slide
  const loginEmailRef = useRef<HTMLInputElement>(null);
  const inviteInputRef = useRef<HTMLInputElement>(null);
  const nameInputRef = useRef<HTMLInputElement>(null);
  const focusTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(focusTimer.current), []);

  // -- Forms --
  const loginForm = useAppForm<LoginFormData>({
    resolver: zodResolver(loginSchema),
    defaultValues: { email: "", password: "" },
  });

  const registerForm = useAppForm<RegisterFormData>({
    resolver: zodResolver(registerSchema),
    defaultValues: {
      inviteCode: normalizedInitialInviteCode,
      name: "",
      email: "",
      password: "",
      confirmPassword: "",
    },
  });

  // -- Mutations --
  const loginMutation = useLogin();
  const registerMutation = useRegister();

  // -- Watched values --
  const inviteCode = registerForm.watch("inviteCode");
  const regPassword = registerForm.watch("password");
  const strength = getPasswordStrength(regPassword);
  const isInviteValid = INVITE_PATTERN.test(inviteCode.trim().toUpperCase());

  // Hide social providers whose backend credentials are not configured.
  // While publicConfig is loading, render none rather than flashing buttons
  // that may immediately disappear once the config arrives.
  const enabledProviders = publicConfig
    ? REGISTER_PROVIDERS.filter((p) => publicConfig.social_providers.includes(p.id))
    : [...REGISTER_PROVIDERS];

  // -- Slide helpers --
  const FADE_MS = 200;

  function slideToPanel(target: AuthPanel) {
    const currentIsLogin = panel === 0;
    const targetIsLogin = target === 0;
    const crossingLoginRegister = currentIsLogin !== targetIsLogin;

    if (crossingLoginRegister && !fadingRef.current) {
      // Sequential fade: out → swap → in
      fadingRef.current = true;
      setFadeOpacity(0);
      setTimeout(() => {
        setPanel(target);
        const path = target === 0 ? "/login" : "/register";
        const nextParams = new URLSearchParams();
        if (returnTo) nextParams.set("return_to", returnTo);
        if (initialInviteCode) nextParams.set("code", initialInviteCode);
        if (target === 0 && enableEmailLogin) nextParams.set("enable_email", "true");
        const qs = nextParams.toString();
        window.history.replaceState(
          null,
          "",
          `${path}${qs ? `?${qs}` : ""}`,
        );
        // Small delay for React to render new content before fading in
        requestAnimationFrame(() => {
          setFadeOpacity(1);
          fadingRef.current = false;
        });
      }, FADE_MS);
    } else if (!crossingLoginRegister) {
      // Same view (register methods ↔ email form): instant panel switch
      setPanel(target);
    }

    const focusedBefore = document.activeElement;
    clearTimeout(focusTimer.current);
    focusTimer.current = setTimeout(() => {
      // Someone who already moved to another field keeps the focus there.
      // Otherwise the rest of a password lands in the readable email field.
      const focused = document.activeElement;
      if (focused !== focusedBefore && focused !== document.body) return;
      if (target === 0) loginEmailRef.current?.focus();
      else if (target === 1) inviteInputRef.current?.focus();
      else nameInputRef.current?.focus();
    }, crossingLoginRegister ? FADE_MS * 2 + 50 : 350);
  }

  // -- Login submit --
  async function onLoginSubmit(data: LoginFormData) {
    try {
      const result = await loginMutation.mutateAsync(data);
      if (!result.mfaRequired && !resumeAuthReturnTo(returnTo)) {
        void navigate({ to: "/assistant" as string });
      }
    } catch (error) {
      if (error instanceof ApiError) {
        loginForm.setError("root", { message: error.message });
      } else {
        loginForm.setError("root", {
          message: "An unexpected error occurred. Please try again.",
        });
      }
    }
  }

  // -- Register submit --
  async function onRegisterSubmit(data: RegisterFormData) {
    try {
      const result = await registerMutation.mutateAsync({
        display_name: data.name,
        email: data.email,
        password: data.password,
        invite_code: data.inviteCode,
        ...(fromMobile ? { from_mobile: true } : {}),
        ...(offerId && { offer_id: offerId }),
      });
      setCheckInbox(result.email_verification_enabled === true);
      if (!result.email_verification_enabled) {
        toast.info(translateUi(result.message || "Registration processed. Sign in to continue."));
      }
      if (offerId && result.email_verification_enabled) setPanel(0);
      else slideToPanel(0);
    } catch (error) {
      if (error instanceof ApiError) {
        registerForm.setError("root", { message: error.message });
      } else {
        registerForm.setError("root", {
          message: "An unexpected error occurred. Please try again.",
        });
      }
    }
  }

  // -- Invite code gate for Step 2 --
  function requireInviteCode(): boolean {
    if (!inviteRequired) return true;
    const code = inviteCode.trim();
    if (!code) {
      setInviteError(true);
      inviteInputRef.current?.focus();
      return false;
    }
    setInviteError(false);
    return true;
  }

  // -- Register social login (passes invite code) --
  async function handleRegisterSocialLogin(providerId: string) {
    if (startingSocial || !requireInviteCode()) return;
    const code = inviteCode.trim().toUpperCase();
    if (code) {
      setStartingSocial(true);
      try {
        const { authorization_url } = await api.post<{ authorization_url: string }>(
          `/auth/social/${encodeURIComponent(providerId)}`,
          { invite_code: code, return_to: returnTo },
        );
        startProvider(authorization_url);
        return;
      } catch (error) {
        if (!(error instanceof ApiError) || (error.status !== 404 && error.status !== 405)) {
          toast.error(translateUi("Social sign-in failed. Please try again."));
          return;
        }
      } finally {
        setStartingSocial(false);
      }
    }
    const params = new URLSearchParams();
    if (returnTo) params.set("return_to", returnTo);
    if (code) params.set("invite_code", code);
    const qs = params.toString();
    const url = `${window.location.origin}/api/v1/auth/social/${encodeURIComponent(providerId)}${qs ? `?${qs}` : ""}`;
    startProvider(url);
  }

  return (
    // Never clips: a focused link's outline reaches past the form's edge.
    <div
      style={{
        opacity: fadeOpacity,
        transition: `opacity ${FADE_MS}ms ease-in-out`,
      }}
    >
      {isLogin ? (
        /* ================================================================
           Login View
           ================================================================ */
        <div>
          <div className="mb-[var(--signin-head,28px)]">
            <h1 className="type-assistant-dialog-title">{translateUi("Welcome back")}</h1>
            <p className="mt-2 type-assistant-intro text-muted-foreground">{translateUi("Sign in to your account")}</p>
          </div>

          {checkInbox && (
            <div className="mb-4 space-y-3">
              <p role="status" className="rounded-lg bg-overlay p-3 type-body text-foreground">
                {translateUi("If a new account was created, check your inbox for a verification link.")}
              </p>
              <ResendVerification key={registerForm.getValues("email")}
                email={registerForm.getValues("email")} fromMobile={fromMobile} offerId={offerId} />
            </div>
          )}

          {socialError && (
            <div className="mb-4">
              <Notice testId="social-error">
                {translateUi(SOCIAL_ERROR_MESSAGES[socialError] ?? "Social sign-in failed. Please try again.")}
              </Notice>
            </div>
          )}

          {publicConfig?.browser_sso_enabled && (
            <AssistantButton asChild variant="quiet" className="mb-3 w-full">
              <a href={`/api/v1/auth/browser-sso/start${returnTo ? `?return_to=${encodeURIComponent(returnTo)}` : ""}`}
                onClick={review ? event => {
                  event.preventDefault();
                  window.location.replace(event.currentTarget.href);
                } : undefined}>
                {translateUi("Continue with NyxID production")}
              </a>
            </AssistantButton>
          )}

          <LoginMethods
            allowAppHandoff={allowAppHandoff}
            enableEmailLogin={enableEmailLogin}
            returnTo={returnTo}
            disabled={loginMutation.isPending}
            onSignUp={() => slideToPanel(1)}
            onSocial={(provider) => {
              const params = new URLSearchParams();
              if (returnTo) params.set("return_to", returnTo);
              const qs = params.toString();
              startProvider(`${window.location.origin}/api/v1/auth/social/${provider}${qs ? `?${qs}` : ""}`);
            }}
          >
            <Form {...loginForm}>
              <form
                onSubmit={loginForm.handleSubmit(onLoginSubmit)}
                className="flex flex-col gap-[var(--signin-gap,16px)]"
              >
                {loginForm.formState.errors.root && (
                  <Notice>
                    {translateUi(loginForm.formState.errors.root.message ?? "")}
                  </Notice>
                )}

                <FormField
                  control={loginForm.control}
                  name="email"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Email")}</FormLabel>
                      <FormControl>
                        <input
                          type="email"
                          className={FIELD}
                          placeholder={translateUi("you@example.com")}
                          autoComplete="email"
                          {...field}
                          ref={(el) => {
                            field.ref(el);
                            (
                              loginEmailRef as React.MutableRefObject<HTMLInputElement | null>
                            ).current = el;
                          }}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />

                <FormField
                  control={loginForm.control}
                  name="password"
                  render={({ field }) => (
                    <FormItem>
                      <div className="flex items-center justify-between">
                        <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Password")}</FormLabel>
                        <Link
                          to={"/forgot-password" as string}
                          className={TEXT_LINK_CLASS}
                        >{translateUi("Forgot password?")}</Link>
                      </div>
                      <FormControl>
                        <input
                          type="password"
                          className={FIELD}
                          placeholder={translateUi("Enter your password")}
                          autoComplete="current-password"
                          {...field}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />

                <AssistantButton
                  type="submit"
                  className="mt-1 w-full"
                  isLoading={loginMutation.isPending}
                >{translateUi("Sign in")}</AssistantButton>
              </form>
            </Form>
          </LoginMethods>
        </div>
      ) : (
        /* ================================================================
           Register View (2-panel slider: methods → email form)
           ================================================================ */
        // The slider has to clip, so its box is 12px larger than the form on
        // every side (the panels and this padding take it back): focus outlines fit.
        <div className="-m-3 overflow-hidden py-3">
        <div
          className="flex w-[200%] items-start transition-transform duration-300 ease-in-out"
          style={{ transform: showEmailForm ? "translateX(-50%)" : "translateX(0)" }}
        >
        {/* Register Panel 1 — Method Selection */}
        <div
          className={`w-1/2 shrink-0 px-3 transition-[visibility] duration-300 ${showEmailForm ? "invisible" : "visible"}`}
        >
          <div className="mb-[var(--signin-head,28px)]">
            <h1 className="type-assistant-dialog-title">{translateUi("Create your account")}</h1>
            <p className="mt-2 type-assistant-intro text-muted-foreground">{translateUi("Start securing your digital identity")}</p>
          </div>

          {/* Step 1: Invite Code (only when invite gate is enabled) */}
          {inviteRequired && (
          <Form {...registerForm}>
            <div className="relative mb-[calc(var(--signin-gap,16px)+6px)] pl-9">
              <div
                className={`absolute left-0 top-0 flex size-6 items-center justify-center rounded-full type-secondary-strong tabular-nums transition-colors duration-200 ${
                  isInviteValid
                    ? "bg-done text-white"
                    : "bg-lilac-soft text-violet-deep"
                }`}
              >
                {isInviteValid ? <Check className="size-3" strokeWidth={2.6} aria-hidden="true" /> : "1"}
              </div>
              <p className="mb-2 type-assistant-row-title text-foreground">{translateUi("Enter your invite code")}</p>
              <FormField
                control={registerForm.control}
                name="inviteCode"
                render={({ field }) => (
                  <FormItem>
                    <FormControl>
                      <input
                        placeholder="NYX-XXXXXXXX"
                        autoComplete="off"
                        spellCheck={false}
                        className={`${FIELD} font-mono tracking-[0.04em] ${
                          isInviteValid ? "border-done/55" : ""
                        }`}
                        {...field}
                        ref={(el) => {
                          field.ref(el);
                          (
                            inviteInputRef as React.MutableRefObject<HTMLInputElement | null>
                          ).current = el;
                        }}
                        onChange={(e) => {
                          field.onChange(e.target.value.toUpperCase());
                          if (inviteError) setInviteError(false);
                        }}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              {inviteError && (
                <p className="mt-2 type-secondary text-stop">{translateUi("An invite code is required to use NyxID at this time.")}</p>
              )}
              <p className="mt-2 type-secondary text-faint">{translateUi("NyxID is in closed beta.")}{" "}
                <a
                  href="https://discord.gg/QMvcs8UQBW"
                  target="_blank"
                  rel="noopener noreferrer"
                  className="cursor-pointer font-medium text-violet-deep underline decoration-transparent underline-offset-[3px] hover:decoration-current"
                >{translateUi("Join our Discord")}</a>{" "}{translateUi("to request an invite code.")}</p>
            </div>
          </Form>
          )}

          {/* Step 2: Choose Method (unlabelled, like login, when invite not required) */}
          <div className={`relative ${inviteRequired ? "pl-9" : ""}`}>
            {inviteRequired && (
            <>
            <div className="absolute left-0 top-0 flex size-6 items-center justify-center rounded-full bg-lilac-soft type-secondary-strong tabular-nums text-violet-deep">
              2
            </div>
            <p className="mb-2 type-assistant-row-title text-foreground">{translateUi("Choose how to sign up")}</p>
            </>
            )}

            <div className={signinLook ? SIGNIN_LIST_CLASS : "flex flex-col gap-2.5"}>
              {enabledProviders.map((provider) => (
                <LoginProviderRow
                  key={provider.id}
                  icon={provider.icon}
                  label={provider.label}
                  disabled={startingSocial}
                  onClick={() => void handleRegisterSocialLogin(provider.id)}
                />
              ))}

              {emailAuthEnabled && (
                <LoginProviderRow
                  icon={<Mail className="h-4 w-4" />}
                  label={translateUi("Continue with Email")}
                  onClick={() => { if (requireInviteCode()) slideToPanel(2); }}
                />
              )}
            </div>
          </div>

          {/* Footer */}
          <div className="mt-[calc(var(--signin-gap,16px)+8px)] text-center type-body text-muted-foreground">{translateUi("Already have an account?")}{" "}
            <button
              type="button"
              onClick={() => slideToPanel(0)}
              className={INLINE_LINK_CLASS}
            >{translateUi("Sign in")}</button>
          </div>
        </div>

        {/* Register Panel 2 — Email Registration */}
        <div
          className={`w-1/2 shrink-0 px-3 transition-[visibility] duration-300 ${showEmailForm ? "visible" : "invisible"}`}
          onKeyDown={(e) => {
            if (e.key === "Escape") slideToPanel(1);
          }}
        >
          {/* Header with back button */}
          <div className="mb-[calc(var(--signin-gap,16px)+4px)] flex items-center gap-3">
            <button
              type="button"
              onClick={() => slideToPanel(1)}
              className="assistant-ui flex size-8 shrink-0 items-center justify-center rounded-lg border border-line-strong text-muted-foreground transition-colors duration-150 hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
              aria-label={translateUi("Back to sign-up methods")}
            >
              <ArrowLeft className="size-4" aria-hidden="true" />
            </button>
            <div>
              <h2 className="type-assistant-row-title">{translateUi("Email registration")}</h2>
              <p className="type-secondary text-faint">{translateUi("Create your account with email and password")}</p>
            </div>
          </div>

          {/* Invite code mirror (only when invite gate is enabled) */}
          {inviteRequired && (
          <div className="mb-[var(--signin-gap,16px)] flex items-center gap-2.5 rounded-[12px] bg-lilac-soft px-3 py-1.5 text-violet-deep">
            <Lock className="size-4 shrink-0" aria-hidden="true" />
            <span className="font-mono type-body-strong tracking-[0.06em]">
              {inviteCode.trim().toUpperCase() || "NYX-XXXXXXXX"}
            </span>
            <button
              type="button"
              onClick={() => slideToPanel(1)}
              className="assistant-ui -mr-1.5 ml-auto inline-flex h-7 items-center rounded-lg px-[9px] type-secondary-emphasis text-muted-foreground transition-colors duration-150 hover:bg-overlay hover:text-foreground"
            >{translateUi("Edit")}</button>
          </div>
          )}

          {/* Email registration form */}
          <Form {...registerForm}>
            <form
              onSubmit={
                // eslint-disable-next-line react-hooks/refs -- handleSubmit only invokes onRegisterSubmit on submit events, never during render
                registerForm.handleSubmit(onRegisterSubmit)
              }
              className="flex flex-col gap-[var(--signin-gap,16px)]"
            >
              {registerForm.formState.errors.root && (
                <Notice>{registerForm.formState.errors.root.message}</Notice>
              )}

              <FormField
                control={registerForm.control}
                name="name"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Full Name")}</FormLabel>
                    <FormControl>
                      <input
                        placeholder={translateUi("John Doe")}
                        autoComplete="name"
                        className={FIELD}
                        {...field}
                        ref={(el) => {
                          field.ref(el);
                          (
                            nameInputRef as React.MutableRefObject<HTMLInputElement | null>
                          ).current = el;
                        }}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />

              <FormField
                control={registerForm.control}
                name="email"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Email")}</FormLabel>
                    <FormControl>
                      <input
                        type="email"
                        placeholder={translateUi("you@example.com")}
                        autoComplete="email"
                        className={FIELD}
                        {...field}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />

              <div className="signin-pair">
              <FormField
                control={registerForm.control}
                name="password"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Password")}</FormLabel>
                    <FormControl>
                      <input
                        type="password"
                        placeholder={translateUi("Min 8 characters")}
                        autoComplete="new-password"
                        className={FIELD}
                        {...field}
                      />
                    </FormControl>
                    {regPassword.length > 0 && (
                      <div className="mt-1.5 space-y-0.5">
                        <div
                          className="flex gap-[3px]"
                          role="progressbar"
                          aria-valuenow={strength.score}
                          aria-valuemin={0}
                          aria-valuemax={6}
                          aria-label={translateUi("Password strength: {{value1}}", { value1: strength.label })}
                        >
                          {Array.from({ length: 6 }).map((_, i) => (
                            <div
                              key={`s-${String(i)}`}
                              className={`h-[2.5px] flex-1 rounded-full ${
                                i < strength.score
                                  ? strength.color
                                  : "bg-quiet"
                              }`}
                            />
                          ))}
                        </div>
                        <p className="type-secondary text-faint">
                          {strength.label}
                        </p>
                      </div>
                    )}
                    <FormMessage />
                  </FormItem>
                )}
              />

              <FormField
                control={registerForm.control}
                name="confirmPassword"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel data-label-size="assistant" className={FIELD_LABEL_CLASS}>{translateUi("Confirm Password")}</FormLabel>
                    <FormControl>
                      <input
                        type="password"
                        placeholder={translateUi("Re-enter your password")}
                        autoComplete="new-password"
                        className={FIELD}
                        {...field}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />
              </div>

              <AssistantButton
                type="submit"
                className="mt-1 w-full"
                isLoading={registerMutation.isPending}
              >{translateUi("Create Account")}</AssistantButton>
            </form>
          </Form>

          {/* Footer */}
          <div className="mt-[calc(var(--signin-gap,16px)+8px)] text-center type-body text-muted-foreground">{translateUi("Already have an account?")}{" "}
            <button
              type="button"
              onClick={() => slideToPanel(0)}
              className={INLINE_LINK_CLASS}
            >{translateUi("Sign in")}</button>
          </div>
        </div>
        </div>
        </div>
      )}
    </div>
  );
}
