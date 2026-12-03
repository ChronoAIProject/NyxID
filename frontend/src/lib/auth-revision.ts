// A profile refresh for the same account also supersedes older auth results.
let revision = 0;

export function getAuthRevision(): number {
  return revision;
}

export function advanceAuthRevision(): void {
  revision += 1;
}
