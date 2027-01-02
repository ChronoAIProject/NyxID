import { afterEach, expect, it, vi } from "vitest";
import { ApiError, apiErrorBody } from "@/lib/api-error";
import { AssistantHttpError } from "@/lib/assistant/assistant-http";
import { workspaceRead } from "./workspace-read";

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it.each([502, 503, 504])("tries a GET once more after %i", async status => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  const error = new ApiError(status, apiErrorBody(null, status), new Headers({ "Retry-After": "6" }));
  const send = vi.fn().mockRejectedValue(error);
  const result = expect(workspaceRead(send)).rejects.toBe(error);
  await vi.advanceTimersByTimeAsync(649);
  expect(send).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  await result;
  expect(send).toHaveBeenCalledTimes(2);
});

it("honors a short HTTP date on a read", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-24T05:00:00Z"));
  const response = new Response(null, { status: 503, headers: { "Retry-After": "Thu, 24 Dec 2026 05:00:05 GMT" } });
  const send = vi.fn().mockRejectedValueOnce(new AssistantHttpError(response, apiErrorBody(null, 503))).mockResolvedValue("ok");
  const read = workspaceRead(send);
  await vi.advanceTimersByTimeAsync(4999);
  expect(send).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(await read).toBe("ok");
});

it("ends a pending retry when the query goes away", async () => {
  vi.useFakeTimers();
  const controller = new AbortController();
  const send = vi.fn().mockRejectedValue(new ApiError(503, apiErrorBody(null, 503)));
  const result = expect(workspaceRead(send, controller.signal)).rejects.toMatchObject({ name: "AbortError" });
  await vi.advanceTimersByTimeAsync(50);
  controller.abort();
  await result;
  expect(vi.getTimerCount()).toBe(0);
  expect(send).toHaveBeenCalledTimes(1);
});

it("starts waiting reads in order, skipping cancelled queries and pausing while hidden", async () => {
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  const started: number[] = [];
  const release: (() => void)[] = [];
  const controller = new AbortController();
  const reads = Array.from({ length: 9 }, (_, i) => workspaceRead(() => {
    started.push(i);
    return new Promise<void>(resolve => { release.push(resolve); });
  }, i === 7 ? controller.signal : undefined));
  expect(started).toEqual([0, 1, 2, 3, 4, 5]);
  controller.abort();
  await expect(reads[7]).rejects.toMatchObject({ name: "AbortError" });
  hidden.mockReturnValue(true);
  release[2]!();
  await reads[2];
  expect(started).toHaveLength(6);
  hidden.mockReturnValue(false);
  document.dispatchEvent(new Event("visibilitychange"));
  expect(started.at(-1)).toBe(6);
  release[4]!();
  await reads[4];
  expect(started.at(-1)).toBe(8);
  for (const finish of release) finish();
  await Promise.allSettled(reads);
});
