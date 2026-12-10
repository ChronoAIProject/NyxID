import { useSyncExternalStore } from "react";
import { useParams, useSearch } from "@tanstack/react-router";
import { MachineDesktopPanel } from "@/components/assistant/machine-desktop-panel";
import {
  getAssistantIdentityRevision,
  subscribeAssistantIdentity,
} from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";

export function MachineDesktopPage() {
  const identityRevision = useSyncExternalStore(
    subscribeAssistantIdentity,
    getAssistantIdentityRevision,
  );
  const isAuthenticated = useAuthStore((state) => state.isAuthenticated);
  const { nodeId } = useParams({ strict: false }) as { nodeId: string };
  const { conversation_id, display, context_id } = useSearch({ strict: false }) as {
    conversation_id?: string;
    display?: "secure" | "dev";
    context_id?: string;
  };
  return (
    <main className="min-h-dvh bg-background p-4">
      {isAuthenticated && (
        <MachineDesktopPanel
          key={identityRevision}
          nodeId={nodeId}
          conversationId={conversation_id}
          initialDisplay={display}
          initialContextId={context_id}
        />
      )}
    </main>
  );
}
