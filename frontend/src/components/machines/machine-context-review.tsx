import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { NyxAgentAcknowledgementCard } from "@/components/assistant/nyxagent-acknowledgement-card";
import { useAgentOwnerMutation } from "@/hooks/use-agent-owner-mutation";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { translateUi } from "@/i18n/use-ui-translation";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { nyxAgentAcknowledgementSchema } from "@/schemas/assistant-nyxagent";
import type { MachineContextReceipt } from "@/schemas/machine-access";
import { useAuthStore } from "@/stores/auth-store";

export function MachineContextReview({ receipt }: { readonly receipt: MachineContextReceipt }) {
  const owner = useAuthStore((state) => state.user?.id);
  const client = useQueryClient();
  const { conversation_id: conversationId, acknowledgement_id: cardId } = receipt;
  const key = ["machine-context-review", owner, conversationId, cardId] as const;
  const card = useQuery({
    queryKey: key,
    enabled: Boolean(owner),
    queryFn: async ({ signal }) => {
      const history = await assistantJson<{ acknowledgements: { id: string }[] }>(
        `/assistant/nyxagent/conversations/${encodeURIComponent(conversationId)}?limit=1&card=${encodeURIComponent(cardId)}`,
        { signal },
      );
      return nyxAgentAcknowledgementSchema.parse(history.acknowledgements.find((row) => row.id === cardId));
    },
    retry: false,
  });
  const decision = useAgentOwnerMutation({
    mutationFn: async (choice: "allow" | "deny", guard) => {
      guard();
      return nyxAgentTransport.decide(conversationId, cardId, choice);
    },
    onSettled: (actor) => client.invalidateQueries({ queryKey: nyxBotQueryKeys.agents(actor) }),
  });
  if (card.data && !card.error) {
    return (
      <NyxAgentAcknowledgementCard
        acknowledgement={card.data}
        deciding={decision.isPending}
        onDecision={async (choice) => {
          const result = await decision.mutateAsync(choice);
          client.setQueryData(key, result);
        }}
      />
    );
  }
  return (
    <Link to="/assistant" search={{ c: conversationId, card: cardId }} className="text-primary underline">
      {translateUi("Review owner approval")}
    </Link>
  );
}
