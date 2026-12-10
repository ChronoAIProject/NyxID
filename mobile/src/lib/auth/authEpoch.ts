// Changes on account admission/logout, not ordinary access-token refresh.
let generation = 0;
const listeners = new Set<() => void>();

export function getAuthEpoch(): number {
  return generation;
}

export function subscribeAuthEpoch(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function advanceAuthEpoch(): void {
  generation += 1;
  listeners.forEach((listener) => listener());
}
