const ATTEMPT_PARAM = "nyxid_popup_attempt";
const COMPLETE = "nyxid:tenant-login-complete";

export type TenantLoginPopup =
  | { readonly status: "opened"; readonly completion: Promise<"complete" | "cancelled"> }
  | { readonly status: "blocked"; readonly redirect: () => void };

/**
 * Call directly from the sign-in click. startUrl is the tenant's same-origin
 * endpoint that creates a server-side OAuth transaction and redirects to NyxID.
 * A completion notification prompts the tab to load its own tenant session.
 */
export function openTenantLoginPopup(startUrl: string): TenantLoginPopup {
  const start = new URL(startUrl, window.location.origin);
  if (start.origin !== window.location.origin || start.username || start.password) {
    throw new Error("Tenant sign-in must start on the tenant origin");
  }
  start.searchParams.delete(ATTEMPT_PARAM);
  const redirect = () => window.location.assign(start.href);
  const attempt = crypto.randomUUID();
  const popupUrl = new URL(start);
  popupUrl.searchParams.set(ATTEMPT_PARAM, attempt);
  const popup = window.open(popupUrl.href, `nyxid-${attempt}`, "popup,width=540,height=720");
  if (!popup) return { status: "blocked", redirect };

  const completion = new Promise<"complete" | "cancelled">((resolve) => {
    const finish = (result: "complete" | "cancelled") => {
      window.removeEventListener("message", receive);
      window.clearInterval(closed);
      window.clearTimeout(timeout);
      if (!popup.closed) popup.close();
      resolve(result);
    };
    const receive = (event: MessageEvent) => {
      if (event.source === popup && event.origin === window.location.origin
          && event.data?.type === COMPLETE && event.data?.attempt === attempt) {
        finish("complete");
      }
    };
    // Give a message posted just before the callback closes a turn to arrive.
    let seenClosed = false;
    const closed = window.setInterval(() => {
      if (seenClosed && popup.closed) finish("cancelled");
      seenClosed = popup.closed;
    }, 250);
    const timeout = window.setTimeout(() => finish("cancelled"), 5 * 60_000);
    window.addEventListener("message", receive);
  });
  return { status: "opened", completion };
}

/** Call on the tenant's clean callback page after the tenant session is ready. */
export function notifyTenantLoginPopup(attempt: string): void {
  if (!window.opener || !/^[0-9a-f-]{36}$/.test(attempt)) return;
  window.opener.postMessage({ type: COMPLETE, attempt }, window.location.origin);
}
