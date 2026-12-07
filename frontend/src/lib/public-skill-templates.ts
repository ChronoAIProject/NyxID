import { publicSkillTemplatesSchema } from "@/schemas/skill-template-catalog";

/** Public display data only: no account headers or cookies, including on redirects. */
export async function fetchPublicSkillTemplates(
  endpoint: string,
  signal?: AbortSignal,
) {
  const controller = new AbortController();
  const abort = () => controller.abort(signal?.reason);
  signal?.addEventListener("abort", abort, { once: true });
  if (signal?.aborted) abort();
  const timeout = setTimeout(
    () =>
      controller.abort(
        new DOMException("Catalog request timed out", "TimeoutError"),
      ),
    10_000,
  );
  try {
    const response = await fetch(endpoint, {
      credentials: "omit",
      redirect: "error",
      signal: controller.signal,
      headers: { Accept: "application/json" },
    });
    if (!response.ok) throw new Error("Templates are unavailable right now");
    const cards = publicSkillTemplatesSchema.parse(await response.json());
    controller.signal.throwIfAborted();
    return cards;
  } finally {
    clearTimeout(timeout);
    signal?.removeEventListener("abort", abort);
  }
}
