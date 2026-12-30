/** Resolve a return_to value only when it targets an allowed browser origin. */
function configuredBackendOrigin(): string | null {
  const configuredUrl = (
    (import.meta.env.VITE_BACKEND_URL as string | undefined) ??
    (import.meta.env.VITE_API_URL as string | undefined) ??
    ""
  ).trim();

  if (!configuredUrl) return null;

  try {
    const url = new URL(configuredUrl);
    return url.protocol === "http:" || url.protocol === "https:"
      ? url.origin
      : null;
  } catch {
    return null;
  }
}

export function authDestination(value: string | undefined) {
  if (!value) return null;

  let url: URL;
  try {
    url = new URL(value, window.location.origin);
  } catch {
    return null;
  }

  if (url.protocol !== "http:" && url.protocol !== "https:") {
    return null;
  }

  const frontendOrigin = window.location.origin;
  const backendOrigin = configuredBackendOrigin();
  if (url.origin !== frontendOrigin && url.origin !== backendOrigin) {
    return null;
  }

  const review = url.origin === frontendOrigin && workspaceReviewPath(url.pathname, url.search);
  return { href: review ? frontendOrigin + review : url.href, review: !!review };
}

export function resolveTrustedAuthReturnTo(value: string | undefined): string | null {
  return authDestination(value)?.href ?? null;
}

// The recovery screen explains a missing session before login. Only the
// authenticated preview can reveal the account or service.
export function isConnectorContinuationPath(path: string): boolean {
  return /^\/connector-continuation\/(?:unavailable|[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})$/.test(path);
}

export function workspaceReviewPath(path: string, search: string) {
  if (!/^\/assistant\/review\/(requests|plans)\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(path)) return;
  return path + (new URLSearchParams(search).get("popup") === "1" ? "?popup=1" : "");
}

export function resumeAuthReturnTo(value: string | undefined): boolean {
  const target = authDestination(value);
  if (!target) return false;
  if (target.review) window.location.replace(target.href);
  else window.location.assign(target.href);
  return true;
}

/** Let the login route's beforeLoad guard see the restored session on cold OAuth returns. */
export function isSessionResumeLogin(location: Location): boolean {
  if (location.pathname !== "/login") return false;
  const params = new URLSearchParams(location.search);
  const target = resolveTrustedAuthReturnTo(params.get("return_to") ?? undefined);
  if (!target || params.get("direct") === "true" || params.has("mfa") ||
      params.has("error") || params.has("browser_sso_error")) return false;
  const url = new URL(target);
  if (url.origin !== location.origin) return false;
  if (workspaceReviewPath(url.pathname, url.search)) return true;
  if (isConnectorContinuationPath(url.pathname) && url.searchParams.get("recover") === "1") return true;
  return url.pathname === "/oauth/authorize" &&
    !url.searchParams.get("prompt")?.split(/\s+/).includes("login");
}
