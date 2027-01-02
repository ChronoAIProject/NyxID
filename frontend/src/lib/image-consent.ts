import type { KeyInfo } from "@/types/keys";

const textScopes = ["tweet.read", "users.read", "tweet.write"];

function canPostText(scopes?: readonly string[] | null) {
  return textScopes.every((scope) => scopes?.includes(scope));
}

export function imageScopes(scopes: readonly string[]) {
  return [...new Set([...scopes, "media"])];
}

export function canonicalMediaScope(slug: string, scope: string) {
  return slug === "api-twitter" && scope === "media" ? "media.write" : scope;
}

function hasMedia(scopes?: readonly string[] | null) {
  return scopes?.some((scope) => canonicalMediaScope("api-twitter", scope) === "media.write");
}

export function hasImageGrant(scopes?: readonly string[] | null) {
  return canPostText(scopes) && hasMedia(scopes);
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
    canPostText(key.granted_scopes) &&
    !hasMedia(key.granted_scopes)
  );
}
