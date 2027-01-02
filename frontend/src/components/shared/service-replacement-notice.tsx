import { translateUi as t } from "@/i18n/use-ui-translation";

export function ServiceReplacementNotice({ app }: { readonly app: string }) {
  const keys = t("Keys that {{app}} already made for you, for example for a running Sandbox, keep their services until they end or you end them.", { app });
  const end = t("you end them");
  const index = keys.lastIndexOf(end);
  return (
    <div className="space-y-1 type-body [overflow-wrap:anywhere]">
      <p>{t("You allowed {{app}} to use all your services before. If you continue, it can use only the services listed here.", { app })}</p>
      <p>{t("Your earlier sign-in to {{app}} ends with this, so you may have to sign in there again.", { app })}</p>
      <p>{index < 0 ? keys : <>
        {keys.slice(0, index)}<a className="underline" href="/keys?tab=nyxid" title={t("Agent Keys")}>{end}</a>{keys.slice(index + end.length)}
      </>}</p>
    </div>
  );
}
