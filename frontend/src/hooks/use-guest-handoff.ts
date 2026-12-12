import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { useAuthStore } from "@/stores/auth-store";
import { nyxBotQueryKeys } from "./use-nyxbot-agents";

export const destinationSchema = z.object({
  node_id: z.string().min(1),
  directory: z.string().startsWith("/").max(1024),
  include_text: z.boolean(),
});
const schema = z.object({
  enabled: z.boolean(),
  eligible: z.boolean(),
  failure: z.string().nullable(),
  machines: z.array(z.object({ id: z.string(), name: z.string() })),
  destination: destinationSchema.nullable(),
});
export type HandoffSettings = z.infer<typeof schema>;

export function useGuestHandoff(id: string) {
  const actor = useAuthStore((s) => s.user?.id);
  const client = useQueryClient();
  const queryKey = [...nyxBotQueryKeys.agents(actor), id, "guest-handoff"];
  const path = `/assistant/nyxagent/agents/${encodeURIComponent(id)}/guest-handoff`;
  const query = useQuery({
    queryKey,
    queryFn: async () => schema.parse(await assistantJson(path)),
    enabled: Boolean(actor),
    retry: false,
  });
  const update = useMutation({
    mutationFn: (body: HandoffSettings["destination"]) =>
      assistantJson(path, body ? { method: "PUT", body } : { method: "DELETE" }),
    onSuccess: () => client.invalidateQueries({ queryKey }),
  });
  return { query, update };
}
