import { translateUi as t } from "@/i18n/use-ui-translation";

export function ServiceReplacementNotice({ app }: { readonly app: string }) {
  return (
    <div className="space-y-1 type-body [overflow-wrap:anywhere]">
      <p>{t("You allowed {{app}} to use all your services before. If you continue, it can use only the services listed here.", { app })}</p>
      <p>{t("You may have to sign in to {{app}} again.", { app })}</p>
    </div>
  );
}
