import { translateUi } from "@/i18n/use-ui-translation";
import type { OAuthClient } from "@/types/api";

export function tokenIssuerHint() {
  return translateUi("Change this together with the issuer in your app's own settings and in every service that checks its tokens. People stay signed in.");
}

export function appIssuerHint(address?: string) {
  return address
    ? translateUi("To move this app to the new issuer, point it and every service that checks its tokens to {{address}}. People stay signed in.", { address })
    : tokenIssuerHint();
}

/** The fixed issuer someone chose. Without one, tokens follow the address the app uses. */
export function chosenIssuer(app: OAuthClient) {
  const names = app.available_issuers;
  if (!names || names.length < 2) return undefined;
  return app.token_issuer && names.includes(app.token_issuer) ? app.token_issuer : undefined;
}

/** What to enter in a new app's settings. */
export function issuerForSetup(app: OAuthClient) {
  if (!app.available_issuers || app.available_issuers.length < 2) return undefined;
  return chosenIssuer(app) ?? app.recommended_issuer;
}
