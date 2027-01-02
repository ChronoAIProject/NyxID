import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import { transitionAssistantIdentity } from "./assistant/identity";
import { nyxAgentTransport } from "./assistant/nyxagent-transport";
import { afterPress } from "./app-access-after-press";

const first = "1de80dbc-c973-46e9-bad4-fe607fa0ad48";
const next = "1de80dbc-c973-46e9-bad4-fe607fa0ad49";
const response = (id: string, status = 204) =>
  new Response(null, { status, headers: { "X-NyxID-App-Access": id } });

beforeEach(() => {
  vi.useFakeTimers();
  transitionAssistantIdentity("viewer");
  useAuthStore.setState({ user: {
    id: "viewer", email: "person@example.com", display_name: null, avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-01-01T00:00:00Z",
  } });
});
afterEach(() => {
  transitionAssistantIdentity(null);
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

it.each(["stay", "back before answer", "back during retry", "ordinary card"])("follows only this page's chat approval (%s)", async scenario => {
  const thread = "nyxa-" + "1".repeat(32);
  const card = "12345678-1234-4123-8123-123456789012";
  const ordinary = scenario === "ordinary card";
  const send = vi.spyOn(globalThis, "fetch").mockImplementationOnce(async () => {
    await new Promise(resolve => window.setTimeout(resolve, 5000));
    return Response.json({
      id: card, kind: "action", status: "allowed", summary: "Create agent",
      service_slug: null, service_name: null, tool_name: null,
      created_at: "2026-01-01T00:00:00Z", decided_at: null, expires_at: "2026-01-01T00:30:00Z",
    }, { headers: { "X-NyxID-App-Access": first } });
  }).mockImplementationOnce(async (_, init) => {
    if (scenario !== "back during retry") return response("ready");
    return new Promise<Response>((_, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new Error("left page")));
    });
  });
  const decision = nyxAgentTransport.decide(thread, card, "allow", false, ordinary ? undefined : "prepared");
  await vi.advanceTimersByTimeAsync(1000);
  if (scenario === "back before answer") window.dispatchEvent(new PopStateEvent("popstate"));
  await vi.advanceTimersByTimeAsync(4000);
  expect((await decision).status).toBe("allowed");
  expect(String(send.mock.calls[0]?.[0]).endsWith("/" + card + (ordinary ? "" : "/cma-consent"))).toBe(true);
  await vi.advanceTimersByTimeAsync(2000);
  if (scenario === "back during retry") {
    window.dispatchEvent(new PopStateEvent("popstate"));
    expect(send.mock.calls[1]?.[1]?.signal?.aborted).toBe(true);
  }
  await vi.advanceTimersByTimeAsync(120_000);
  if (ordinary || scenario === "back before answer") {
    expect(send).toHaveBeenCalledTimes(1);
  } else {
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1]?.[0]).toBe("/api/v1/users/me/app-consent/retry");
    expect(JSON.parse(String(send.mock.calls[1]?.[1]?.body))).toEqual({ retry_id: first });
  }
});
