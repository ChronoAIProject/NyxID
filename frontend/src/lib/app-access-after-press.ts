import { useAuthStore } from "@/stores/auth-store";
import { watchAssistantOwner } from "./assistant/account-session";

const header = "X-NyxID-App-Access";
const ticket = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const active = new Set<AbortController>();

// Router pushes and replacements don't fire popstate.
export function stopAppAccessRetries() {
  for (const controller of active) controller.abort();
}

// Watch from the press, including the time spent waiting for approval.
// A departure cancels only the hints, never the decision or creation.
export async function afterPress(
  approval: Response | Promise<Response | undefined>, signal?: AbortSignal,
): Promise<boolean> {
  const owner = useAuthStore.getState().user?.id;
  const page = window.location.href;
  const deadline = Date.now() + 120_000;
  const controller = new AbortController();
  active.add(controller);
  const stop = () => controller.abort();
  const limit = window.setTimeout(stop, 120_000);
  const left = new Promise<undefined>(resolve => {
    controller.signal.addEventListener("abort", () => resolve(undefined), { once: true });
  });
  const unsubscribe = watchAssistantOwner(owner, stop);
  signal?.addEventListener("abort", stop);
  window.addEventListener("pagehide", stop);
  window.addEventListener("popstate", stop);
  try {
    if (signal?.aborted || !owner) stop();
    const response = await Promise.race([approval, left]);
    if (!response?.ok || controller.signal.aborted || page !== window.location.href) return false;
    let id = response.headers.get(header);
    if (id === "ready") return true;
    if (!id || !ticket.test(id)) return false;
    for (const delay of [2, 5, 10, 20, 40]) {
      if (controller.signal.aborted || Date.now() >= deadline) return false;
      await new Promise<void>(resolve => {
        const timer = window.setTimeout(resolve, delay * 1000);
        controller.signal.addEventListener("abort", () => {
          window.clearTimeout(timer);
          resolve();
        }, { once: true });
      });
      if (controller.signal.aborted || Date.now() >= deadline || page !== window.location.href) return false;
      const reply: Response = await fetch("/api/v1/users/me/app-consent/retry", {
        method: "POST", credentials: "same-origin", redirect: "error",
        referrerPolicy: "no-referrer", signal: controller.signal,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ retry_id: id }),
      });
      if (reply.status === 204) return true;
      id = reply.headers.get(header);
      if (reply.status !== 202 || !id || !ticket.test(id)) break;
    }
  } catch {
    // The app can also pick up access on the person's next call.
  } finally {
    active.delete(controller);
    window.clearTimeout(limit);
    unsubscribe();
    signal?.removeEventListener("abort", stop);
    window.removeEventListener("pagehide", stop);
    window.removeEventListener("popstate", stop);
  }
  return false;
}
