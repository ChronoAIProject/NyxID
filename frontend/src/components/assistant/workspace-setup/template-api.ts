import { z } from "zod";
import { guard, planIssue, type Scope } from "@/hooks/use-workspace-setup";
import { ApiError } from "@/lib/api-error";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import { skillPublisher, templateContent } from "@/schemas/workspace-setup";
import { useAuthStore } from "@/stores/auth-store";

const words = z.string();
export const review = z.discriminatedUnion("decision", [
  z.object({
    decision: z.literal("share"), digest: words, content: templateContent, organization: words.nullish(),
    change: z.object({ template_id: z.uuid(), version: z.number(), organization_id: words.nullish(),
      operation: z.enum(["link", "organization", "renew", "stop"]) }),
  }),
  z.object({ decision: z.literal("delete"), digest: words, name: words }),
  z.object({
    decision: z.literal("save"), digest: words, shared: z.boolean().optional(),
    content: templateContent, skill_publishers: z.record(z.string(), skillPublisher).optional(),
    findings: z.array(z.discriminatedUnion("kind", [
      z.object({ kind: z.literal("credential"), path: words }),
      z.object({ kind: z.literal("identifier"), path: words, text: words }),
    ])),
  }),
]);

export async function templateRequest(scope: Scope, body: object, signal?: AbortSignal) {
  function check() {
    guard(scope);
    const user = useAuthStore.getState().user;
    if (!user || !userHasFeature(user, FEATURE_FLAG.ASSISTANT_WORKSPACE_TEMPLATES) ||
        !userHasFeature(user, FEATURE_FLAG.ASSISTANT_GUILD)) throw new Error("403");
  }
  try {
    check();
    const result = await assistantJson<unknown>("/assistant/nyxagent/workspaces/templates", {
      method: "POST", signal, reportErrors: false, authorityGuard: check,
      body,
    });
    check();
    return result;
  } catch (error) {
    check();
    const problem = error instanceof ApiError && error.status === 400 && planIssue(error.errorResponse);
    if (problem) throw problem;
    throw new Error(error instanceof ApiError ? String(error.status) : "unavailable");
  }
}

export type TemplateReview = z.infer<typeof review>;
