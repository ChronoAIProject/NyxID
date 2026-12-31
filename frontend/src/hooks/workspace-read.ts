import { ApiError } from "@/lib/api-error";

const waiting = new Set<() => void>();
let active = 0;

function drain() {
  if (document.hidden && waiting.size) {
    document.addEventListener("visibilitychange", drain);
    return;
  }
  document.removeEventListener("visibilitychange", drain);
  for (const start of waiting) {
    if (active >= 6) break;
    start();
  }
}

function attempt<T>(send: () => Promise<T>, signal?: AbortSignal): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    signal?.throwIfAborted();
    function cancel() {
      waiting.delete(start);
      reject(signal?.reason);
      drain();
    }
    async function start() {
      waiting.delete(start);
      signal?.removeEventListener("abort", cancel);
      active++;
      try {
        resolve(await send());
      } catch (error) {
        reject(error);
      } finally {
        active--;
        drain();
      }
    }
    waiting.add(start);
    signal?.addEventListener("abort", cancel, { once: true });
    drain();
  });
}

// Retry only this GET, preserving the cursor and releasing its place while waiting.
export async function workspaceRead<T>(send: () => Promise<T>, signal?: AbortSignal): Promise<T> {
  try {
    return await attempt(send, signal);
  } catch (error) {
    if (!(error instanceof ApiError) || ![502, 503, 504].includes(error.status)) throw error;
    const after = "retryAt" in error && typeof error.retryAt === "number"
      ? Math.max(0, error.retryAt - Date.now()) : (error.retryAfter ?? Infinity) * 1000;
    const delay = after <= 5000 ? after : 400 + Math.random() * 500;
    await new Promise<void>((resolve, reject) => {
      signal?.throwIfAborted();
      const timer = window.setTimeout(() => {
        signal?.removeEventListener("abort", cancel);
        resolve();
      }, delay);
      function cancel() {
        window.clearTimeout(timer);
        reject(signal?.reason);
      }
      signal?.addEventListener("abort", cancel, { once: true });
    });
    return attempt(send, signal);
  }
}
