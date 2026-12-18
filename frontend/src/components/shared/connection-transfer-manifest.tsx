import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { formatDateTime } from "@/lib/utils";
import type { ConnectionManifest } from "@/types/ownership-transfers";

export function ConnectionTransferManifest({ manifest }: { readonly manifest: ConnectionManifest }) {
  useUiTranslation();
  const classes = {
    bot_token: translateUi("Bot token"),
    app_api_key: translateUi("App API key"),
    app_id_secret: translateUi("App ID and secret"),
  };
  const groups = [
    [translateUi("Agent grants"), manifest.specialists],
    [translateUi("Agent model routes"), manifest.model_routes],
    [translateUi("Shared agent consents"), manifest.agent_consents],
    [translateUi("Service account key read grants"), manifest.key_read_grants],
    [translateUi("Execution permissions"), manifest.execution_permissions],
    [translateUi("Agent bindings"), manifest.agent_bindings],
    [translateUi("Triggers"), manifest.triggers],
    [translateUi("API key allowlists"), manifest.api_keys],
  ] as const;
  return (
    <div className="space-y-2 break-all">
      <dl>
        <dt className="text-muted-foreground">{translateUi("Slug")}</dt>
        <dd>{manifest.slug}</dd>
        {manifest.endpoint_label && <>
          <dt className="text-muted-foreground">{translateUi("Endpoint label")}</dt>
          <dd>{manifest.endpoint_label}</dd>
        </>}
        {manifest.key_label && <>
          <dt className="text-muted-foreground">{translateUi("Key label")}</dt>
          <dd>{manifest.key_label}</dd>
        </>}
        {manifest.credential_class && <>
          <dt className="text-muted-foreground">{translateUi("Credential")}</dt>
          <dd>{classes[manifest.credential_class]}</dd>
        </>}
      </dl>
      <p className="break-normal text-13 text-muted-foreground">{translateUi("These are examples. Other permissions tied to the original connection also lose access.")}</p>
      {groups.some(([, ids]) => ids.length > 0) && (
        <p className="font-medium">{translateUi("These resources lose access")}</p>
      )}
      {groups.map(([group, ids]) => ids.length > 0 && (
        <details key={group}>
          <summary className="cursor-pointer">{group} ({ids.length})</summary>
          <ul className="text-13 text-muted-foreground">
            {ids.map(({ id, expires_at }) => (
              <li key={id}>
                <span>{id}</span>
                {expires_at && <time className="ml-2" dateTime={expires_at}>
                  {translateUi("Expires {{date}}", { date: formatDateTime(expires_at) })}
                </time>}
              </li>
            ))}
          </ul>
        </details>
      ))}
    </div>
  );
}
