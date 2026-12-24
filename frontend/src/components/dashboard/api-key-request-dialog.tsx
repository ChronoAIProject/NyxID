import { useRef, useState, useSyncExternalStore } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { KeyServiceAccess } from "@/components/shared/key-service-access";
import { keyServiceReviewSchema } from "@/schemas/assistant-nyxagent";
import { OneTimeSecretDialog } from "@/components/shared/one-time-secret-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useAppTranslation } from "@/i18n/use-app-translation";
import { api } from "@/lib/api-client";
import {
  getAssistantIdentityRevision,
  getAssistantIdentityUserId,
  subscribeAssistantIdentity,
} from "@/lib/assistant/identity";

const reviewSchema = z.object({
  name: z.string().min(1),
  services: z.array(z.string().min(1)).max(8),
  service_access: z.array(keyServiceReviewSchema).min(1).max(8).optional(),
  predecessor_id: z.string().min(1).nullable(),
  request_expires_at: z.iso.datetime(),
});
const issuedSchema = z.object({
  full_key: z.string().min(1),
  expires_at: z.iso.datetime().nullable(),
});

interface Props {
  readonly requestId: string;
  readonly dismiss: () => void;
}

export function ApiKeyRequestDialog(props: Props) {
  const revision = useSyncExternalStore(subscribeAssistantIdentity, getAssistantIdentityRevision);
  const owner = getAssistantIdentityUserId();
  // Discard even an in-flight reveal on a switch away and back.
  if (!owner) return null;
  return <KeyRequest key={revision + ":" + props.requestId} {...props} owner={owner} revision={revision} />;
}

function KeyRequest({ owner, revision, requestId, dismiss }: Props & {
  readonly owner: string;
  readonly revision: number;
}) {
  const { t, i18n } = useAppTranslation();
  const client = useQueryClient();
  const path = "/assistant/nyxagent/key-requests/" + encodeURIComponent(requestId);
  const started = useRef(false);
  const [state, setState] = useState<"ready" | "issuing" | "uncertain" | "closed">("ready");
  const [issued, setIssued] = useState<z.infer<typeof issuedSchema> | null>(null);
  const authorityGuard = () => {
    if (getAssistantIdentityRevision() !== revision) throw new Error("Account changed");
  };
  const review = useQuery({
    queryKey: ["key-request", owner, revision, requestId],
    queryFn: async ({ signal }) => {
      const response = await api.get(path, { authorityGuard, signal });
      return reviewSchema.safeParse(response).data ?? null;
    },
    retry: false,
    gcTime: 0,
    staleTime: Infinity,
  });

  function close() {
    if (state === "issuing") return;
    setIssued(null);
    setState("closed");
    dismiss();
  }

  // Only the button issues. Keep the response out of query and mutation caches.
  async function issue() {
    if (!review.data || started.current) return;
    started.current = true;
    setState("issuing");
    try {
      const response = await api.post(path, {}, { authorityGuard });
      authorityGuard();
      const key = issuedSchema.safeParse(response);
      if (!key.success) throw new Error("Invalid key response");
      setIssued(key.data);
      setState("ready");
    } catch {
      setState("uncertain");
    } finally {
      if (getAssistantIdentityRevision() === revision) {
        void client.invalidateQueries({ queryKey: ["api-keys"] });
        void client.invalidateQueries({ queryKey: ["keys", "insights"] });
      }
    }
  }

  function localDate(value: string) {
    return new Date(value).toLocaleString(i18n.resolvedLanguage);
  }

  if (state === "closed") return null;
  if (issued) {
    const expiry = issued.expires_at
      ? t("Expires {{value1}}.", { value1: localDate(issued.expires_at) })
      : t("No expiry");
    return (
      <OneTimeSecretDialog
        open
        onOpenChange={(open) => { if (!open) close(); }}
        title={t("Agent Key “{{name}}”", { name: review.data?.name })}
        description={t("This key is shown only once. Save it securely and keep it out of chat. {{expiry}}", { expiry })}
        values={[{ label: t("Agent Key"), value: issued.full_key }]}
      />
    );
  }

  const plan = review.data;
  const busy = state === "issuing";
  const uncertain = state === "uncertain";
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("Review NyxBot’s key request")}</DialogTitle>
          <DialogDescription>
            {uncertain
              ? t("Check your Agent Keys before trying again. If the key was issued but you missed its value, rotate it.")
              : review.isPending
                ? t("Loading…")
                : plan
                  ? t("The request for “{{name}}” expires at {{time}}.", {
                      name: plan.name, time: localDate(plan.request_expires_at),
                    })
                  : t("This request is unavailable. Check your Agent Keys or ask NyxBot for a new request.")}
          </DialogDescription>
        </DialogHeader>
        {plan && !uncertain && (
          <div className="min-w-0 space-y-3 break-words type-body">
            {plan.service_access && <KeyServiceAccess services={plan.service_access} t={t} />}
            <p>{plan.predecessor_id
              ? t("Issuing the replacement disables the old key immediately. Access and expiry stay the same.")
              : plan.service_access
                ? t("This key lasts 90 days and has no machine access.")
                : plan.services.length
                  ? t("This key lasts 90 days and has no machine access. It can only use these services: {{services}}.", { services: plan.services.join(", ") })
                  : t("This key lasts 90 days and has no service or machine access.")}</p>
          </div>
        )}
        <DialogFooter>
          <Button type="button" disabled={busy} onClick={close}>{plan && !uncertain ? t("Cancel") : t("Close")}</Button>
          {plan && !uncertain && (
            <Button
              type="button"
              variant={plan.predecessor_id ? "destructive" : "primary"}
              disabled={busy}
              isLoading={busy}
              onClick={() => void issue()}
            >
              {plan.predecessor_id ? t("Replace and show key") : t("Create and show key")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
