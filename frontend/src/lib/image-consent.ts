import type { KeyInfo } from "@/types/keys";

const required = ["tweet.read", "users.read", "tweet.write", "media"];

export function imageScopes(scopes: readonly string[]) {
  return [...new Set([...scopes.filter((s) => s !== "media.write"), ...required])];
}

export function hasImageGrant(scopes?: readonly string[] | null) {
  return required.every((s) =>
    scopes?.includes(s) || (s === "media" && scopes?.includes("media.write")),
  );
}

export function needsImageConsent(key: KeyInfo) {
  return (
    key.catalog_service_slug === "api-twitter" &&
    key.credential_type === "oauth2" &&
    key.is_active &&
    key.status === "active" &&
    key.connection_status !== "expired" &&
    Boolean(key.api_key_id) &&
    !key.credential_missing &&
    !key.auto_connected &&
    key.credential_binding !== "platform" &&
    key.credential_source?.type !== "org" &&
    key.can_edit_configuration !== false &&
    !hasImageGrant(key.granted_scopes)
  );
}
