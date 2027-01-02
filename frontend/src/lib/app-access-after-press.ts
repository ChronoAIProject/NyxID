import { useAuthStore } from "@/stores/auth-store";

const header = "X-NyxID-App-Access";
const ticket = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;

// Keep the next single-use ID in this page only. Never repeat the decision,
// creation or card request. A failed hint cannot turn approval into an error.
export async function afterPress(response: Response, signal?: AbortSignal): Promise<boolean> {
  let id = response.headers.get(header);
  if (id === "ready") return true;
  if (!id || !ticket.test(id)) return false;

  const owner = useAuthStore.getState().user?.id;
  if (!owner || signal?.aborted) return false;
  const page = window.location.href;
  const deadline = Date.now() + 120_000;
  const controller = new AbortController();
  const stop = () => controller.abort();
  const limit = window.setTimeout(stop, 120_000);
  const unsubscribe = useAuthStore.subscribe(state => {
    if (state.user?.id !== owner) stop();
  });
  signal?.addEventListener("abort", stop);
  window.addEventListener("pagehide", stop);
  window.addEventListener("popstate", stop);
  try {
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
    window.clearTimeout(limit);
    unsubscribe();
    signal?.removeEventListener("abort", stop);
    window.removeEventListener("pagehide", stop);
    window.removeEventListener("popstate", stop);
  }
  return false;
}
