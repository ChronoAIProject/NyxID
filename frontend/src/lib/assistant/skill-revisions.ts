/**
 * The revision rule for skill cards and runs (#2331): per ID, keep the
 * highest revision seen across history polls, live refreshes and route
 * responses, so an older answer never replaces a newer one. An equal
 * revision takes the latest observation (derived fields such as `actions`
 * and `stale` can change without a stored change) but keeps the previous
 * object when nothing differs, so unchanged rows are not re-rendered.
 */
export interface Revisioned {
  readonly id: string;
  readonly revision: number;
}

export function newer<T extends Revisioned>(current: T | undefined, incoming: T): T {
  if (!current) return incoming;
  if (incoming.revision < current.revision) return current;
  if (incoming.revision === current.revision && JSON.stringify(current) === JSON.stringify(incoming)) {
    return current;
  }
  return incoming;
}

/** Merge `incoming` into `existing` by the revision rule; records only in `existing` stay. */
export function mergeByRevision<T extends Revisioned>(
  existing: readonly T[],
  incoming: readonly T[],
): T[] {
  const merged = new Map(existing.map((record) => [record.id, record]));
  for (const record of incoming) merged.set(record.id, newer(merged.get(record.id), record));
  return [...merged.values()];
}
