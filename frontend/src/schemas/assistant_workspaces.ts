import { z } from "zod";

const id = (prefix: string) => z.string().regex(new RegExp(`^${prefix}_[0-7][0-9a-hjkmnp-tv-z]{25}$`));
export const workspaceId = id("wsp");
export const itemId = id("wrk");
const actor = z.object({ type: z.string(), id: z.string().optional() });
const access = z.enum(["invite_only","members"]);
export type Access = z.infer<typeof access>;
export const memberId = id("mem");
export const membership = z.object({
  id: workspaceId, name: z.string(), role: z.string(), owner: actor, state: z.string(), entered: z.boolean(),
});
export const directory = z.object({
  workspaces: membership.array(),
  can_create_for: z.array(z.object({ id: z.string(), name: z.string() })),
  organizations: z.record(z.string(), z.string()),
});
export const workspace = z.object({
  id: workspaceId, name: z.string(), owner: actor, state: z.string(), revision: z.number().int().positive(), organization_access: access.nullish(),
});
export const agent = z.object({
  id: id("agt"), name: z.string(), runtime_id: id("rtm"), owner: actor,
  state: z.string(), enabled: z.boolean(),
});
export const member = z.object({ id: memberId, display_name: z.string() });
export const connection = z.object({ runtime_id: id("rtm"), delivery_state: z.string() });
const result = z.object({ summary: z.string() }).nullish();
const failure = z.object({ message: z.string() }).nullish();
export const workItem = z.object({
  id: itemId, key: z.string(), title: z.string(), goal: z.string(), status: z.string(),
  assignee: actor.nullish(), result, failure,
  acceptance_criteria: z.array(z.string()), blocked_by: z.array(itemId),
  holds: z.array(z.string()),
  waiting_for: z.object({ type: z.string(), reason: z.string().nullish(), until: z.string().nullish() }).nullish(),
});
export const run = z.object({
  id: id("run"), state: z.string(), holder: actor, started_at: z.string(),
  progress: z.object({ message: z.string(), percent: z.number().nullish() }).nullish(),
  note: z.string().nullish(), result, failure,
});
export const message = z.object({ id: id("gdn"), from: actor, text: z.string(), created_at: z.string() });
export const comment = z.object({ id: id("cmt"), author: actor, text: z.string(), created_at: z.string() });
export const question = z.object({
  id: id("ask"), from: actor, to: actor, state: z.string(),
  body: z.object({
    kind: z.string(), text: z.string().optional(), choices: z.array(z.string()).optional(),
    detail: z.string().nullish(), reason: z.string().optional(), declined_reason: z.string().nullish(),
  }),
  answer: z.object({
    text: z.string().optional(), verdict: z.string().optional(), feedback: z.string().optional(),
    choice: z.string().optional(), note: z.string().optional(),
  }).nullish(),
});
export const position = z.string().regex(/^\d{19}$/);
export function page<T>(row: z.ZodType<T>) {
  return z.object({
    items: z.array(row).max(30), next_cursor: z.string().max(512).nullish(), as_of: position.nullish(),
  });
}

export type Actor = z.infer<typeof actor>;
export type Membership = z.infer<typeof membership>;
export type Agent = z.infer<typeof agent>;
export type Item = z.infer<typeof workItem>;
export type Question = z.infer<typeof question>;
export type Action =
  | { kind: "new_workspace"; name: string; key_prefix: string; organization?: string; access?: Access }
  | { kind: "settings"; name: string; revision: number; access?: Access }
  | { kind: "create"; title: string; goal: string; assignee?: string }
  | { kind: "comment"; item: string; text: string }
  | { kind: "cancel"; item: string; reason: string }
  | { kind: "answer"; ask: string; text: string }
  | { kind: "review"; ask: string; approve: boolean; feedback: string };
