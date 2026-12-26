import { translateUi } from "@/i18n/use-ui-translation";
import type { OAuthClient } from "@/types/api";

export function tokenIssuerHint() {
  return translateUi("Change this together with the issuer in your app's own settings and in every service that checks its tokens. People stay signed in.");
}

export function displayedIssuer(app: OAuthClient) {
  const names = app.available_issuers;
  if (!names || names.length < 2) return undefined;
  return app.token_issuer && names.includes(app.token_issuer) ? app.token_issuer : names[0];
}
