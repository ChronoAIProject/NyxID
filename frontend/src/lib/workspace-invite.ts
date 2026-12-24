// First import of the browser entry. The fragment must be gone before
// initial router state, sign-in return URLs or diagnostic hooks are built.
export const workspaceInviteEvent = "nyxid:workspace-invite";
const prefix = "#workspace-invite=";
const key = "nyxid:workspace-invitation:v1";
const lifetime = 15 * 60_000;
const format = /^(wsp_[0-7][0-9a-hjkmnp-tv-z]{25})\.(inv_[0-7][0-9a-hjkmnp-tv-z]{25})\.([a-zA-Z0-9_-]{43})$/;
type Pending = { workspace: string; invitation: string; token: string };
let memory: { fragment: string; expires: number } | undefined;

export function workspaceLink(workspace: string, invitation: string, token: string) {
  return window.location.origin + "/assistant/workspaces" + prefix + [workspace, invitation, token].join(".");
}

export function clearWorkspaceInvite() {
  memory = undefined;
  try { sessionStorage.removeItem(key); } catch { /* Storage may be blocked. */ }
}

export function captureWorkspaceInvite() {
  const { pathname, hash, search } = window.location;
  if (pathname !== "/assistant/workspaces" || !hash.startsWith(prefix)) return;
  window.history.replaceState(window.history.state, "", pathname + search);
  clearWorkspaceInvite();
  const fragment = hash.slice(prefix.length);
  if (!format.test(fragment)) return;
  memory = { fragment, expires: Date.now() + lifetime };
  try { sessionStorage.setItem(key, JSON.stringify(memory)); } catch { /* Same-document sign-in still works. */ }
}

export function pendingWorkspaceInvite(): Pending | null {
  try {
    const entry = memory ?? JSON.parse(sessionStorage.getItem(key) ?? "null");
    if (typeof entry?.fragment === "string" && typeof entry.expires === "number" &&
        entry.expires > Date.now() && entry.expires <= Date.now() + lifetime) {
      const fields = format.exec(entry.fragment);
      if (fields) return { workspace: fields[1]!, invitation: fields[2]!, token: fields[3]! };
    }
  } catch { /* Discard invalid handoffs. */ }
  clearWorkspaceInvite();
  return null;
}

if (typeof window !== "undefined") {
  captureWorkspaceInvite();
  // Opening a second link on the directory can be a fragment-only navigation.
  // Scrub it before the router reads location. Never put the secret in the event.
  const changed = () => {
    if (location.pathname !== "/assistant/workspaces" || !location.hash.startsWith(prefix)) return;
    captureWorkspaceInvite();
    window.dispatchEvent(new Event(workspaceInviteEvent));
  };
  window.addEventListener("popstate", changed, true);
  window.addEventListener("hashchange", changed, true);
}
