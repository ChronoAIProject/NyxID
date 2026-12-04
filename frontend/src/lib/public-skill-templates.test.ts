import { afterEach, expect, it, vi } from "vitest";
import { fetchPublicSkillTemplates } from "./public-skill-templates";
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
it("bounds the complete public request, including its body, at ten seconds", async () => {
  vi.useFakeTimers();
  let signal: AbortSignal | undefined;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (_url: string, init: RequestInit) => {
      signal = init.signal as AbortSignal;
      return {
        ok: true,
        json: () =>
          new Promise((_resolve, reject) =>
            signal!.addEventListener("abort", () => reject(signal!.reason), {
              once: true,
            }),
          ),
      };
    }),
  );
  const promise = fetchPublicSkillTemplates(
    "https://api.example/api/v1/public/skill-templates",
  );
  const rejected = expect(promise).rejects.toMatchObject({
    name: "TimeoutError",
  });
  await vi.advanceTimersByTimeAsync(9_999);
  expect(signal!.aborted).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  await rejected;
});
it("never reads or echoes an upstream error body", async () => {
  const json = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: false, json }));
  await expect(
    fetchPublicSkillTemplates("/api/v1/public/skill-templates"),
  ).rejects.toThrow("Templates are unavailable right now");
  expect(json).not.toHaveBeenCalled();
});
