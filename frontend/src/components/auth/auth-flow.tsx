import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState, useRef } from "react";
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
import { toast } from "sonner";
import { Mail } from "lucide-react";
import { usePublicConfig } from "@/hooks/use-public-config";
import { AUTH_PROVIDER_ICONS } from "@/components/auth/provider-icons";
import { LoginMethods } from "@/components/auth/login-methods";
import { beginSkillSetupSso } from "@/lib/assistant/skill-template-handoff";
import { LoginProviderRow } from "@/components/auth/login-provider-row";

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

  if (score <= 2) return { score, label: "Weak", color: "bg-destructive" };
  if (score <= 4) return { score, label: "Fair", color: "bg-warning" };
  return { score, label: "Strong", color: "bg-success" };
}

const INVITE_PATTERN = /^NYX-[A-Z0-9]{8,}$/;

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
}

export function AuthFlow({
  initialPanel = 0,
  returnTo,
  socialError,
  initialInviteCode,
  enableEmailLogin = false,
  allowAppHandoff = false,
}: AuthFlowProps) {
  useUiTranslation();
  const normalizedInitialInviteCode =
    initialInviteCode?.trim().toUpperCase() ?? "";
  const { data: publicConfig } = usePublicConfig({ refetchInterval: 30_000 });
  const inviteRequired = publicConfig?.invite_code_required ?? true;
  const emailAuthEnabled = publicConfig?.email_auth_enabled ?? false;

  const [panel, setPanel] = useState<AuthPanel>(
    initialPanel === 2 && !emailAuthEnabled ? 1 : initialPanel,
  );
  const [startingSocial, setStartingSocial] = useState(false);
  const [inviteError, setInviteError] = useState(false);
  const [fadeOpacity, setFadeOpacity] = useState(1);
  const fadingRef = useRef(false);
  const navigate = useNavigate();
  const isLogin = panel === 0;
  const showEmailForm = panel === 2;
  // Refs for focus after slide
  const loginEmailRef = useRef<HTMLInputElement>(null);
  const inviteInputRef = useRef<HTMLInputElement>(null);
  const nameInputRef = useRef<HTMLInputElement>(null);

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

    setTimeout(() => {
      if (target === 0) loginEmailRef.current?.focus();
      else if (target === 1) inviteInputRef.current?.focus();
      else nameInputRef.current?.focus();
    }, crossingLoginRegister ? FADE_MS * 2 + 50 : 350);
  }

  // -- Login submit --
  async function onLoginSubmit(data: LoginFormData) {
    try {
      const result = await loginMutation.mutateAsync(data);
      if (!result.mfaRequired) {
        const trustedReturnTo = resolveTrustedAuthReturnTo(returnTo);
        if (trustedReturnTo) {
          window.location.assign(trustedReturnTo);
          return;
        }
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
      });
      toast.info(translateUi(result.message || "Registration processed. Sign in to continue."));
      slideToPanel(0);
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
        beginSkillSetupSso(returnTo);
        openExternal(authorization_url);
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
    beginSkillSetupSso(returnTo);
    void openExternal(url);
  }

  return (
    <div
      className="overflow-hidden"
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
          <div className="mb-8">
            <h1 className="type-page-title tracking-tight" style={{ letterSpacing: "-0.03em" }}>{translateUi("Welcome back")}</h1>
            <p className="mt-1 text-15 text-muted-foreground">{translateUi("Sign in to your account")}</p>
          </div>

          {socialError && (
            <div
              role="alert"
              data-testid="social-error"
              className="mb-4 rounded-lg bg-destructive/10 p-3 text-14 text-destructive"
            >
              {translateUi(SOCIAL_ERROR_MESSAGES[socialError] ?? "Social sign-in failed. Please try again.")}
            </div>
          )}

          {publicConfig?.browser_sso_enabled && (
            <Button asChild variant="outline" className="mb-3 w-full">
              <a href={`/api/v1/auth/browser-sso/start${returnTo ? `?return_to=${encodeURIComponent(returnTo)}` : ""}`}>
                {translateUi("Continue with NyxID production")}
              </a>
            </Button>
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
              beginSkillSetupSso(returnTo);
              void openExternal(`${window.location.origin}/api/v1/auth/social/${provider}${qs ? `?${qs}` : ""}`);
            }}
          >
            <Form {...loginForm}>
              <form
                onSubmit={loginForm.handleSubmit(onLoginSubmit)}
                className="flex flex-col gap-4"
              >
                {loginForm.formState.errors.root && (
                  <div
                    role="alert"
                    className="rounded-lg bg-destructive/10 p-3 text-14 text-destructive"
                  >
                    {translateUi(loginForm.formState.errors.root.message ?? "")}
                  </div>
                )}

                <FormField
                  control={loginForm.control}
                  name="email"
                  render={({ field }) => (
                    <FormItem>
                      <FormLabel>{translateUi("Email")}</FormLabel>
                      <FormControl>
                        <Input
                          type="email"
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
                        <FormLabel>{translateUi("Password")}</FormLabel>
                        <Link
                          to={"/forgot-password" as string}
                          className="type-row-title text-nyx-secondary-400 hover:text-nyx-300"
                        >{translateUi("Forgot password?")}</Link>
                      </div>
                      <FormControl>
                        <Input
                          type="password"
                          placeholder={translateUi("Enter your password")}
                          autoComplete="current-password"
                          {...field}
                        />
                      </FormControl>
                      <FormMessage />
                    </FormItem>
                  )}
                />

                <Button
                  type="submit"
                  variant="primary"
                  className="mt-1 h-[44px] w-full text-14 shadow-[0_2px_12px_rgba(90,42,241,0.25)] hover:opacity-90 hover:shadow-[0_4px_20px_rgba(90,42,241,0.35)]"
                  isLoading={loginMutation.isPending}
                >{translateUi("Sign in")}</Button>
              </form>
            </Form>
          </LoginMethods>
        </div>
      ) : (
        /* ================================================================
           Register View (2-panel slider: methods → email form)
           ================================================================ */
        <div className="overflow-hidden">
        <div
          className="flex w-[200%] items-start transition-transform duration-300 ease-in-out"
          style={{ transform: showEmailForm ? "translateX(-50%)" : "translateX(0)" }}
        >
        {/* Register Panel 1 — Method Selection */}
        <div
          className={`w-1/2 shrink-0 transition-[visibility] duration-300 ${showEmailForm ? "invisible" : "visible"}`}
        >
          <div className="mb-8">
            <h1 className="type-page-title tracking-tight" style={{ letterSpacing: "-0.03em" }}>{translateUi("Create your account")}</h1>
            <p className="mt-1 text-15 text-muted-foreground">{translateUi("Start securing your digital identity")}</p>
          </div>

          {/* Step 1: Invite Code (only when invite gate is enabled) */}
          {inviteRequired && (
          <Form {...registerForm}>
            <div className="relative mb-6 pl-9">
              <div className="absolute left-[11px] top-7 bottom-[-12px] w-px bg-gradient-to-b from-nyx-500/10 to-transparent" />
              <div
                className={`absolute left-0 top-0 flex h-6 w-6 items-center justify-center rounded-full border type-secondary-strong transition-colors duration-300 ${
                  isInviteValid
                    ? "border-transparent nyx-gradient-vivid text-white"
                    : "border-nyx-500/15 bg-nyx-500/10 text-nyx-secondary-400"
                }`}
              >
                {isInviteValid ? (
                  <svg
                    width="12"
                    height="12"
                    viewBox="0 0 16 16"
                    fill="none"
                  >
                    <path
                      d="M3 8.5L6.5 12L13 4"
                      stroke="currentColor"
                      strokeWidth="2"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                ) : (
                  "1"
                )}
              </div>
              <p className="mb-3 type-card-title text-muted-foreground">{translateUi("Enter your invite code")}</p>
              <FormField
                control={registerForm.control}
                name="inviteCode"
                render={({ field }) => (
                  <FormItem>
                    <FormControl>
                      <Input
                        placeholder="NYX-XXXXXXXX"
                        autoComplete="off"
                        spellCheck={false}
                        className={`h-12 font-mono text-14 tracking-wider ${
                          isInviteValid
                            ? "border-success/40 shadow-[0_0_0_3px_rgba(52,211,153,0.08)]"
                            : ""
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
                <p className="mt-2 type-row-title text-destructive">{translateUi("An invite code is required to use NyxID at this time.")}</p>
              )}
              <p className="mt-2 text-13 text-muted-foreground">{translateUi("NyxID is in closed beta.")}{" "}
                <a
                  href="https://discord.gg/QMvcs8UQBW"
                  target="_blank"
                  rel="noopener noreferrer"
                  className="cursor-pointer font-medium text-nyx-secondary-400 hover:text-nyx-300"
                >{translateUi("Join our Discord")}</a>{" "}{translateUi("to request an invite code.")}</p>
            </div>
          </Form>
          )}

          {/* Step 2: Choose Method (unlabelled, like login, when invite not required) */}
          <div className={`relative ${inviteRequired ? "pl-9" : ""}`}>
            {inviteRequired && (
            <>
            <div className="absolute left-0 top-0 flex h-6 w-6 items-center justify-center rounded-full border border-nyx-500/15 bg-nyx-500/10 type-secondary-strong text-nyx-secondary-400">
              2
            </div>
            <p className="mb-3 type-card-title text-muted-foreground">{translateUi("Choose how to sign up")}</p>
            </>
            )}

            <div className="flex flex-col gap-2.5">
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
          <div className="mt-8 text-center text-15 text-muted-foreground">{translateUi("Already have an account?")}{" "}
            <button
              type="button"
              onClick={() => slideToPanel(0)}
              className="cursor-pointer font-medium text-foreground underline underline-offset-2 hover:text-nyx-secondary-400"
            >{translateUi("Sign in")}</button>
          </div>
        </div>

        {/* Register Panel 2 — Email Registration */}
        <div
          className={`w-1/2 shrink-0 transition-[visibility] duration-300 ${showEmailForm ? "visible" : "invisible"}`}
          onKeyDown={(e) => {
            if (e.key === "Escape") slideToPanel(1);
          }}
        >
          {/* Header with back button */}
          <div className="mb-6 flex items-center gap-3">
            <button
              type="button"
              onClick={() => slideToPanel(1)}
              className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-border bg-transparent text-muted-foreground transition-colors duration-300 hover:border-border/80 hover:bg-overlay hover:text-foreground"
              aria-label={translateUi("Back to sign-up methods")}
            >
              <svg
                className="h-4 w-4"
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d="M10 3L5 8l5 5" />
              </svg>
            </button>
            <div>
              <h2 className="type-card-title tracking-tight">{translateUi("Email registration")}</h2>
              <p className="text-13 text-muted-foreground">{translateUi("Create your account with email and password")}</p>
            </div>
          </div>

          {/* Invite code mirror (only when invite gate is enabled) */}
          {inviteRequired && (
          <div className="mb-5 flex items-center gap-2.5 rounded-lg border border-nyx-500/10 bg-nyx-500/10 px-3.5 py-2.5">
            <svg
              className="h-3.5 w-3.5 shrink-0 text-nyx-secondary-400"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="3" y="7" width="10" height="7" rx="1.5" />
              <path d="M5 7V5a3 3 0 016 0v2" />
            </svg>
            <span className="font-mono type-card-title tracking-wider text-nyx-secondary-400">
              {inviteCode.trim().toUpperCase() || "NYX-XXXXXXXX"}
            </span>
            <button
              type="button"
              onClick={() => slideToPanel(1)}
              className="ml-auto border-0 bg-transparent type-secondary-emphasis text-muted-foreground transition-colors duration-300 hover:text-foreground"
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
              className="flex flex-col gap-3.5"
            >
              {registerForm.formState.errors.root && (
                <div
                  role="alert"
                  className="rounded-lg bg-destructive/10 p-3 text-14 text-destructive"
                >
                  {registerForm.formState.errors.root.message}
                </div>
              )}

              <FormField
                control={registerForm.control}
                name="name"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Full Name")}</FormLabel>
                    <FormControl>
                      <Input
                        placeholder={translateUi("John Doe")}
                        autoComplete="name"
                        className="h-[42px] text-14"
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
                    <FormLabel>{translateUi("Email")}</FormLabel>
                    <FormControl>
                      <Input
                        type="email"
                        placeholder={translateUi("you@example.com")}
                        autoComplete="email"
                        className="h-[42px] text-14"
                        {...field}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />

              <FormField
                control={registerForm.control}
                name="password"
                render={({ field }) => (
                  <FormItem>
                    <FormLabel>{translateUi("Password")}</FormLabel>
                    <FormControl>
                      <Input
                        type="password"
                        placeholder={translateUi("Min 8 characters")}
                        autoComplete="new-password"
                        className="h-[42px] text-14"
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
                                  : "bg-overlay-strong"
                              }`}
                            />
                          ))}
                        </div>
                        <p className="text-13 text-muted-foreground">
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
                    <FormLabel>{translateUi("Confirm Password")}</FormLabel>
                    <FormControl>
                      <Input
                        type="password"
                        placeholder={translateUi("Re-enter your password")}
                        autoComplete="new-password"
                        className="h-[42px] text-14"
                        {...field}
                      />
                    </FormControl>
                    <FormMessage />
                  </FormItem>
                )}
              />

              <Button
                type="submit"
                variant="primary"
                className="mt-1 h-[44px] w-full text-14 shadow-[0_2px_12px_rgba(90,42,241,0.25)] hover:opacity-90 hover:shadow-[0_4px_20px_rgba(90,42,241,0.35)]"
                isLoading={registerMutation.isPending}
              >{translateUi("Create Account")}</Button>
            </form>
          </Form>

          {/* Footer */}
          <div className="mt-8 text-center text-15 text-muted-foreground">{translateUi("Already have an account?")}{" "}
            <button
              type="button"
              onClick={() => slideToPanel(0)}
              className="cursor-pointer font-medium text-foreground underline underline-offset-2 hover:text-nyx-secondary-400"
            >{translateUi("Sign in")}</button>
          </div>
        </div>
        </div>
        </div>
      )}
    </div>
  );
}
