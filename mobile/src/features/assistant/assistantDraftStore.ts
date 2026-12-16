import { createStore } from "zustand/vanilla";
import type { AssistantUploadSession } from "./AssistantUploadSession";
import { getAuthAccountId } from "../../lib/auth/authAccount";
import { getAuthEpoch } from "../../lib/auth/authEpoch";

type DraftEntry = { value: unknown; revision: number; dispose?: () => void };

/** Session-only drafts are scoped to an account and never written to disk. */
export function createAssistantDraftStore(epoch: () => number) {
  const store = createStore(() => ({
    owner: epoch(),
    rows: new Map<string, DraftEntry>(),
  }));
  let revision = 0;

  function clear() {
    const { rows } = store.getState();
    store.setState({ owner: epoch(), rows: new Map() });
    rows.forEach((row) => row.dispose?.());
  }

  function sync() {
    if (store.getState().owner !== epoch()) clear();
  }

  function current(key: string) {
    const { owner, rows } = store.getState();
    return owner === epoch() ? rows.get(key) : undefined;
  }

  return {
    subscribe: store.subscribe,
    text(key: string): string {
      const value = current(key)?.value;
      return typeof value === "string" ? value : "";
    },
    revision(key: string): number {
      return current(key)?.revision ?? 0;
    },
    get<T>(key: string): T | undefined {
      sync();
      return current(key)?.value as T | undefined;
    },
    set<T>(key: string, value: T, dispose?: () => void) {
      sync();
      const rows = new Map(store.getState().rows);
      rows.set(key, { value, dispose, revision: ++revision });
      store.setState({ rows });
    },
    delete(key: string) {
      sync();
      const { rows: previous } = store.getState();
      if (!previous.has(key)) return;
      const rows = new Map(previous);
      rows.delete(key);
      store.setState({ rows });
    },
    moveText(from: string, to: string) {
      sync();
      const entry = current(from);
      if (from === to || !entry || typeof entry.value !== "string") return;
      const rows = new Map(store.getState().rows);
      rows.delete(from);
      // A destination already edited by another composer owns its text.
      if (!rows.has(to)) rows.set(to, entry);
      store.setState({ rows });
    },
    clear,
  };
}
export const assistantDraftStore = createAssistantDraftStore(getAuthEpoch);

export function assistantDraftKey(
  agentId?: string,
  conversationId?: string,
  draftId?: string,
  home = false,
) {
  if (conversationId) return JSON.stringify(["private", conversationId]);
  if (home) return "nyxbot-home";
  return JSON.stringify(["private", agentId ?? "nyxbot", draftId ?? "new"]);
}

/** Release an explicitly discarded draft or the attachments of a removed chat. */
const discards = new Map<string, Promise<void>>();
export function pendingUploadDiscard(owner: string, key: string) {
  return discards.get(JSON.stringify([owner, key]));
}

export function discardUploadDraft(owner: string | null, key: string) {
  if (!owner || getAuthAccountId() !== owner) return Promise.resolve();
  const epoch = getAuthEpoch();
  const operationKey = JSON.stringify([owner, key]);
  const pending = discards.get(operationKey);
  if (pending) return pending;

  const operation = (async () => {
    const session = assistantDraftStore.get<AssistantUploadSession>(`uploads:${key}`);
    await session?.prepareDiscard();
    const { discardStoredUploadDraft, uploadDraftAuthority } = await import("./uploadDraftStorage");
    const guard = uploadDraftAuthority(owner, epoch);
    guard();
    await discardStoredUploadDraft(owner, key, epoch);
    guard();
    assistantDraftStore.get<AssistantUploadSession>(`uploads:${key}`)?.suspend();
    assistantDraftStore.delete(`uploads:${key}`);
    assistantDraftStore.delete(`text:${key}`);
  })().finally(() => discards.delete(operationKey));
  discards.set(operationKey, operation);
  return operation;
}
