/** Presentation only. The HttpOnly session remains the authentication authority. */
function cookieName(): string {
  return location.protocol === "https:" ? "__Host-nyx_app_hint" : "nyxid_app_hint";
}

export function hasAppEntryHint(): boolean {
  try {
    return document.cookie.split(/;\s*/).includes(`${cookieName()}=1`);
  } catch {
    return false;
  }
}

export function rememberAppEntry(): void {
  // Login sets an expiry alongside the session. Do not extend that expiry on
  // profile polling. Existing sessions get a browser-session-only fallback.
  if (hasAppEntryHint()) return;
  try {
    document.cookie = `${cookieName()}=1; Path=/; SameSite=Lax${location.protocol === "https:" ? "; Secure" : ""}`;
  } catch { /* A disabled cookie jar must not prevent sign-in. */ }
}

export function forgetAppEntry(): void {
  try {
    document.cookie = `${cookieName()}=; Path=/; SameSite=Lax; Max-Age=0${location.protocol === "https:" ? "; Secure" : ""}`;
  } catch { /* Server logout still expires the actual session. */ }
}
