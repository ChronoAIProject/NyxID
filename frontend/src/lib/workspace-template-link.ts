// Load before router history, sign-in redirects and diagnostics. The tab
// handoff is used only until the signed-in directory consumes the fragment.
const prefix = "#workspace-template=";
const path = "/assistant/workspaces";
const key = "nyxid:workspace-template:v1";
const lifetime = 15 * 60_000;
const valid = /^[0-9a-f]{64}$/;
let memory: { secret: string; expires: number } | undefined;
export const templateLinkEvent = "nyxid:workspace-template";

export function templateLink(secret: string) {
  return window.location.origin + path + prefix + secret;
}

export function clearTemplateLink() {
  memory = undefined;
  try { sessionStorage.removeItem(key); } catch { /* Storage can be disabled. */ }
}

export function captureTemplateLink() {
  if (location.pathname !== path || !location.hash.startsWith(prefix)) return;
  const secret = location.hash.slice(prefix.length);
  history.replaceState(history.state, "", path);
  clearTemplateLink();
  if (!valid.test(secret)) return;
  memory = { secret, expires: Date.now() + lifetime };
  try { sessionStorage.setItem(key, JSON.stringify(memory)); } catch { /* Same-document navigation still works. */ }
  window.dispatchEvent(new Event(templateLinkEvent));
}

export function takeTemplateLink(): string | undefined {
  try {
    const value = memory ?? JSON.parse(sessionStorage.getItem(key) ?? "null");
    if (typeof value?.secret === "string" && valid.test(value.secret) &&
        typeof value.expires === "number" && value.expires > Date.now() && value.expires <= Date.now() + lifetime)
      return value.secret;
  } catch { /* Discard malformed handoffs. */ }
  finally { clearTemplateLink(); }
}

if (typeof window !== "undefined") {
  captureTemplateLink();
  window.addEventListener("popstate", captureTemplateLink, true);
  window.addEventListener("hashchange", captureTemplateLink, true);
}
