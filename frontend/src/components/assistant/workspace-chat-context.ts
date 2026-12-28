import { createContext, useContext } from "react";

export const WorkspaceChatContext = createContext<((target: string, opener: HTMLElement) => void) | null>(null);

export function useOpenWorkspaceChat() {
  return useContext(WorkspaceChatContext);
}
