import { Link } from "@tanstack/react-router";
import { useEffect, useSyncExternalStore } from "react";
import { Trans } from "react-i18next";
import { AppNotFound } from "@/components/shared/app-not-found";
import { useApplyTheme } from "@/hooks/use-theme";
import { setupEnabled, usePlanReview, useReturnToApp, type Scope } from "@/hooks/use-workspace-setup";
import { translateUi as t, useUiTranslation } from "@/i18n/use-ui-translation";
import { watchAssistantSession } from "@/lib/assistant/account-session";
import { getAssistantIdentityRevision, subscribeAssistantIdentity } from "@/lib/assistant/identity";
import { useAttachmentExpiry } from "@/lib/assistant/use-attachment-expiry";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import type { Proposal } from "@/schemas/workspace-setup";
import type { User } from "@/types/api";
import { AssistantButton as Button } from "./ui/button";
import { PopupDone } from "./workspace-decision-button";
import { Deadline, RequestReview } from "./workspace-request";
import { Card } from "./workspace-setup";
import { Hire } from "./workspace-setup/hire";
import { Problem } from "./workspace-setup/common";

type Props = { kind: "requests" | "plans"; id: string; popup: boolean; user: User };

export default function WorkspaceReview({ kind, id, popup, user }: Props) {
  useApplyTheme("assistant");
  useEffect(watchAssistantSession, []);
  const revision = useSyncExternalStore(subscribeAssistantIdentity, getAssistantIdentityRevision);
  if (kind === "plans" ? !setupEnabled(user) : !userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_REQUESTS)) {
    return <AppNotFound />;
  }

  return <main key={revision} className="min-h-dvh bg-background text-foreground">
    <div className="mx-auto max-w-xl space-y-3 p-4 [overflow-wrap:anywhere] sm:p-6">
      <header className="flex flex-wrap items-center justify-between gap-2 type-secondary text-muted-foreground">
        <span className="type-assistant-logo text-foreground">NyxID</span>
        <bdi>{user.email}</bdi>
      </header>
      {kind === "requests" ? <RequestReview id={id} popup={popup} />
        : <PlanReview id={id} session={{ owner: user.id, revision }} popup={popup} />}
    </div>
  </main>;
}

function PlanReview({ id, session, popup }: { id: string; session: Pick<Scope, "owner" | "revision">; popup: boolean }) {
  const { i18n } = useUiTranslation();
  const query = usePlanReview(session, id);
  const card = query.data?.card;
  const expired = useAttachmentExpiry(card?.status === "draft" ? card.expires_at : undefined);
  const refresh = () => void query.refetch();
  if (query.error?.message === "404") return <AppNotFound />;
  if (query.error) return <Problem error={query.error} retry={refresh} />;
  if (!card || query.isFetching) return <p role="status">{t("Loading proposal…")}</p>;
  if (expired) return <Problem error={new Error("410")} />;
  if (!card.prepared_by) return <p role="status">
    <Trans i18n={i18n} ns="app" i18nKey="The app no longer tracks the revised plan, but you can confirm it in <chat>your private chat</chat>."
      components={{ chat: <Link to="/assistant" search={{ c: card.conversation_id }} className="text-violet-deep underline" /> }} />
  </p>;
  const scope = { ...session, conversation: card.conversation_id, review: true };
  if (card.status === "approved") {
    if (popup && query.data?.saved) return <PopupDone />;
    return <>
      <p role="status">{card.progress?.status === "stopped" ? t("Stopped") : t("Approved")}</p>
      {!popup && <PlanReturn card={card} scope={scope} />}
    </>;
  }
  return <>
    <p className="type-secondary"><Deadline expires={card.expires_at} /></p>
    {card.plan.workspace_id
      ? <Hire key={card.digest} card={card} scope={scope} refresh={refresh} />
      : <Card key={card.digest} card={card} scope={scope} refresh={refresh} />}
  </>;
}

function PlanReturn({ card, scope }: { card: Proposal; scope: Scope }) {
  const link = useReturnToApp(scope, card);
  return <>
    {card.can_return && !link.error
      ? <Button disabled={link.isPending} onClick={() => link.mutate()}>{t("Return to the connected app")}</Button>
      : <Button variant="quiet" onClick={() => window.history.back()}>{t("Back")}</Button>}
    {link.error && <p role="alert">{t("The return address is unavailable.")}</p>}
  </>;
}
