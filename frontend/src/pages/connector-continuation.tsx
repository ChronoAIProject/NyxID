import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { Button } from "@/components/ui/button";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { api, ApiError, apiUrl } from "@/lib/api-client";
import { isConnectorContinuationPath } from "@/lib/return-url";
import { useAuthStore } from "@/stores/auth-store";

const route = getRouteApi("/connector-continuation/$id");

export function ConnectorContinuationPage() {
  const { t } = useUiTranslation();
  const { id } = route.useParams();
  const { user, isAuthenticated, isLoading, sessionVerificationUnavailable } = useAuthStore();
  const [confirming, setConfirming] = useState(false);
  const path = `/connector-continuation/${id}`;
  const recovery = new URLSearchParams(window.location.search).get("recover") === "1";
  const valid = !recovery || (id !== "unavailable" && isConnectorContinuationPath(path));
  const endpoint = `/providers/callback/continuation/${encodeURIComponent(id)}`;
  const preview = useQuery({
    queryKey: ["connector-continuation", id, user?.id],
    queryFn: () => api.post<{ provider: string; account: string }>(endpoint, {}),
    enabled: isAuthenticated && (!recovery || (valid && !isLoading)),
    gcTime: recovery ? 0 : undefined,
    retry: false,
    refetchOnWindowFocus: false,
  });

  const loginPath = `/login?return_to=${encodeURIComponent(window.location.origin + (recovery ? path + "?recover=1" : window.location.pathname))}`;
  const status = recovery && preview.error instanceof ApiError ? preview.error.status : undefined;
  const unavailable = recovery
    ? !valid || status === 404
    : !isLoading && isAuthenticated && preview.isError;
  const needsSignIn = !isAuthenticated || status === 401 || status === 403;
  return (
    <main className="flex min-h-screen items-center justify-center px-4">
      <div className="flex max-w-sm flex-col items-center gap-4 text-center">
        <NyxidIcon className="h-12 w-12" />
        {unavailable ? (
          <>
            <h1 className="type-dialog-title">{t("Connection request unavailable")}</h1>
            <p className="type-body text-muted-foreground">
              {recovery ? t("This request expired, was already used, or belongs to another NyxID account. Start again from the service you want to connect.") : t("This request has expired or belongs to another NyxID account.")}
            </p>
            <Button asChild variant="outline">
              {recovery ? <a href="/keys?tab=services">{t("Open connections")}</a> : <a href="/dashboard">{t("Go to Dashboard")}</a>}
            </Button>
          </>
        ) : isLoading || (isAuthenticated && preview.isPending) ? (
          <p role="status">{t("Loading connection request…")}</p>
        ) : recovery && (sessionVerificationUnavailable || (!needsSignIn && preview.isError)) ? (
          <>
            <p role="alert" className="type-body">{t("NyxID couldn’t check this connection request. Try again in a moment.")}</p>
            <Button onClick={() => window.location.reload()}>{t("Try again")}</Button>
          </>
        ) : needsSignIn ? (
          <>
            <h1 className="type-dialog-title">{t("Sign in to continue")}</h1>
            <p className="type-body text-muted-foreground">
              {!recovery ? t("Use the NyxID account that started this connection.") : status === 403
                ? t("This sign-in can’t confirm connections. Sign in directly with the NyxID account that started this connection.")
                : t("NyxID couldn’t find an active session in this browser. Sign in with the account that started this connection, then confirm to finish.")}
            </p>
            <Button asChild variant="primary"><a href={status === 403 ? loginPath + "&direct=true" : loginPath}>{t("Sign in")}</a></Button>
          </>
        ) : preview.data && (
          <>
            <h1 className="type-dialog-title">
              {t("Connect {{provider}} to {{account}}?", preview.data)}
            </h1>
            <form method="post" action={apiUrl(`${endpoint}/confirm`)} onSubmit={() => setConfirming(true)}>
              <input type="hidden" name="confirm" value="true" />
              <Button type="submit" disabled={confirming}>
                {confirming ? t("Connecting…") : t("Confirm connection")}
              </Button>
            </form>
          </>
        )}
      </div>
    </main>
  );
}
