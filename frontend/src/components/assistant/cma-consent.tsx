import { ServiceReplacementNotice } from "@/components/shared/service-replacement-notice";
import { Button } from "@/components/ui/button";
import { useEffect, useState } from "react";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { useAuthStore } from "@/stores/auth-store";
import { z } from "zod";
import { translateUi } from "@/i18n/use-ui-translation";

export const cmaConsent = z.strictObject({
  client_name: z.string().min(1),
  replaces_all: z.boolean().optional(),
  ends_machine_access: z.boolean().optional(),
  scopes: z.string().min(1),
  review: z.string().min(1).max(60000),
  services: z.array(z.strictObject({
    id: z.string().min(1), name: z.string().min(1), slug: z.string().min(1),
    preselected: z.boolean().optional(), org_name: z.string().optional(),
  })).min(1).max(32),
});

type Consent = z.infer<typeof cmaConsent>;
type Translator = typeof translateUi;

export function CmaConsentTerms({ consent, t = translateUi }: { consent: Consent; t?: Translator }) {
  return <section className="space-y-1 type-body [overflow-wrap:anywhere]">
    <p>{t("{{app}} can verify your identity, read your profile, email address and roles, and use these services on your behalf.", { app: consent.client_name })}</p>
    <ul className="list-inside list-disc">
      {consent.services.map(service => <li key={service.id}>
        <bdi>{service.name}</bdi>
        {service.name !== service.slug && <span className="text-muted-foreground"> · <bdi>{service.slug}</bdi></span>}
        {service.org_name && <span> · <bdi>{service.org_name}</bdi></span>}
      </li>)}
    </ul>
    <p>{t("The app can renew its access. This permission stays in effect after creation, even if creation fails, until you withdraw it or it expires.")}{" "}
      <a className="underline" href="/settings/consents" target="_blank" rel="noopener noreferrer">{t("Access & Authorizations")}</a>
    </p>
    {consent.replaces_all && <ServiceReplacementNotice app={consent.client_name} endsMachineAccess={consent.ends_machine_access} t={t} />}
  </section>;
}

export function CmaSignInOption({ login, consent, t = translateUi }: {
  login?: string | null; consent?: Consent; t?: Translator;
}) {
  if (!login) return null;
  return <div className="space-y-2 type-body">
    {consent?.replaces_all && <p>{t("Or sign in to CMA again and keep access to all services.")}</p>}
    <Button asChild variant="secondary">
      <a href={login} target="_blank" rel="noopener noreferrer">{t("Sign in to CMA")}</a>
    </Button>
  </div>;
}

export function useCmaReview(conversation?: string, card?: string) {
  const endpoint = conversation && card
    ? `/assistant/nyxagent/conversations/${encodeURIComponent(conversation)}/acknowledgements/${encodeURIComponent(card)}/cma-consent`
    : undefined;
  return useApproval(endpoint);
}

const missingConnection = z.object({
  reason: z.literal("cma_connection_required"),
  target: z.string().regex(/^[a-zA-Z0-9_-]{1,128}$/),
});

function useApproval(endpoint?: string, generation?: number) {
  const owner = useAuthStore(state => state.user?.id);
  const [attempt, retry] = useState(0);
  const [result, setResult] = useState<{ key: string; consent?: Consent; missing?: string; noReview?: boolean }>();
  const key = JSON.stringify([owner, endpoint, generation, attempt]);
  useEffect(() => {
    if (!owner || !endpoint) return;
    const abort = new AbortController();
    void assistantJson(endpoint, { method: "POST", body: { generation }, signal: abort.signal, reportErrors: false })
      .then(value => {
        if (!abort.signal.aborted) setResult({ key, consent: cmaConsent.parse(value) });
      }).catch((error: unknown) => {
        if (abort.signal.aborted) return;
        const details = error instanceof ApiError && error.status === 403
          && error.errorResponse.error === "missing_access"
          ? missingConnection.safeParse(error.errorResponse.details) : undefined;
        setResult({ key, missing: details?.data?.target, noReview: error instanceof ApiError && error.status === 409 });
      });
    return () => abort.abort();
  }, [key, owner, endpoint, generation]);
  return {
    consent: key === result?.key ? result.consent : undefined,
    missing: key === result?.key ? result.missing : undefined,
    noReview: key === result?.key && result.noReview,
    failed: !endpoint || !owner || (key === result?.key && !result.consent),
    refresh: () => retry(n => n + 1),
  };
}

export function WaitingSandbox({ sandbox_id, generation, login_url, t = translateUi }: {
  sandbox_id: string; generation: number; login_url?: string; t?: Translator;
}) {
  const owner = useAuthStore(state => state.user?.id);
  const endpoint = `/assistant/nyxagent/sandboxes/${encodeURIComponent(sandbox_id)}/consent`;
  return <WaitingApproval key={JSON.stringify([owner, endpoint, generation])} endpoint={endpoint} generation={generation} login={login_url} t={t} />;
}

function WaitingApproval({ endpoint, generation, login, t }: {
  endpoint: string; generation: number; login?: string; t: Translator;
}) {
  const access = useApproval(endpoint, generation);
  const [state, setState] = useState<"ready" | "busy" | "done" | "error">("ready");
  const [delivered, setDelivered] = useState<boolean>();
  async function allow() {
    if (!access.consent || state !== "ready") return;
    setDelivered(undefined);
    setState("busy");
    try {
      await assistantJson(endpoint, {
        method: "POST", appApproval: setDelivered,
        body: { generation, review: access.consent.review }, reportErrors: false,
      });
      setState("done");
    } catch {
      setState("error");
    }
  }
  if (state === "done") return <div role="status" className="space-y-2">
    <p>{t("Access granted. You can go back to what you were doing.")}</p>
    {delivered === false && access.consent && (
      <p>{t("{{app}} will pick up your access on your next call with your own NyxID sign-in.", { app: access.consent.client_name })}</p>
    )}
  </div>;
  // A recorded workspace approval can outlive the optional review offer.
  if (access.noReview && !login) return <p role="status">
    {t("Preparing your environment. This allocation stays in use while the request is being confirmed.")}
  </p>;
  if (state === "error" || access.failed) return <div role="alert">
    <p>{t("We couldn’t verify the services for this Sandbox. Refresh to review access.")}</p>
    <Button onClick={() => { setState("ready"); access.refresh(); }}>{t("Refresh")}</Button>
    <CmaSignInOption login={login} t={t} />
  </div>;
  if (!access.consent) return <p role="status">{t("Loading…")}</p>;
  return <div className="space-y-2">
    <CmaConsentTerms consent={access.consent} t={t} />
    <Button variant="primary" disabled={state === "busy"} onClick={() => void allow()}>
      {access.consent.replaces_all ? t("Allow only these") : t("Allow")}
    </Button>
    <CmaSignInOption login={login} consent={access.consent} t={t} />
  </div>;
}
