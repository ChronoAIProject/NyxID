import { z } from "zod";
import { requestJson } from "../../lib/api/http";
export const cloudSandboxFeature = "assistant:cma-sandboxes";

export function sandboxWebPath(id?: string) {
  return id === undefined
    ? "/assistant/sandboxes"
    : `/assistant/sandboxes/${encodeURIComponent(id)}`;
}

const sandboxPage = z.object({
  sandboxes: z.array(
    z.object({
      id: z.string().regex(/^[A-Za-z0-9_-]{1,256}$/),
      label: z.string(),
      admission_state: z.string(),
      observation_state: z.string(),
    }),
  ),
  inventory_complete: z.boolean(),
  conflict: z.boolean(),
  next_cursor: z.string().min(1).max(1024).nullish(),
});

export async function listCloudSandboxes(signal?: AbortSignal) {
  const sandboxes = new Map<
    string,
    z.infer<typeof sandboxPage>["sandboxes"][number]
  >();
  const seen = new Set<string>();
  let complete = true;
  let cursor: string | undefined;
  for (let page = 0; page < 20; page++) {
    const base = "/assistant/nyxagent/sandboxes";
    const path = cursor ? `${base}?cursor=${encodeURIComponent(cursor)}` : base;
    const result = sandboxPage.parse(await requestJson(path, { signal }));
    for (const sandbox of result.sandboxes) sandboxes.set(sandbox.id, sandbox);
    complete &&= result.inventory_complete && !result.conflict;
    cursor = result.next_cursor ?? undefined;
    if (!cursor || seen.has(cursor)) break;
    seen.add(cursor);
  }
  return { sandboxes: [...sandboxes.values()], complete: complete && !cursor };
}
