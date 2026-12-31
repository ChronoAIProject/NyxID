import { createContext } from "react";

/**
 * Where the open agent's "Threads" menu sits: a slot in the chat header. The
 * sidebar owns the threads and every row action, so it renders the menu there
 * whether the sidebar itself is open, a rail or behind the mobile drawer.
 */
export const AssistantThreadsContext = createContext<HTMLElement | null>(null);

/** Registers a header's slot with the shell (`AssistantThreadsSlot`). */
export const AssistantThreadsSlotContext = createContext<((slot: HTMLElement | null) => void) | null>(null);

/** A mobile drawer browses an agent's threads before navigating to a conversation. */
export const AssistantMobileThreadsContext = createContext(false);
