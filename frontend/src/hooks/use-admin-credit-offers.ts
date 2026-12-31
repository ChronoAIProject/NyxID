import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { z } from "zod";
import { api } from "@/lib/api-client";
import {
  adminOfferSchema,
  type AdminOffer,
  type OfferTerms,
} from "@/schemas/credit-offers";
import { useBillingIdentityRevision } from "./use-wallet-readiness";

const root = "/admin/credits/offers";

export function useOfferPage<T extends { next: string | null }>(
  schema: z.ZodType<T>,
  id?: string,
) {
  const revision = useBillingIdentityRevision();
  const [history, setHistory] = useState<string[]>([]);
  const after = history.at(-1);
  const url = id ? `${root}/${id}/claims` : root;
  const query = useQuery({
    queryKey: [root, revision, id, after],
    queryFn: async () =>
      schema.parse(await api.get(after ? `${url}?after=${after}` : url)),
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
  const next = query.data?.next;
  return {
    query,
    first: () => setHistory([]),
    previous: after ? () => setHistory(history.slice(0, -1)) : undefined,
    next: next ? () => setHistory([...history, next]) : undefined,
  };
}

type OfferWrite =
  | { request_id: string; terms: OfferTerms }
  | {
      id: string;
      version: number;
      changes:
        Partial<OfferTerms> | { state: Exclude<AdminOffer["state"], "draft"> };
    };

export function useSaveOffer() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async (request: OfferWrite) => {
      const result =
        "request_id" in request
          ? await api.post(root, {
              request_id: request.request_id,
              ...request.terms,
            })
          : await api.patch(`${root}/${request.id}`, {
              version: request.version,
              ...request.changes,
            });
      return adminOfferSchema.parse(result);
    },
    retry: false,
    networkMode: "always",
    onSettled: () => client.invalidateQueries({ queryKey: [root] }),
  });
}
