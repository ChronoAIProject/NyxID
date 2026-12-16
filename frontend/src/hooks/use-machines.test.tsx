import {
  MutationCache,
  QueryClient,
  QueryClientProvider,
} from "@tanstack/react-query";
import { act, renderHook } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { api } from "@/lib/api-client";
import { useMachineSettings, useMachineSetup } from "./use-machines";

const transport = vi.fn<typeof fetch>();
const auth = useAuthStore.getState();

function wrapper(client: QueryClient) {
  return ({ children }: PropsWithChildren) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
}

beforeEach(() => {
  transport.mockReset();
  vi.stubGlobal("fetch", transport);
  useAuthStore.setState({ user: { id: "owner-one" } as User });
});

afterEach(() => {
  vi.unstubAllGlobals();
  useAuthStore.setState(auth);
});

describe("Machine owner HTTP hooks", () => {
  it("keeps owner confirmation policy human requests bound to the original account", async () => {
    let resume!: () => void;
    const gate = new Promise<void>((resolve) => {
      resume = resolve;
    });
    const client = new QueryClient({
      mutationCache: new MutationCache({ onMutate: () => gate }),
    });
    const { result } = renderHook(() => useMachineSettings("machine-1"), {
      wrapper: wrapper(client),
    });
    let request!: Promise<unknown>;
    act(() => {
      request = result.current.mutateAsync({
        machine_confirm: "all",
        allow_single_user_saved_logins: false,
        acknowledge_single_user_risk: false,
      });
    });
    const rejected = expect(request).rejects.toThrow("account changed");
    act(() => {
      useAuthStore.setState({ user: { id: "owner-two" } as User });
    });
    await act(async () => {
      resume();
      await rejected;
    });
    expect(transport).not.toHaveBeenCalled();
    client.clear();
  });
});

it("refetches an open offline setup after its node comes back online", async () => {
  vi.useFakeTimers();
  const client = new QueryClient();
  const get = vi.spyOn(api, "get").mockResolvedValueOnce({ status: "offline" })
    .mockResolvedValue({ status: "selection_required", machine: { files: true } });
  const view = renderHook(() => useMachineSetup("recovering"), { wrapper: wrapper(client) });
  try {
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect(view.result.current.data?.status).toBe("offline");
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(view.result.current.data?.status).toBe("selection_required");
  } finally {
    view.unmount();
    client.clear();
    get.mockRestore();
    vi.useRealTimers();
  }
});
