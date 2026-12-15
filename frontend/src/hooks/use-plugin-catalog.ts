import { useEffect, useState } from "react";
import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import type { CatalogEntry, CatalogListResponse, KeyInfo } from "@/types/keys";

const PAGE_SIZE = 24;

export function usePluginCatalog(input: string) {
  const owner = useAuthStore((s) => s.user?.id);
  const trimmed = input.trim();
  const [query, setQuery] = useState(trimmed);
  useEffect(() => {
    const timer = setTimeout(() => setQuery(trimmed), 250);
    return () => clearTimeout(timer);
  }, [trimmed]);

  const result = useInfiniteQuery({
    queryKey: ["catalog", "browse", owner, query],
    initialPageParam: "",
    queryFn: async ({ pageParam, signal }): Promise<CatalogListResponse> => {
      const params = new URLSearchParams({ limit: String(PAGE_SIZE) });
      if (query) params.set("q", query);
      if (pageParam) params.set("cursor", pageParam);
      const page = await api.get<CatalogListResponse>(`/catalog?${params}`, { signal });
      // Older replicas ignore both limit and q. Only filter an oversized
      // legacy response locally, so a server-side category match survives.
      if (!query || page.entries.length <= PAGE_SIZE) return page;
      const term = query.toLowerCase();
      return {
        entries: page.entries.filter((entry) =>
          [entry.name, entry.slug, entry.description, "Connector"].some((field) =>
            field?.toLowerCase().includes(term),
          ),
        ),
      };
    },
    getNextPageParam: (last) => last.next_cursor,
    enabled: Boolean(owner),
    gcTime: 0,
    retry: false,
  });
  return { ...result, debouncing: query !== trimmed };
}

export function useConnectedCatalog(keys: readonly KeyInfo[]) {
  const owner = useAuthStore((s) => s.user?.id);
  const slugs = [...new Set(keys.flatMap((key) =>
    !key.auto_connected && key.credential_binding !== "platform" && key.catalog_service_slug
      ? [key.catalog_service_slug] : [],
  ))].sort();
  return useQuery({
    queryKey: ["catalog", "connected", owner, slugs],
    enabled: Boolean(owner) && slugs.length > 0,
    queryFn: async ({ signal }) => {
      const entries: CatalogEntry[] = [];
      for (let offset = 0; offset < slugs.length; offset += PAGE_SIZE) {
        const params = new URLSearchParams({ slugs: slugs.slice(offset, offset + PAGE_SIZE).join(",") });
        const page = await api.get<CatalogListResponse>(`/catalog?${params}`, { signal });
        entries.push(...page.entries);
      }
      return entries;
    },
  });
}

export function useModelCatalog(open: boolean) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["catalog", "models", owner],
    enabled: Boolean(owner) && open,
    queryFn: async ({ signal }) =>
      (await api.get<CatalogListResponse>("/catalog?models_only=true", { signal })).entries,
  });
}
