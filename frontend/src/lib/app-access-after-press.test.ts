import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import { assistantJson } from "./assistant/assistant-http";
import { afterPress } from "./app-access-after-press";

const first = "1de80dbc-c973-46e9-bad4-fe607fa0ad48";
const next = "1de80dbc-c973-46e9-bad4-fe607fa0ad49";
const response = (id: string, status = 204) =>
  new Response(null, { status, headers: { "X-NyxID-App-Access": id } });

beforeEach(() => {
  vi.useFakeTimers();
  useAuthStore.setState({ user: {
    id: "viewer", email: "person@example.com", display_name: null, avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-01-01T00:00:00Z",
  } });
});
afterEach(() => {
  useAuthStore.setState({ user: null });
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("only repeats the hint and stops at the first 204", async () => {
  const send = vi.spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(response(next, 202)).mockResolvedValueOnce(response("ready"));
  expect(await afterPress(response("ready", 202))).toBe(true);
  expect(send).not.toHaveBeenCalled();
  const done = afterPress(response(first));
  await vi.advanceTimersByTimeAsync(130_000);
  expect(await done).toBe(true);
  expect(send).toHaveBeenCalledTimes(2);
  for (const [i, id] of [first, next].entries()) {
    expect(send).toHaveBeenNthCalledWith(i + 1, "/api/v1/users/me/app-consent/retry", expect.objectContaining({
      method: "POST", body: JSON.stringify({ retry_id: id }), redirect: "error",
    }));
  }
});

it("bounds the attempts even if the server keeps inviting another", async () => {
  const send = vi.spyOn(globalThis, "fetch").mockResolvedValue(response(next, 202));
  const done = afterPress(response(first));
  await vi.advanceTimersByTimeAsync(120_000);
  expect(await done).toBe(false);
  expect(send).toHaveBeenCalledTimes(5);
});

it.each(["pagehide", "sign-out", "unmount", "late timer"])("stops when the page loses authority on %s", async reason => {
  const send = vi.spyOn(globalThis, "fetch").mockResolvedValue(response("ready"));
  const controller = new AbortController();
  const done = afterPress(response(first), controller.signal);
  if (reason === "pagehide") window.dispatchEvent(new Event("pagehide"));
  if (reason === "sign-out") useAuthStore.setState({ user: null });
  if (reason === "unmount") controller.abort();
  if (reason === "late timer") vi.setSystemTime(Date.now() + 121_000);
  await vi.advanceTimersByTimeAsync(130_000);
  expect(await done).toBe(false);
  expect(send).not.toHaveBeenCalled();
});

it("treats a lost reply as an ordinary fallback", async () => {
  const send = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("network"));
  const done = afterPress(response(first));
  await vi.advanceTimersByTimeAsync(130_000);
  expect(await done).toBe(false);
  expect(send).toHaveBeenCalledTimes(1);
});

it("only follows an explicit approval response and never repeats the card decision", async () => {
  const send = vi.spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(response(first))
    .mockResolvedValueOnce(response(first))
    .mockResolvedValueOnce(response("ready"));
  const endpoint = "/assistant/nyxagent/sandboxes/example/consent";
  await assistantJson(endpoint, { method: "POST", body: { generation: 1 } });
  await vi.advanceTimersByTimeAsync(120_000);
  expect(send).toHaveBeenCalledTimes(1);
  await assistantJson(endpoint, { method: "POST", appApproval: true, body: { generation: 1, review: "prepared" } });
  await vi.advanceTimersByTimeAsync(120_000);
  expect(send).toHaveBeenCalledTimes(3);
  expect(send.mock.calls[2]?.[0]).toBe("/api/v1/users/me/app-consent/retry");
  expect(JSON.parse(String(send.mock.calls[2]?.[1]?.body))).toEqual({ retry_id: first });
});
