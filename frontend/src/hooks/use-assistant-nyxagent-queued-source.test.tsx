import { act, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { decisionNavigationFixture, id, page } from "./use-assistant-nyxagent-test-fixture";

it.each([403, 404, "Stop"])("observes a queued source's %s after navigation without a local stream", async (outcome) => {
  const f = decisionNavigationFixture(true);
  await waitFor(() => expect(f.result.current.acknowledgements).toHaveLength(1));
  vi.useFakeTimers();
  try {
    const send = vi.spyOn(nyxAgentTransport, "send").mockResolvedValue(undefined);
    await act(async () => {
      const decision = f.result.current.decideAcknowledgement({ id: f.card.id, choice: "allow" });
      f.resolve();
      await decision;
      await vi.advanceTimersByTimeAsync(0);
    });
    await act(async () => {
      f.rerender({ selected: f.second, enabled: true });
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(f.result.current.conversation?.id).toBe(f.second);
    const mock = globalThis.__nyxidAssistantHttpMock!;
    let sourceReads = 0;
    globalThis.__nyxidAssistantHttpMock = (r) => {
      if (r.endpoint.includes(`/conversations/${id}`)) {
        sourceReads++;
        if (typeof outcome === "number") return new Response(null, { status: outcome });
      }
      return mock(r);
    };
    page.messages.push({ ...page.messages[0]!, id: "stopped", seq: 2, role: "assistant", status: "failed", error_code: "cancelled" });
    page.conversation.active_turn = null;
    expect(sourceReads).toBe(0);
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(sourceReads).toBe(1);
    expect(send).not.toHaveBeenCalled();
    // No pending work remains; another poll period makes no source request.
    await act(() => vi.advanceTimersByTimeAsync(2100));
    expect(sourceReads).toBe(1);
    expect(send).not.toHaveBeenCalled();
  } finally {
    f.unmount();
  }
});
