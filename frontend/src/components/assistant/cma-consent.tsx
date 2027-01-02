import { ServiceReplacementNotice } from "@/components/shared/service-replacement-notice";
import { Button } from "@/components/ui/button";
import { useEffect, useState } from "react";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { useAuthStore } from "@/stores/auth-store";
import { z } from "zod";
import { translateUi as t } from "@/i18n/use-ui-translation";

export const cmaConsent = z.strictObject({
  client_name: z.string().min(1),
  replaces_all: z.boolean().optional(),
  scopes: z.string().min(1),
  review: z.string().min(1).max(60000),
  services: z.array(z.strictObject({
    id: z.string().min(1), name: z.string().min(1), slug: z.string().min(1),
  })).min(1).max(32),
});

export function CmaConsentTerms({ consent }: { consent: z.infer<typeof cmaConsent> }) {
  return <section className="space-y-1 type-body [overflow-wrap:anywhere]">
    <p>{t("CMA may use these services for this Sandbox and renew its access until you delete the Sandbox or withdraw access in Connected apps.")}</p>
    <ul className="list-inside list-disc">
      {consent.services.map(service => <li key={service.id}>
        <bdi>{service.name}</bdi>
        {service.name !== service.slug && <span className="text-muted-foreground"> · <bdi>{service.slug}</bdi></span>}
      </li>)}
    </ul>
    {consent.replaces_all && <ServiceReplacementNotice app={consent.client_name} />}
    <p className="type-secondary text-muted-foreground">
      {t("Connected app")} · <bdi>{consent.client_name}</bdi>
    </p>
  </section>;
}

export function useCmaReview(conversation?: string, card?: string) {
  const endpoint = conversation && card
    ? `/assistant/nyxagent/conversations/${encodeURIComponent(conversation)}/acknowledgements/${encodeURIComponent(card)}/cma-consent`
    : undefined;
  return useApproval(endpoint);
}

function useApproval(endpoint?: string, generation?: number) {
  const owner = useAuthStore(state => state.user?.id);
  const [attempt, retry] = useState(0);
  const [result, setResult] = useState<{ key: string; consent?: z.infer<typeof cmaConsent> }>();
  const key = JSON.stringify([owner, endpoint, generation, attempt]);
  useEffect(() => {
    if (!owner || !endpoint) return;
    const abort = new AbortController();
    void assistantJson(endpoint, { method: "POST", body: { generation }, signal: abort.signal, reportErrors: false })
      .then(value => {
        if (!abort.signal.aborted) setResult({ key, consent: cmaConsent.parse(value) });
      }).catch(() => {
        if (!abort.signal.aborted) setResult({ key });
      });
    return () => abort.abort();
  }, [key, owner, endpoint, generation]);
  return {
    consent: key === result?.key ? result.consent : undefined,
    failed: !endpoint || !owner || (key === result?.key && !result.consent),
    refresh: () => retry(n => n + 1),
  };
}

export function WaitingSandbox({ sandbox_id, generation }: { sandbox_id: string; generation: number }) {
  const owner = useAuthStore(state => state.user?.id);
  const endpoint = `/assistant/nyxagent/sandboxes/${encodeURIComponent(sandbox_id)}/consent`;
  return <WaitingApproval key={JSON.stringify([owner, endpoint, generation])} endpoint={endpoint} generation={generation} />;
}

function WaitingApproval({ endpoint, generation }: { endpoint: string; generation: number }) {
  const access = useApproval(endpoint, generation);
  const [state, setState] = useState<"ready" | "busy" | "done" | "error">("ready");
  async function allow() {
    if (!access.consent || state !== "ready") return;
    setState("busy");
    try {
      await assistantJson(endpoint, { method: "POST", appApproval: true, body: { generation, review: access.consent.review }, reportErrors: false });
      setState("done");
    } catch {
      setState("error");
    }
  }
  if (state === "done") return <p role="status">{t("Access granted. You can go back to what you were doing.")}</p>;
  if (state === "error" || access.failed) return <div role="alert">
    <p>{t("We couldn’t verify the services for this Sandbox. Refresh to review access.")}</p>
    <Button onClick={() => { setState("ready"); access.refresh(); }}>{t("Refresh")}</Button>
  </div>;
  if (!access.consent) return <p role="status">{t("Loading…")}</p>;
  return <div className="space-y-2">
    <CmaConsentTerms consent={access.consent} />
    <Button variant="primary" disabled={state === "busy"} onClick={() => void allow()}>
      {access.consent.replaces_all ? t("Allow only these") : t("Allow")}
    </Button>
  </div>;
}
