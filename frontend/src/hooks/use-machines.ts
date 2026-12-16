import {
  useMutation,
  useQuery,
  useQueryClient,
  type MutateOptions,
  type UseMutationOptions,
} from "@tanstack/react-query";
import { useCallback, useEffect, useRef } from "react";
import { api, apiClient } from "@/lib/api-client";
import type {
  MachineChoices,
  MachineSetup,
  MachineUpdateStatus,
} from "@/schemas/machines";
import { useAuthStore } from "@/stores/auth-store";

function assertMachineOwner(
  owner: string | undefined,
): asserts owner is string {
  if (!owner || useAuthStore.getState().user?.id !== owner) {
    throw new Error(
      "Your account changed. Reload before managing this Machine.",
    );
  }
}

function machineAuthority(owner: string | undefined) {
  return {
    authorityGuard: () => {
      assertMachineOwner(owner);
    },
  };
}

/** Capture ownership in variables before any async mutation-cache hook runs. */
function useMachineOwnerMutation<
  Data,
  Variables extends { readonly owner: string },
>(options: UseMutationOptions<Data, Error, Variables>) {
  const owner = useAuthStore((state) => state.user?.id);
  const mutation = useMutation(options);
  const dispatch = mutation.mutate;
  const dispatchAsync = mutation.mutateAsync;
  const mutate = useCallback(
    (
      variables: Omit<Variables, "owner">,
      callbacks?: MutateOptions<Data, Error, Omit<Variables, "owner">>,
    ) => {
      assertMachineOwner(owner);
      dispatch({ ...variables, owner } as Variables, callbacks);
    },
    [dispatch, owner],
  );
  const mutateAsync = useCallback(
    async (
      variables: Omit<Variables, "owner">,
      callbacks?: MutateOptions<Data, Error, Omit<Variables, "owner">>,
    ) => {
      assertMachineOwner(owner);
      return dispatchAsync({ ...variables, owner } as Variables, callbacks);
    },
    [dispatchAsync, owner],
  );
  return {
    ...mutation,
    mutate,
    mutateAsync,
  };
}

export function useMachineSetup(id: string | undefined) {
  return useQuery({
    queryKey: ["machine-setup", id],
    queryFn: () => api.get<MachineSetup>(`/machines/setups/${id}`),
    enabled: Boolean(id),
    refetchInterval: (query) => {
      switch (query.state.data?.status) {
        case "expired":
        case "declined":
        case "failed":
          return false;
        case "connected":
        case "selection_required":
        case "permissions_missing":
        case "offline":
          // The owner live stream does not publish node presence or deletion.
          return 5000;
        default:
          return 1000;
      }
    },
  });
}

export function useCreateMachineSetup() {
  return useMutation({
    mutationFn: (choices: MachineChoices) =>
      api.post<MachineSetup>("/machines/setups", choices),
  });
}

// Setup credentials are intentionally never put in the Query cache or persistence.
export async function issueMachineSetup(id: string, choices: MachineChoices) {
  return api.post<{ token: string }>(`/machines/setups/${id}/token`, choices);
}

export function useMachinePairPreview() {
  return useMutation({
    mutationFn: (code: string) =>
      api.post<MachineSetup>("/machines/pair/preview", { code }),
  });
}

export function useMachinePairDecision() {
  return useMutation({
    mutationFn: (body: {
      code: string;
      approve: boolean;
      automatic_updates?: boolean;
    }) => api.post<MachineSetup>("/machines/pair/decide", body),
  });
}

export function useMachineSettings(id: string) {
  const query = useQueryClient();
  return useMachineOwnerMutation({
    mutationFn: ({
      owner,
      ...body
    }: {
      owner: string;
      machine_confirm: "none" | "changes" | "all";
      allow_single_user_saved_logins: boolean;
      acknowledge_single_user_risk: boolean;
    }) =>
      apiClient(`/nodes/${encodeURIComponent(id)}/machine-settings`, {
        method: "PUT",
        body,
        ...machineAuthority(owner),
      }),
    onSuccess: (_response, { owner }) => {
      if (useAuthStore.getState().user?.id === owner)
        return query.invalidateQueries({ queryKey: ["nodes"] });
    },
  });
}

export interface MachineDesktopMetadata {
  readonly display?: "secure" | "dev";
  readonly node_id: string;
  readonly session_id: string;
  readonly conversation_id: string | null;
  readonly status: string;
  readonly reason: string | null;
  readonly context_id?: string | null;
}

/**
 * A conversation's machine desktops. Agents open them during a turn, so an
 * idle thread with none polls nothing; the list is re-read when a turn ends.
 */
export function useMachineDesktops(conversation: string, turnActive = false) {
  const queryClient = useQueryClient();
  const queryKey = ["machine-desktops", conversation];
  const wasActive = useRef(turnActive);
  useEffect(() => {
    if (wasActive.current && !turnActive) {
      void queryClient.invalidateQueries({ queryKey, exact: true });
    }
    wasActive.current = turnActive;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [turnActive, conversation]);
  return useQuery({
    queryKey,
    queryFn: () =>
      api.get<MachineDesktopMetadata[]>(
        `/assistant/nyxagent/machines?${new URLSearchParams({ conversation_id: conversation })}`,
      ),
    enabled: Boolean(conversation),
    refetchInterval: (query) =>
      turnActive || query.state.data?.length ? 5000 : false,
  });
}

/** One entry per open desktop (machine, context and display) in a conversation. */
export function useConversationDesktops(conversation: string, turnActive = false) {
  const machines = useMachineDesktops(conversation, turnActive);
  return [
    ...new Map(
      (machines.data ?? []).map((machine) => [conversationDesktopKey(machine), machine]),
    ).values(),
  ];
}

export function conversationDesktopKey(machine: MachineDesktopMetadata): string {
  return `${machine.node_id}:${machine.context_id ?? "legacy"}:${machine.display ?? "secure"}`;
}

export function useMachineUpdates() {
  return useQuery({
    queryKey: ["machine-updates"],
    queryFn: () => api.get<MachineUpdateStatus[]>("/machines/updates"),
    refetchInterval: 3000,
  });
}

export function useStartMachineUpdate(id: string) {
  const query = useQueryClient();
  return useMutation({
    mutationFn: () =>
      api.post<{ status: string; reason?: string }>(
        `/machines/${id}/update`,
        {},
      ),
    onSuccess: () => query.invalidateQueries({ queryKey: ["machine-updates"] }),
  });
}

export function useMachineUpdatePolicy(id: string) {
  const query = useQueryClient();
  return useMutation({
    mutationFn: (automatic: boolean) =>
      api.put(`/machines/${id}/update-policy`, { automatic }),
    onSuccess: () => query.invalidateQueries({ queryKey: ["machine-updates"] }),
  });
}

export function useVerifiedUpdaterImage() {
  return useQuery({
    queryKey: ["machine-updater-image"],
    queryFn: () =>
      api.get<{ version: string; image: string | null; status: string }>(
        "/machines/updater-image",
      ),
    refetchInterval: (query) => (query.state.data?.image ? 3_600_000 : 5000),
  });
}
