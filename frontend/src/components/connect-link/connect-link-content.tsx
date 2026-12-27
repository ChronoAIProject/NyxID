import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import { cn } from "@/lib/utils";
import { credentialVerificationMeta } from "@/lib/credential-verification";
import type { CredentialVerification } from "@/schemas/credential-verification";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useCatalogEntry } from "@/hooks/use-keys";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { ConnectionIdentityHeading } from "@/components/shared/connection-identity-heading";
import { ConnectLinkDetailRow } from "@/components/shared/connection-detail-row";
import { useApplyTheme } from "@/hooks/use-theme";
import { CredentialBindingChoice } from "@/components/shared/credential-binding-choice";
import { useEffect, useRef, useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { useNavigate, useParams } from "@tanstack/react-router";
import { CheckCircle2, ExternalLink, ArrowRight, XCircle } from "lucide-react";
import { ErrorBanner } from "@/components/shared/error-banner";
import { ApiError } from "@/lib/api-client";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
  useAppForm,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import {
  connectLinkStorageKey,
  useCancelHostedConnectLink,
  useCompleteConnectLink,
  useConnectLinkStatus,
  usePreviewConnectLink,
} from "@/hooks/use-connect-links";
import {
  connectLinkErrorMessage,
  connectLinkNeedsOAuthCredentials,
  connectLinkNeedsSetupForm,
  connectLinkShowsEndpointUrl,
  connectLinkProviderError,
  connectLinkNeedsRecovery,
} from "@/lib/connect-link-page";
import {
  connectCredentialFormSchema,
  connectOAuthFormSchema,
  type CompleteConnectLinkInput,
  type ConnectCredentialForm,
  type ConnectLinkPreview,
  type ConnectOAuthForm,
  validateConnectCredentialForm,
  validateConnectOAuthForm,
} from "@/schemas/connect-links";
import { useAuthStore } from "@/stores/auth-store";
import type { CredentialFieldSpec } from "@/types/keys";
import {
  composeTokenExchangeCredential,
  parseTokenExchangeCredential,
} from "@/lib/token-exchange-credential";

const CLICK_THROTTLE_MS = 750;
const CHAT_REFERENCE_PREFIX = "nyx_clk_ref_";

function checklistPath(invitation: string | undefined) {
  return invitation ? `/orgs#handover-${encodeURIComponent(invitation)}` : undefined;
}

function useHostedReturn(callback: string | null | undefined) {
  useEffect(() => {
    if (!callback) return;
    const timer = window.setTimeout(() => window.location.assign(callback), 1_500);
    return () => window.clearTimeout(timer);
  }, [callback]);
}

interface DeviceChallenge {
  readonly code: string;
  readonly url: string;
  readonly state: string;
  readonly interval: number;
  readonly status: string;
}

interface ConnectLinkContentProps {
  readonly token: string;
  /** Render inside an existing dialog instead of the standalone hosted page. */
  readonly embedded?: boolean;
  /** Hosted pages return to the requesting app; chat modals stay in place. */
  readonly redirectOnTerminal?: boolean;
}

export function ConnectLinkContent(props: ConnectLinkContentProps) {
  useUiTranslation();
  const { user } = useAuthStore();
  return (
    <ConnectLinkSession
      key={`${user?.id ?? "anonymous"}:${props.token}`}
      {...props}
    />
  );
}

function ConnectLinkSession({
  token,
  embedded = false,
  redirectOnTerminal = true,
}: ConnectLinkContentProps) {
  useUiTranslation();
  const navigate = useNavigate();
  const { isAuthenticated, isLoading, user } = useAuthStore();
  const [deviceChallenge, setDeviceChallenge] =
    useState<DeviceChallenge | null>(null);
  const [oauthPopupOpen, setOauthPopupOpen] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const lastClickAtRef = useRef(0);
  const previewedTokenRef = useRef<string | null>(null);
  const oauthTokenRef = useRef<{ id: string; token: string } | null>(null);
  const oauthWindowRef = useRef<Window | null>(null);
  const mountedRef = useRef(true);
  const preview = usePreviewConnectLink();
  const previewConnect = preview.mutateAsync;
  const [oauthLinkId, setOauthLinkId] = useState<string | null>(null);
  const oauthStatus = useConnectLinkStatus(
    oauthLinkId ?? "",
    embedded && oauthLinkId !== null,
  );
  const [platformChoice, setPlatformChoice] = useState<boolean | null>(null);
  const custom = preview.data?.connect_method === "custom";
  const { data: catalog } = useCatalogEntry(
    isAuthenticated && !custom ? preview.data?.service_slug : undefined,
  );
  const platformAvailable = Boolean(
    !custom && catalog?.platform_key?.available && !preview.data?.scopes.length,
  );
  const usePlatformKey =
    platformAvailable &&
    (preview.data?.assistant_intent_locked
      ? preview.data.use_platform_key === true
      : (platformChoice ?? preview.data?.use_platform_key ?? true));
  const complete = useCompleteConnectLink();
  const completeConnect = complete.mutateAsync;
  const cancel = useCancelHostedConnectLink();
  const chatReference = token.startsWith(CHAT_REFERENCE_PREFIX);
  const actionPending =
    preview.isPending || complete.isPending || cancel.isPending;
  const recoveryError = connectLinkNeedsRecovery(preview.error) ||
    connectLinkNeedsRecovery(complete.error) || connectLinkNeedsRecovery(cancel.error);

  useEffect(() => {
    if (isLoading || isAuthenticated) return;
    const returnTo = `${window.location.origin}/connect/${encodeURIComponent(token)}`;
    void navigate({ to: "/login", search: { return_to: returnTo } });
  }, [isAuthenticated, isLoading, navigate, token]);

  useEffect(() => {
    if (isLoading || !isAuthenticated || previewedTokenRef.current === token)
      return;
    let active = true;
    queueMicrotask(() => {
      if (!active || previewedTokenRef.current === token) return;
      previewedTokenRef.current = token;
      void previewConnect(token).catch((error) => {
        if (active) setSubmitError(connectLinkErrorMessage(error));
      });
    });
    return () => {
      active = false;
    };
  }, [isAuthenticated, isLoading, previewConnect, token]);

  useEffect(() => {
    if (!embedded) return;
    const handleMessage = (event: MessageEvent) => {
      if (event.origin !== window.location.origin) return;
      const current = oauthTokenRef.current;
      if (!current || event.source !== oauthWindowRef.current) return;
      if (!event.data || typeof event.data !== "object") return;
      const data = event.data as {
        type?: unknown;
        connect_link_id?: unknown;
        status?: unknown;
        token?: unknown;
      };
      if (data.connect_link_id !== current.id) return;
      if (
        data.type === "nyxid-connect-token-request" &&
        typeof data.token !== "string" &&
        event.source
      ) {
        event.source.postMessage(
          {
            type: "nyxid-connect-token",
            connect_link_id: current.id,
            token: current.token,
          },
          event.origin,
        );
        return;
      }
      if (data.type !== "nyxid-connect-finished") return;
      setOauthPopupOpen(false);
      oauthTokenRef.current = null;
      oauthWindowRef.current?.close();
      oauthWindowRef.current = null;
      void previewConnect(token).catch((error) => {
        setSubmitError(connectLinkErrorMessage(error));
      });
    };
    window.addEventListener("message", handleMessage);
    return () => window.removeEventListener("message", handleMessage);
  }, [embedded, previewConnect, token]);

  useEffect(() => {
    if (
      !embedded ||
      !oauthLinkId ||
      !oauthStatus.data ||
      oauthStatus.data.status === "pending"
    ) {
      return;
    }
    let active = true;
    const timer = window.setTimeout(() => {
      if (!active) return;
      setOauthPopupOpen(false);
      setOauthLinkId(null);
      oauthTokenRef.current = null;
      oauthWindowRef.current?.close();
      oauthWindowRef.current = null;
      void previewConnect(token).catch((error) => {
        setSubmitError(connectLinkErrorMessage(error));
      });
    }, 0);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [embedded, oauthLinkId, oauthStatus.data, previewConnect, token]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      oauthWindowRef.current?.close();
      oauthWindowRef.current = null;
      oauthTokenRef.current = null;
    };
  }, []);

  useEffect(() => {
    if (!oauthPopupOpen) return;
    const timer = window.setInterval(() => {
      if (!oauthWindowRef.current?.closed) return;
      oauthWindowRef.current = null;
      oauthTokenRef.current = null;
      setOauthPopupOpen(false);
      setSubmitError("Authorization was cancelled. You can try again.");
    }, 500);
    return () => window.clearInterval(timer);
  }, [oauthPopupOpen]);

  const actionCallback = complete.data?.status === "completed"
    ? checklistPath(complete.data.handover_invitation) ?? complete.data.callback_url
    : cancel.data?.cancelled_here ? cancel.data.callback_url : null;
  const callback = redirectOnTerminal && !embedded ? actionCallback : null;
  useHostedReturn(callback);

  function withinCooldown(): boolean {
    const now = Date.now();
    if (now - lastClickAtRef.current < CLICK_THROTTLE_MS) return true;
    lastClickAtRef.current = now;
    return false;
  }

  async function handlePreview() {
    if (actionPending || withinCooldown()) return;
    setSubmitError(null);
    try {
      await preview.mutateAsync(token);
    } catch (error) {
      setSubmitError(connectLinkErrorMessage(error));
    }
  }

  async function submitCompletion(values?: CompleteConnectLinkInput) {
    setSubmitError(null);
    // Reserve the popup synchronously while the submit event still has user
    // activation. The provider URL is assigned after the completion request
    // returns; opening it only after `await` is blocked by Safari and strict
    // popup policies.
    if (
      embedded &&
      preview.data?.connect_method === "oauth" &&
      !oauthWindowRef.current
    ) {
      oauthWindowRef.current = window.open(
        "about:blank",
        "_blank",
        "popup,width=560,height=720,resizable=yes,scrollbars=yes",
      );
    }
    try {
      const selected = { use_platform_key: usePlatformKey };
      const result = await complete.mutateAsync({
        token,
        values: custom ? values : usePlatformKey ? selected : { ...values, ...selected },
      });
      if (!mountedRef.current) return;
      if (result.status === "oauth_required" && result.authorization_url) {
        if (embedded) {
          if (oauthWindowRef.current?.closed) {
            oauthWindowRef.current = null;
          }
          const popup =
            oauthWindowRef.current ??
            window.open(
              "about:blank",
              "_blank",
              "popup,width=560,height=720,resizable=yes,scrollbars=yes",
            );
          if (!popup) {
            setSubmitError(
              "Your browser blocked the authorization popup. Allow popups for NyxID and try again.",
            );
            return;
          }
          // The popup copied session storage when it opened, before the link
          // id existed. Store its recovery token there before leaving our origin.
          popup.sessionStorage.setItem(connectLinkStorageKey(result.id), token);
          oauthTokenRef.current = { id: result.id, token };
          oauthWindowRef.current = popup;
          setOauthLinkId(result.id);
          setOauthPopupOpen(true);
          popup.location.assign(result.authorization_url);
          return;
        }
        const oauthState = new URL(result.authorization_url).searchParams.get("state");
        if (oauthState && user) {
          const receipt = bytesToHex(sha256(new TextEncoder().encode(oauthState)));
          sessionStorage.setItem(`${connectLinkStorageKey(result.id)}:flow`, `${user.id}:${receipt}`);
        }
        if (!result.handover_invitation) sessionStorage.setItem(connectLinkStorageKey(result.id), token);
        window.location.assign(result.authorization_url);
        return;
      }
      if (embedded) {
        oauthWindowRef.current?.close();
        oauthWindowRef.current = null;
      }
      if (result.status === "device_code_required") {
        setDeviceChallenge((current) => ({
          code: result.device_user_code ?? current?.code ?? "",
          url: result.device_verification_uri ?? current?.url ?? "",
          state: result.device_state ?? current?.state ?? "",
          interval: Math.max(
            1,
            result.device_interval ?? current?.interval ?? 5,
          ),
          status: result.device_status ?? current?.status ?? "pending",
        }));
        return;
      }
      setDeviceChallenge(null);
    } catch (error) {
      if (!mountedRef.current) return;
      if (embedded) {
        oauthWindowRef.current?.close();
        oauthWindowRef.current = null;
      }
      setSubmitError(connectLinkErrorMessage(error));
      await refreshPreviewAfterTerminalError();
    }
  }

  async function refreshPreviewAfterTerminalError() {
    try {
      await preview.mutateAsync(token);
    } catch {
      // Preserve the original action error when the follow-up preview also fails.
    }
  }

  async function handleCancel() {
    if (actionPending || withinCooldown()) return;
    setSubmitError(null);
    try {
      await cancel.mutateAsync(token);
    } catch (error) {
      setSubmitError(connectLinkErrorMessage(error));
      await refreshPreviewAfterTerminalError();
    }
  }

  function handleCredentialSubmit(values: ConnectCredentialForm) {
    if (actionPending || withinCooldown()) return;
    void submitCompletion(values);
  }

  function handleOAuthSubmit(values: ConnectOAuthForm) {
    if (actionPending || withinCooldown()) return;
    void submitCompletion(values);
  }

  useEffect(() => {
    if (!deviceChallenge?.state || cancel.data?.status === "cancelled") return;
    let cancelled = false;
    let failures = 0;
    let timer: number | undefined;
    const state = deviceChallenge.state;
    const schedule = (seconds: number) => {
      timer = window.setTimeout(
        () => {
          if (cancelled) return;
          void (async () => {
            try {
              const result = await completeConnect({
                token,
                values: {
                  use_platform_key: usePlatformKey,
                  device_state: state,
                },
              });
              if (cancelled) return;
              if (result.status !== "device_code_required") {
                setDeviceChallenge(null);
                return;
              }
              failures = 0;
              const nextInterval = Math.max(
                1,
                result.device_interval ?? deviceChallenge.interval,
              );
              setSubmitError(null);
              setDeviceChallenge((current) =>
                current?.state === state
                  ? {
                      ...current,
                      interval: nextInterval,
                      status: result.device_status ?? current.status,
                    }
                  : current,
              );
              schedule(nextInterval);
            } catch (error) {
              if (cancelled) return;
              failures += 1;
              const terminalError =
                error instanceof ApiError &&
                error.status >= 400 &&
                error.status < 500 &&
                error.status !== 429;
              if (terminalError || failures >= 3) {
                setSubmitError(connectLinkErrorMessage(error));
                return;
              }
              schedule(
                deviceChallenge.interval +
                  (error instanceof ApiError && error.status === 429 ? 5 : 0),
              );
            }
          })();
        },
        Math.max(1, seconds) * 1_000,
      );
    };
    schedule(deviceChallenge.interval);
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [
    cancel.data?.status,
    completeConnect,
    deviceChallenge?.interval,
    deviceChallenge?.state,
    token,
    usePlatformKey,
  ]);

  if (isLoading || !isAuthenticated) {
    return (
      <ConnectShell embedded={embedded}>
        <Skeleton className="h-72 w-full" />
      </ConnectShell>
    );
  }

  const status = complete.data?.status === "completed"
    ? "completed"
    : (cancel.data?.status ?? preview.data?.status);
  return (
    <ConnectShell embedded={embedded}>
      {status && status !== "pending" ? (
        <TerminalPanel
          status={status}
          chatReference={chatReference}
          savedCredential={!usePlatformKey && (preview.data?.connect_method === "api_key" ||
            (custom && preview.data?.auth_method !== "none"))}
          credentialVerification={complete.data?.credential_verification}
          serviceName={preview.data?.service_name}
          callbackUrl={callback ?? null}
          manualCallbackUrl={redirectOnTerminal && !embedded && cancel.data?.cancelled_here === undefined
            ? cancel.data?.callback_url : null}
        />
      ) : (
        <Card className="connect-link-card border-border/70">
          <CardContent className="space-y-6 p-5 sm:p-8">
            {recoveryError ? (
              <LinkRecovery chatReference={chatReference} />
            ) : !preview.data ? (
              <div className="space-y-5 py-4 text-center">
                {submitError || preview.error ? (
                  <>
                    <ErrorBanner message={submitError ?? connectLinkErrorMessage(preview.error)} />
                    <Button
                      type="button"
                      variant="primary"
                      disabled={actionPending}
                      isLoading={preview.isPending}
                      onClick={() => void handlePreview()}
                    >{translateUi("Try again")}</Button>
                  </>
                ) : (
                  <>
                    <Skeleton className="mx-auto h-20 w-52" />
                    <Skeleton className="mx-auto h-7 w-4/5" />
                  </>
                )}
              </div>
            ) : (
              <>
                {preview.data.assistant_intent_locked ? (
                  <p className={cn("text-14 text-muted-foreground", embedded && "pr-8 pb-3 sm:pb-6")}>
                    {preview.data.use_platform_key ? translateUi("Use the NyxID platform connection. This link's intent is fixed.") : translateUi("Connect your own personal account. This link's intent is fixed.")}
                  </p>
                ) : null}
                {custom ? (
                  <CustomDestination preview={preview.data} />
                ) : <ConnectionIdentityHeading
                  className="connection-card-heading"
                  serviceSlug={preview.data.service_slug}
                  serviceName={preview.data.service_name}
                  iconUrl={catalog?.icon_url}
                  title={translateUi("NyxID wants to connect to your {{value1}}", { value1: preview.data.service_name })}
                  subtitle={translateUi("Add your connection details and approve the request.")}
                />}
                {submitError ? <ErrorBanner message={submitError} /> : null}
                <RequestDetails preview={preview.data} />
                {!preview.data.assistant_intent_locked && platformAvailable &&
                  catalog?.platform_key &&
                  preview.data.status === "pending" && (
                    <CredentialBindingChoice
                      value={usePlatformKey}
                      onChange={setPlatformChoice}
                      platformPrice={catalog.platform_key.pricing}
                      byokPrice={catalog.byok_pricing}
                      legacyBillable={catalog.billing?.platform_billable}
                      resaleBillable={catalog.billing?.resale_billable}
                      disabled={actionPending || !!deviceChallenge}
                    />
                  )}
                {preview.data.status !== "pending" ? (
                  <ErrorBanner
                    message={translateUi("This connection request is {{value1}}.", { value1: preview.data.status })}
                  />
                ) : null}
                {oauthPopupOpen ? (
                  <p
                    className="rounded-lg border border-border/50 bg-muted/30 px-3 py-2 text-13 text-muted-foreground"
                    role="status"
                  >{translateUi("Finish authorization in the provider window, then return here.")}</p>
                ) : null}
                {preview.data.status === "pending" &&
                !deviceChallenge &&
                !oauthPopupOpen ? (
                  custom ? (
                    <CustomConnectionForm
                      preview={preview.data}
                      pending={actionPending}
                      onSubmit={(values) => {
                        if (!withinCooldown()) void submitCompletion(values);
                      }}
                    />
                  ) : !usePlatformKey &&
                  preview.data.connect_method === "api_key" ? (
                    <CredentialForm
                      preview={preview.data}
                      fields={
                        preview.data.token_exchange_credential_fields ??
                        catalog?.token_exchange_credential_fields ??
                        []
                      }
                      pending={actionPending}
                      onSubmit={handleCredentialSubmit}
                    />
                  ) : !usePlatformKey &&
                    connectLinkNeedsSetupForm(preview.data) ? (
                    <OAuthSetupForm
                      preview={preview.data}
                      pending={actionPending}
                      onSubmit={handleOAuthSubmit}
                    />
                  ) : (
                    <Button
                      type="button"
                      variant="primary"
                      className="w-full"
                      disabled={actionPending}
                      isLoading={complete.isPending}
                      onClick={() => {
                        if (!withinCooldown()) void submitCompletion();
                      }}
                    >{translateUi("Approve connection")}{" "}
                      <ButtonIcon variant="primary">
                        <ArrowRight />
                      </ButtonIcon>
                    </Button>
                  )
                ) : null}
                {deviceChallenge ? (
                  <DeviceCodePanel
                    code={deviceChallenge.code}
                    url={deviceChallenge.url}
                    interval={deviceChallenge.interval}
                    status={deviceChallenge.status}
                  />
                ) : null}
                {deviceChallenge && submitError ? (
                  <Button
                    type="button"
                    variant="outline"
                    disabled={actionPending}
                    onClick={() => void submitCompletion()}
                  >{translateUi("Get a new code")}</Button>
                ) : null}
                {preview.data.status === "pending" ? (
                  <div className="flex justify-center">
                    <Button
                      type="button"
                      variant="ghost"
                      disabled={actionPending}
                      isLoading={cancel.isPending}
                      onClick={() => void handleCancel()}
                    >{translateUi("Decline")}</Button>
                  </div>
                ) : null}
              </>
            )}
          </CardContent>
          {user?.email ? (
            <div className="border-t border-border px-5 py-3 text-center text-13 text-muted-foreground">{translateUi("Signed in as ")}<span className="text-foreground">{user.email}</span>
            </div>
          ) : null}
        </Card>
      )}
    </ConnectShell>
  );
}

export function ConnectLinkReturnPage() {
  useUiTranslation();
  const { linkId } = useParams({ strict: false }) as { linkId: string };
  const { user } = useAuthStore();
  return <ConnectLinkReturnSession key={`${user?.id ?? "anonymous"}:${linkId}`} linkId={linkId} />;
}

function ConnectLinkReturnSession({ linkId }: { readonly linkId: string }) {
  const navigate = useNavigate();
  const { isAuthenticated, isLoading, user } = useAuthStore();
  const status = useConnectLinkStatus(linkId, isAuthenticated && !isLoading);
  const complete = useCompleteConnectLink();
  const [recoveryError, setRecoveryError] = useState<string | null>(null);
  const recoveryAttemptedRef = useRef(false);
  const openerRequestSentRef = useRef(false);
  const providerError = connectLinkProviderError(window.location.search);

  const storageKey = connectLinkStorageKey(linkId);
  const [{ startedHere, chatReference }] = useState(() => {
    const token = sessionStorage.getItem(storageKey);
    return { startedHere: token !== null, chatReference: token?.startsWith(CHAT_REFERENCE_PREFIX) ?? false };
  });
  const [storedFlow] = useState(() => sessionStorage.getItem(`${storageKey}:flow`));
  const receipt = new URLSearchParams(window.location.hash.slice(1)).get("flow");
  const sameActor = !!user && !!storedFlow?.startsWith(`${user.id}:`);
  const returnedHere = !!user && !!receipt && storedFlow === `${user.id}:${receipt}`;
  const handover = checklistPath(status.data?.handover_invitation);
  const callback = sameActor && complete.data?.status === "completed"
    ? handover ?? complete.data.callback_url
    : returnedHere && status.data?.status === "completed" ? handover ?? status.data.callback_url : null;
  useHostedReturn(isAuthenticated && !isLoading ? callback : null);

  useEffect(() => {
    if (isLoading || isAuthenticated) return;
    const returnTo = `${window.location.origin}/connect/return/${linkId}`;
    void navigate({ to: "/login", search: { return_to: returnTo } });
  }, [isAuthenticated, isLoading, linkId, navigate]);

  useEffect(() => {
    if (providerError || !window.opener) return;
    const handleMessage = (event: MessageEvent) => {
      if (
        event.origin !== window.location.origin ||
        event.source !== window.opener
      )
        return;
      if (!event.data || typeof event.data !== "object") return;
      const data = event.data as {
        type?: unknown;
        connect_link_id?: unknown;
        token?: unknown;
      };
      if (
        data.type !== "nyxid-connect-token" ||
        data.connect_link_id !== linkId ||
        typeof data.token !== "string" ||
        recoveryAttemptedRef.current
      ) {
        return;
      }
      recoveryAttemptedRef.current = true;
      void complete
        .mutateAsync({ token: data.token })
        .then((result) => {
          if (result.status === "completed") void status.refetch();
        })
        .catch((error) => setRecoveryError(connectLinkErrorMessage(error)));
    };
    window.addEventListener("message", handleMessage);
    return () => window.removeEventListener("message", handleMessage);
  }, [complete, linkId, providerError, status]);

  useEffect(() => {
    if (
      providerError ||
      status.data?.status !== "pending" ||
      recoveryAttemptedRef.current
    ) {
      return;
    }
    const token = sessionStorage.getItem(connectLinkStorageKey(linkId));
    if (token) {
      recoveryAttemptedRef.current = true;
      void complete
        .mutateAsync({ token })
        .then((result) => {
          if (result.status === "completed") void status.refetch();
        })
        .catch((error) => setRecoveryError(connectLinkErrorMessage(error)));
      return;
    }
    if (window.opener && !openerRequestSentRef.current) {
      openerRequestSentRef.current = true;
      window.opener.postMessage(
        {
          type: "nyxid-connect-token-request",
          connect_link_id: linkId,
        },
        window.location.origin,
      );
    }
  }, [complete, linkId, providerError, status]);

  useEffect(() => {
    if (
      status.data?.status !== "completed" &&
      status.data?.status !== "cancelled" &&
      status.data?.status !== "expired"
    )
      return;
    if (!isAuthenticated || isLoading) return;
    sessionStorage.removeItem(storageKey);
    sessionStorage.removeItem(`${storageKey}:flow`);
    if (window.opener) {
      window.opener.postMessage(
        {
          type: "nyxid-connect-finished",
          connect_link_id: linkId,
          status: status.data.status,
        },
        window.location.origin,
      );
    }
  }, [isAuthenticated, isLoading, linkId, status.data, storageKey]);

  if (isLoading || !isAuthenticated || status.isLoading) {
    return (
      <ConnectShell>
        <Skeleton className="h-60 w-full" />
      </ConnectShell>
    );
  }
  if (status.error) {
    return (
      <ConnectShell>
        {connectLinkNeedsRecovery(status.error) ? <LinkRecovery chatReference={chatReference} /> :
          <ErrorBanner message={connectLinkErrorMessage(status.error)} />}
      </ConnectShell>
    );
  }
  if (handover && status.data?.status !== "completed") {
    return <ConnectShell>
      {providerError ? <ErrorBanner message={providerError} /> : status.data?.connected_service &&
        <p role="alert">{translateUi("The connection was created. Return to the checklist and choose Use existing to finish setup.")}</p>}
      <a className="underline" href={handover}>{translateUi("Reconnect checklist")}</a>
    </ConnectShell>;
  }
  if (
    status.data?.status === "completed" ||
    status.data?.status === "cancelled" ||
    status.data?.status === "expired"
  ) {
    return (
      <ConnectShell>
        <TerminalPanel
          status={status.data.status}
          chatReference={chatReference}
          serviceName={status.data.service_name}
          callbackUrl={callback ?? null}
          manualCallbackUrl={handover ?? (startedHere ? status.data.callback_url : null)}
        />
      </ConnectShell>
    );
  }
  if (providerError) {
    const token = sessionStorage.getItem(connectLinkStorageKey(linkId));
    return (
      <ConnectShell>
        <ErrorBanner message={providerError} />
        {token ? (
          <div className="flex justify-end">
            <Button
              type="button"
              variant="primary"
              onClick={() =>
                window.location.assign(`/connect/${encodeURIComponent(token)}`)
              }
            >{translateUi("Try again")}</Button>
          </div>
        ) : null}
      </ConnectShell>
    );
  }
  return (
    <ConnectShell>
      {recoveryError ? <ErrorBanner message={recoveryError} /> : null}
      <Card className="border-border/50">
        <CardContent className="p-5 text-center text-14 text-muted-foreground">{translateUi("Finishing the connection...")}</CardContent>
      </Card>
    </ConnectShell>
  );
}

function CustomDestination({ preview }: { readonly preview: ConnectLinkPreview }) {
  useUiTranslation();
  if (!preview.endpoint_url) return null;
  const endpoint = new URL(preview.endpoint_url);
  return (
    <header className="space-y-2">
      <h1 className="type-card-title">{translateUi("Review custom connection")}</h1>
      <p className="break-all font-mono type-card-title" dir="ltr">{endpoint.host}</p>
      <p className="break-all font-mono text-14 text-muted-foreground" dir="ltr">{preview.endpoint_url}</p>
      <p className="text-14 text-muted-foreground">
        {translateUi("Check the destination carefully. To use a different URL, request a new link.")}
      </p>
      {endpoint.protocol === "http:" && (
        <p className="text-14 text-destructive">{translateUi("HTTP sends data without encryption.")}</p>
      )}
    </header>
  );
}

function CustomConnectionForm({
  preview, pending, onSubmit,
}: {
  readonly preview: ConnectLinkPreview;
  readonly pending: boolean;
  readonly onSubmit: (values: CompleteConnectLinkInput) => void;
}) {
  useUiTranslation();
  const needsSecret = preview.auth_method !== "none";
  const form = useAppForm({
    defaultValues: { name: preview.service_name, credential: "" },
  });
  const name = form.watch("name").trim();
  const credential = form.watch("credential");
  const valid = name.length > 0 && new TextEncoder().encode(name).length <= 200 &&
    (!needsSecret || credential.trim().length > 0) &&
    (preview.auth_method !== "basic" || credential.includes(":"));
  return (
    <Form {...form}>
      <form className="space-y-4" onSubmit={form.handleSubmit(() => {
        if (valid && !pending) onSubmit(needsSecret ? { name, credential } : { name });
      })}>
        <FormField control={form.control} name="name" render={({ field }) => (
          <FormItem>
            <FormLabel>{translateUi("Connection name")}</FormLabel>
            <FormControl><Input {...field} disabled={pending} maxLength={200} /></FormControl>
          </FormItem>
        )} />
        {needsSecret && (
          <FormField control={form.control} name="credential" render={({ field }) => (
            <FormItem>
              <FormLabel>{preview.auth_method === "basic"
                ? translateUi("Credential (username:password)") : translateUi("Credential")}</FormLabel>
              <FormControl>
                <Input {...field} type="password" autoComplete="off" disabled={pending} maxLength={16384} />
              </FormControl>
            </FormItem>
          )} />
        )}
        <Button className="w-full" type="submit" variant="primary" disabled={!valid || pending} isLoading={pending}>
          {translateUi("Approve connection")}
          <ButtonIcon variant="primary"><ArrowRight /></ButtonIcon>
        </Button>
      </form>
    </Form>
  );
}

function CredentialForm({
  preview,
  fields,
  pending,
  onSubmit,
}: {
  readonly preview: ConnectLinkPreview;
  /** Declared token-exchange fields; when present each gets its own input
   * and the values compose the JSON credential the backend validates. */
  readonly fields: readonly CredentialFieldSpec[];
  readonly pending: boolean;
  readonly onSubmit: (values: ConnectCredentialForm) => void;
}) {
  useUiTranslation();
  const [formError, setFormError] = useState<string | null>(null);
  const form = useAppForm<ConnectCredentialForm>({
    resolver: zodResolver(connectCredentialFormSchema),
    defaultValues: {
      credential: "",
      endpoint_url: preview.endpoint_url ?? "",
      oauth_client_id: "",
      oauth_client_secret: "",
    },
  });
  const submit = form.handleSubmit((values) => {
    const missing = fields.find(
      (field) =>
        !parseTokenExchangeCredential(values.credential)[field.name]?.trim(),
    );
    const error = missing
      ? `Enter ${missing.label}.`
      : validateConnectCredentialForm(values, preview.requires_gateway_url);
    setFormError(error);
    if (!error) onSubmit(values);
  });
  const credential = form.watch("credential").trim();
  const endpointUrl = form.watch("endpoint_url").trim();
  const structured = fields.length > 0;
  const fieldValues = parseTokenExchangeCredential(credential);
  const submitDisabled =
    pending ||
    credential.length === 0 ||
    (structured &&
      fields.some((field) => !(fieldValues[field.name] ?? "").trim())) ||
    (preview.requires_gateway_url && endpointUrl.length === 0);
  const setFieldValue = (name: string, value: string) =>
    form.setValue(
      "credential",
      composeTokenExchangeCredential({
        ...Object.fromEntries(
          fields.map((field) => [field.name, fieldValues[field.name] ?? ""]),
        ),
        [name]: value,
      }),
    );
  const credentialLabel =
    preview.auth_key_name.trim() ||
    (preview.requires_gateway_url
      ? "Gateway bearer token"
      : "API key or token");
  const credentialPlaceholder = preview.requires_gateway_url
    ? `Paste bearer token for ${preview.service_name}`
    : `Paste API key or token for ${preview.service_name}`;

  return (
    <Form {...form}>
      <form className="space-y-4" onSubmit={(event) => void submit(event)}>
        {structured ? (
          fields.map((spec) => (
            <div key={spec.name} className="space-y-1.5">
              <Label htmlFor={`connect-te-${spec.name}`}>{spec.label}</Label>
              <Input
                id={`connect-te-${spec.name}`}
                type={spec.secret ? "password" : "text"}
                autoComplete="off"
                placeholder={
                  spec.placeholder ?? translateUi("Enter {{value1}}", { value1: spec.label.toLowerCase() })
                }
                value={fieldValues[spec.name] ?? ""}
                onChange={(event) => setFieldValue(spec.name, event.target.value)}
              />
            </div>
          ))
        ) : (
          <FormField
            control={form.control}
            name="credential"
            render={({ field }) => (
              <FormItem>
                <FormLabel>{credentialLabel}</FormLabel>
                <FormControl>
                  <Input
                    type="password"
                    autoComplete="off"
                    placeholder={credentialPlaceholder}
                    {...field}
                  />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
        )}
        {connectLinkShowsEndpointUrl(preview) ? (
          <FormField
            control={form.control}
            name="endpoint_url"
            render={({ field }) => (
              <FormItem>
                <FormLabel>{translateUi("Service URL")}</FormLabel>
                <FormControl>
                  <Input type="url" placeholder="https://" {...field} />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
        ) : null}
        {preview.api_key_instructions ? (
          <p className="text-13 text-muted-foreground">
            {preview.api_key_instructions}
          </p>
        ) : null}
        {formError ? <ErrorBanner message={formError} /> : null}
        <div>
          <Button
            className="w-full"
            type="submit"
            variant="primary"
            disabled={submitDisabled}
            isLoading={pending}
          >{translateUi("Approve & connect")}{" "}
            <ButtonIcon variant="primary">
              <ArrowRight />
            </ButtonIcon>
          </Button>
        </div>
      </form>
    </Form>
  );
}

function OAuthSetupForm({
  preview,
  pending,
  onSubmit,
}: {
  readonly preview: ConnectLinkPreview;
  readonly pending: boolean;
  readonly onSubmit: (values: ConnectOAuthForm) => void;
}) {
  useUiTranslation();
  const [formError, setFormError] = useState<string | null>(null);
  const requiresClientCredentials = connectLinkNeedsOAuthCredentials(preview);
  const form = useAppForm<ConnectOAuthForm>({
    resolver: zodResolver(connectOAuthFormSchema),
    defaultValues: {
      endpoint_url: preview.endpoint_url ?? "",
      oauth_client_id: "",
      oauth_client_secret: "",
    },
  });
  const submit = form.handleSubmit((values) => {
    const error = validateConnectOAuthForm(
      values,
      preview.requires_gateway_url,
      requiresClientCredentials,
    );
    setFormError(error);
    if (!error) onSubmit(values);
  });
  const endpointUrl = form.watch("endpoint_url").trim();
  const clientId = form.watch("oauth_client_id").trim();
  const clientSecret = form.watch("oauth_client_secret").trim();
  const submitDisabled =
    pending ||
    (preview.requires_gateway_url && endpointUrl.length === 0) ||
    (requiresClientCredentials &&
      (clientId.length === 0 || clientSecret.length === 0));

  return (
    <Form {...form}>
      <form className="space-y-4" onSubmit={(event) => void submit(event)}>
        {connectLinkShowsEndpointUrl(preview) ? (
          <FormField
            control={form.control}
            name="endpoint_url"
            render={({ field }) => (
              <FormItem>
                <FormLabel>{translateUi("Service URL")}</FormLabel>
                <FormControl>
                  <Input type="url" placeholder="https://" {...field} />
                </FormControl>
                <FormMessage />
              </FormItem>
            )}
          />
        ) : null}
        {requiresClientCredentials ? (
          <>
            <FormField
              control={form.control}
              name="oauth_client_id"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("OAuth client ID")}</FormLabel>
                  <FormControl>
                    <Input autoComplete="off" {...field} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
            <FormField
              control={form.control}
              name="oauth_client_secret"
              render={({ field }) => (
                <FormItem>
                  <FormLabel>{translateUi("OAuth client secret")}</FormLabel>
                  <FormControl>
                    <Input type="password" autoComplete="off" {...field} />
                  </FormControl>
                  <FormMessage />
                </FormItem>
              )}
            />
          </>
        ) : null}
        {formError ? <ErrorBanner message={formError} /> : null}
        <div>
          <Button
            className="w-full"
            type="submit"
            variant="primary"
            disabled={submitDisabled}
            isLoading={pending}
          >{translateUi("Approve & continue")}{" "}
            <ButtonIcon variant="primary">
              <ArrowRight />
            </ButtonIcon>
          </Button>
        </div>
      </form>
    </Form>
  );
}

export function RequestDetails({
  preview,
}: {
  readonly preview: ConnectLinkPreview;
}) {
  useUiTranslation();
  return (
    <div className="space-y-2 border-y border-border py-4">
      <div className="space-y-1">
        <ConnectLinkDetailRow
          label={translateUi("Requested by")}
          value={preview.requested_by ?? translateUi("Your NyxID account")}
        />
        {preview.connect_method === "custom" && (
          <>
            {preview.requesting_app_id && (
              <ConnectLinkDetailRow
                label={translateUi("Application")}
                value={[preview.requesting_app_name, preview.requesting_app_id].filter(Boolean).join(" · ")}
              />
            )}
            <ConnectLinkDetailRow label={translateUi("Authentication")}
              value={[preview.auth_method, preview.auth_key_name].filter(Boolean).join(" · ")} />
            <ConnectLinkDetailRow label={translateUi("Expires")}
              value={new Date(preview.expires_at).toLocaleString(getFormattingLocale())} />
          </>
        )}
        {preview.connect_method !== "custom" && preview.label ? (
          <ConnectLinkDetailRow label={translateUi("Connection name")} value={preview.label} />
        ) : null}
        {preview.scopes.length > 0 ? (
          <ConnectLinkDetailRow
            label={translateUi("Requested permissions")}
            value={preview.scopes.join(", ")}
          />
        ) : null}
      </div>
      {preview.api_key_url ? (
        <a
          className="inline-flex items-center gap-1.5 px-4 type-row-title text-muted-foreground hover:text-foreground"
          href={preview.api_key_url}
          target="_blank"
          rel="noreferrer"
        >{translateUi("Credential setup")}{" "}
          <ExternalLink className="size-3" aria-hidden="true" />
        </a>
      ) : null}
      {preview.scopes.length > 0 &&
      (preview.connect_method === "oauth" ||
        preview.connect_method === "device_code") ? (
        <p className="px-4 text-13 text-muted-foreground">{translateUi("These additional permissions will be requested on top of the provider defaults.")}</p>
      ) : null}
    </div>
  );
}


function DeviceCodePanel({
  code,
  url,
  interval,
  status,
}: {
  readonly code: string;
  readonly url: string;
  readonly interval: number;
  readonly status: string;
}) {
  useUiTranslation();
  return (
    <div className="space-y-3 rounded-lg border border-border/50 p-4">
      <p className="text-14 text-muted-foreground">{translateUi("Enter this code at the provider. NyxID will finish the connection after authorization.")}</p>
      <p className="font-mono type-card-title text-foreground">
        {code}
      </p>
      <p className="text-13 text-muted-foreground" role="status">
        {status === "slow_down"
          ? translateUi("Provider requested a slower check. Checking again in {{value1}} seconds.", { value1: interval })
          : translateUi("Checking automatically every {{value1}} seconds.", { value1: interval })}
      </p>
      <div className="flex flex-wrap justify-end gap-2">
        <Button asChild variant="outline">
          <a href={url} target="_blank" rel="noreferrer">{translateUi("Open provider")}</a>
        </Button>
      </div>
    </div>
  );
}

function LinkRecovery({ chatReference }: { readonly chatReference: boolean }) {
  useUiTranslation();
  return (
    <div className="space-y-4 py-4 text-center">
      <p className="text-14 text-muted-foreground">
        {chatReference
          ? translateUi("This link is unavailable. Ask NyxBot for a new link in chat or open Connections.")
          : translateUi("This link is unavailable. Request a new one where you got it, or open Connections.")}
      </p>
      <Button asChild variant="primary">
        <a href="/keys?tab=services">{translateUi("Open connections")}</a>
      </Button>
    </div>
  );
}

export function TerminalPanel({
  chatReference = false,
  savedCredential = false,
  credentialVerification,
  status,
  serviceName,
  callbackUrl,
  manualCallbackUrl,
}: {
  readonly chatReference?: boolean;
  readonly savedCredential?: boolean;
  readonly credentialVerification?: CredentialVerification | null;
  readonly status: "completed" | "cancelled" | "expired";
  readonly serviceName?: string;
  readonly callbackUrl: string | null;
  readonly manualCallbackUrl?: string | null;
}) {
  useUiTranslation();
  const completed = status === "completed";
  const verification = savedCredential ? credentialVerificationMeta({
    credential_type: "api_key", status: "active", node_id: null, credential_verification: credentialVerification,
  }) : undefined;
  return (
    <section
      role="status"
      className="flex flex-col items-center py-10 text-center sm:py-16"
    >
      <div className="mb-8 flex size-20 items-center justify-center rounded-2xl border border-border bg-card">
        {completed ? (
          <NyxidIcon className="size-10" alt="" />
        ) : (
          <XCircle className="size-9 text-muted-foreground" />
        )}
      </div>
      {completed ? (
        <p className="mb-3 flex items-center gap-2 type-row-title text-success">
          <CheckCircle2 className="size-4" />{translateUi("Connection completed")}</p>
      ) : null}
      <h1 className="type-metric text-foreground sm:type-metric">
        {completed
          ? translateUi(savedCredential ? "{{value1}} saved" : "{{value1}} connected", { value1: serviceName ?? translateUi("Service") })
          : status === "cancelled"
            ? translateUi("Connection cancelled")
            : translateUi("Connection request expired")}
      </h1>
      {completed && verification ? <div className="mt-4 text-14">
        <p>{translateUi(verification.label)}</p>
        <p>{translateUi(verification.tooltip)}</p>
      </div> : null}
      {status === "expired" && !callbackUrl ? <LinkRecovery chatReference={chatReference} /> : <p className="mt-8 text-14 text-muted-foreground sm:mt-12 sm:text-14">
        {callbackUrl
          ? translateUi("Returning to the requesting application...")
          : completed
            ? translateUi("You may now close this page.")
            : translateUi("You may now close this page or return to the requesting application.")}
      </p>}
      {!callbackUrl && manualCallbackUrl ? (
        <Button type="button" variant="secondary" onClick={() => window.location.assign(manualCallbackUrl)}>
          {translateUi("Return to application")}
        </Button>
      ) : null}
      {completed && !callbackUrl ? (
        <p className="mt-2 text-13 text-muted-foreground">{translateUi("Your agent can now retry the original request.")}</p>
      ) : null}
    </section>
  );
}

function ConnectShell({
  children,
  embedded = false,
}: {
  readonly children: React.ReactNode;
  readonly embedded?: boolean;
}) {
  useUiTranslation();
  if (embedded) {
    return <EmbeddedConnectShell>{children}</EmbeddedConnectShell>;
  }
  return <StandaloneConnectShell>{children}</StandaloneConnectShell>;
}

function EmbeddedConnectShell({ children }: { children: React.ReactNode }) {
  useUiTranslation();
  return (
    <div className="flex w-full flex-col gap-5 text-foreground">{children}</div>
  );
}

function StandaloneConnectShell({ children }: { children: React.ReactNode }) {
  useUiTranslation();
  useApplyTheme();
  return (
    <main className="connect-link-shell flex min-h-dvh items-center justify-center px-4 py-8 text-foreground">
      <div className="relative z-10 flex w-full max-w-lg flex-col gap-5">
        {children}
        <p className="text-center text-13 text-muted-foreground">{translateUi("Service connection via NyxID")}</p>
      </div>
    </main>
  );
}

export { ConnectLinkDetailRow };
