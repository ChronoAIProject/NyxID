import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState, type ReactNode } from "react";
import { usePublicConfig } from "@/hooks/use-public-config";
import type { WebAuthDeviceTransport } from "@/hooks/use-auth-device";
import { Button } from "@/components/ui/button";
import { AssistantButton } from "@/components/assistant/ui/button";
import { AUTH_PROVIDER_ICONS } from "./provider-icons";
import {
  LoginProviderRow,
  SIGNIN_LIST_CLASS,
  SIGNIN_TILE_CLASS,
  type LoginAppearance,
} from "./login-provider-row";
import { useLoginAppearance } from "./signin-look";
import { WebDeviceLogin } from "./web-device-login";

export type LoginProvider = keyof typeof AUTH_PROVIDER_ICONS;
const PROVIDERS = [
  { id: "google", name: "Google" },
  { id: "github", name: "GitHub" },
  { id: "apple", name: "Apple" },
] as const;

export function LoginMethods({
  onSocial,
  onSignUp,
  returnTo,
  disabled = false,
  enableEmailLogin = false,
  allowAppHandoff = false,
  appTransport,
  onAppVerified,
  onAppOpenChange,
  appearance: own,
  children,
}: {
  onSocial: (provider: LoginProvider) => void;
  onSignUp?: () => void;
  returnTo?: string;
  disabled?: boolean;
  /** Display override for existing-account login; never enables registration. */
  enableEmailLogin?: boolean;
  allowAppHandoff?: boolean;
  appTransport?: WebAuthDeviceTransport;
  onAppVerified?: () => void;
  onAppOpenChange?: (open: boolean) => void;
  /** "signin" is the sign-in pages' look (DESIGN.md "Sign-in pages"); other screens keep the default. */
  appearance?: LoginAppearance;
  children?: ReactNode;
}) {
  useUiTranslation();
  const appearance = useLoginAppearance(own);
  const { data: config, isPending, isError, refetch } = usePublicConfig();
  const [appOpen, setAppOpen] = useState(false);
  const signin = appearance === "signin";
  const emailShown = Boolean(config?.email_auth_enabled || enableEmailLogin);
  const providers = PROVIDERS.filter(({ id }) => config?.social_providers?.includes(id));
  // With the email form on screen, the sign-in pages show Google, GitHub and Apple as one row of logos.
  const logoRow = signin && emailShown && !appOpen && providers.length > 1;

  const status = !appOpen && isPending && (
    <p role="status" className={signin ? "mb-4 type-secondary text-faint" : "text-14 unthemed:text-12 text-muted-foreground"}>{translateUi("Loading sign-in methods...")}</p>
  );
  const failure = !appOpen && isError && (
    <div className={signin ? "mb-4 space-y-2" : "space-y-2"}>
      <p role="alert" className={signin ? "type-body text-stop" : "text-14 unthemed:text-12 text-destructive"}>{translateUi("Could not load sign-in methods.")}</p>
      {signin ? (
        <AssistantButton variant="quiet" disabled={disabled} onClick={() => void refetch()}>{translateUi("Try again")}</AssistantButton>
      ) : (
        <Button
          type="button"
          disabled={disabled}
          onClick={() => void refetch()}
        >{translateUi("Try again")}</Button>
      )}
    </div>
  );

  return (
    <>
      {signin && status}
      {signin && failure}
      {logoRow && (
        <div className="mb-2 grid gap-2" style={{ gridTemplateColumns: `repeat(${providers.length}, minmax(0, 1fr))` }}>
          {providers.map(({ id, name }) => {
            const label = translateUi("Continue with {{value1}}", { value1: name });
            return (
              <button
                key={id}
                type="button"
                className={SIGNIN_TILE_CLASS}
                disabled={disabled}
                aria-label={label}
                title={label}
                onClick={() => onSocial(id)}
              >
                {AUTH_PROVIDER_ICONS[id]}
              </button>
            );
          })}
        </div>
      )}
      <div className={appOpen ? undefined : signin ? SIGNIN_LIST_CLASS : "flex flex-col gap-2.5"}>
        {!signin && status}
        {!signin && failure}
        {!appOpen && !logoRow &&
          providers.map(({ id, name }) => (
            <LoginProviderRow
              key={id}
              icon={AUTH_PROVIDER_ICONS[id]}
              label={translateUi("Continue with {{value1}}", { value1: name })}
              disabled={disabled}
              appearance={appearance}
              onClick={() => onSocial(id)}
            />
          ))}
        <WebDeviceLogin
          allowAppHandoff={allowAppHandoff}
          returnTo={returnTo}
          isOpen={appOpen}
          onOpenChange={(open) => {
            setAppOpen(open);
            onAppOpenChange?.(open);
          }}
          disabled={disabled}
          transport={appTransport}
          onVerified={onAppVerified}
          appearance={appearance}
        />
      </div>
      {!appOpen && emailShown && (
        <>
          {signin ? (
            <div className="my-[calc(var(--signin-gap)+6px)] flex items-center gap-3.5">
              <div className="h-px flex-1 bg-line" />
              <span className="type-secondary text-faint">{translateUi("or")}</span>
              <div className="h-px flex-1 bg-line" />
            </div>
          ) : (
            <div className="my-6 flex items-center gap-4">
              <div className="h-px flex-1 bg-border" />
              <span className="text-13 text-text-tertiary">{translateUi("or")}</span>
              <div className="h-px flex-1 bg-border" />
            </div>
          )}
          {children}
        </>
      )}
      {!appOpen && (
        <div className={signin ? "mt-[calc(var(--signin-gap)+8px)] text-center type-body text-muted-foreground" : "mt-8 text-center text-15 unthemed:text-13 text-muted-foreground"}>{translateUi("Don't have an account?")}{" "}
          {onSignUp ? (
            <button
              type="button"
              disabled={disabled}
              onClick={onSignUp}
              className={signin ? "cursor-pointer font-medium text-foreground underline decoration-line-strong underline-offset-[3px] hover:decoration-current" : "cursor-pointer font-medium text-foreground underline underline-offset-2 hover:text-nyx-secondary-400"}
            >{translateUi("Sign up")}</button>
          ) : (
            <a
              href={`/register${returnTo ? `?${new URLSearchParams({ return_to: returnTo })}` : ""}`}
              className={signin ? "font-medium text-foreground underline decoration-line-strong underline-offset-[3px] hover:decoration-current" : "font-medium text-foreground underline underline-offset-2 hover:text-nyx-secondary-400"}
            >{translateUi("Sign up")}</a>
          )}
        </div>
      )}
    </>
  );
}
