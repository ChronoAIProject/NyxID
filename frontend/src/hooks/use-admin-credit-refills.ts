import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import {
  createRefillSchema,
  refillJobSchema,
  type CreateRefill,
  type RefillJob,
} from "@/schemas/credit-refills";
import { offerErrorReason } from "./use-credit-offers";
import { useBillingIdentityRevision } from "./use-wallet-readiness";

export const refillsPath = "/admin/credits/refills";

export function unfinished(job: RefillJob) {
  return (
    job.state === "previewing" ||
    job.state === "ready" ||
    job.state === "running"
  );
}

async function readJob(response: Promise<unknown>, id: string) {
  const job = refillJobSchema.parse(await response);
  if (job.id !== id) throw new Error("Unexpected refill");
  return job;
}

export function useRefillJob(id: string) {
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: [refillsPath, revision, id],
    queryFn: () => readJob(api.get(`${refillsPath}/${id}`), id),
    retry: false,
    gcTime: 0,
    staleTime: 2000,
    refetchInterval: ({ state }) =>
      !state.error && state.data && unfinished(state.data) ? 2000 : false,
  });
}

export type RefillWrite =
  CreateRefill | { id: string; action: "confirm" | "stop" };

export function useRefillWrite() {
  const client = useQueryClient();
  const revision = useBillingIdentityRevision();
  return useMutation({
    retry: false,
    networkMode: "always",
    mutationFn: async (request: RefillWrite) => {
      if ("action" in request) {
        const { id, action } = request;
        return readJob(api.post(`${refillsPath}/${id}/${action}`, {}), id);
      }
      const job = refillJobSchema.parse(
        await api.post(refillsPath, createRefillSchema.parse(request)),
      );
      if (job.schedule_id !== request.schedule_id)
        throw new Error("Unexpected schedule");
      return job;
    },
    onSuccess: async (job) => {
      const queryKey = [refillsPath, revision, job.id];
      await client.cancelQueries({ queryKey });
      client.setQueryData(queryKey, job);
    },
    onSettled: (_, error, request) => {
      void client.invalidateQueries({
        queryKey: [refillsPath, revision, "page"],
      });
      if (
        offerErrorReason(error) === "stale" ||
        offerErrorReason(error) === "invalid_state"
      )
        void client.invalidateQueries({
          queryKey: ["admin", "credits", "schedules"],
        });
      if (error && "action" in request)
        void client.invalidateQueries({
          queryKey: [refillsPath, revision, request.id],
        });
    },
  });
}
