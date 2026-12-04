export interface BlogMedia { url: string; filename: string; sha256: string; mime: string; extension: string; bytes: Buffer }
export function loadBlogBundle(snapshotFile: string): Promise<{ snapshot: unknown; media: BlogMedia[] }>;
