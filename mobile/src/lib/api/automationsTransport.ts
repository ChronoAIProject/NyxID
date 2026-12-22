import { localizedError } from "../../i18n/localizedError";
import type { RequestOptions } from "./authenticatedTransport";
import {
  automationChannelChatListSchema,
  automationChannelListSchema,
  automationIdSchema,
  automationListSchema,
  automationRunSchema,
  automationRunsPath,
  automationRunsSchema,
  automationSchedulePreviewSchema,
  automationSchema,
  automationSetupSchema,
  automationSettingsSchema,
  createAutomationResultSchema,
  createAutomationSchema,
  deleteAutomationResultSchema,
  scheduleSchema,
  updateAutomationResultSchema,
  updateAutomationSchema,
  type AutomationRunsCursor,
  type AutomationSchedule,
  type CreateAutomationInput,
  type UpdateAutomationInput,
} from "../../features/automations/automationContracts";

type JsonRequest = (path: string, options?: RequestOptions) => Promise<unknown>;
export type AutomationRequestContext = Pick<
  RequestOptions,
  "signal" | "expectedAccountId" | "authorityGuard" | "beforeSend"
>;

type RequestContext = AbortSignal | AutomationRequestContext;
const channelPath = "/assistant/nyxagent/channels";

function contextOptions(context?: RequestContext): AutomationRequestContext {
  return context && "aborted" in context
    ? { signal: context }
    : (context ?? {});
}

function automationPath(id: string): string {
  return `/triggers/${automationIdSchema.parse(id)}`;
}

export function createAutomationsApi(request: JsonRequest) {
  function write(
    path: string,
    method: "POST" | "PATCH" | "DELETE",
    context?: RequestContext,
    body?: unknown,
  ) {
    return request(path, {
      ...contextOptions(context),
      method,
      ...(body === undefined ? {} : { body }),
      retryOnAuthFailure: false,
    });
  }

  return {
    async list(signal?: AbortSignal, orgId?: string) {
      const suffix = orgId
        ? `?${new URLSearchParams({ org_id: automationIdSchema.parse(orgId) })}`
        : "";
      return automationListSchema.parse(
        await request(`/triggers${suffix}`, { method: "GET", signal }),
      );
    },
    async detail(id: string, context?: RequestContext) {
      const row = automationSchema.parse(
        await request(automationPath(id), {
          ...contextOptions(context),
          method: "GET",
        }),
      );
      if (row.id !== id)
        throw localizedError(
          "The server returned a different automation. Please reload.",
        );
      return row;
    },
    async runDetail(id: string, runId: string, signal?: AbortSignal) {
      const path = `${automationPath(id)}/runs/${automationIdSchema.parse(runId)}`;
      const run = automationRunSchema.parse(
        await request(path, { method: "GET", signal }),
      );
      if (run.id !== runId)
        throw localizedError(
          "The server returned a different run. Please reload.",
        );
      return run;
    },
    async runs(
      id: string,
      cursor?: AutomationRunsCursor,
      signal?: AbortSignal,
    ) {
      return automationRunsSchema.parse(
        await request(automationRunsPath(id, cursor), {
          method: "GET",
          signal,
        }),
      );
    },
    async settings(signal?: AbortSignal) {
      return automationSettingsSchema.parse(
        await request("/assistant/nyxagent/settings", {
          method: "GET",
          signal,
        }),
      );
    },
    async create(input: CreateAutomationInput, context?: RequestContext) {
      return createAutomationResultSchema.parse(
        await write(
          "/triggers",
          "POST",
          context,
          createAutomationSchema.parse(input),
        ),
      );
    },
    async update(
      id: string,
      input: UpdateAutomationInput,
      context?: RequestContext,
    ) {
      const result = updateAutomationResultSchema.parse(
        await write(
          automationPath(id),
          "PATCH",
          context,
          updateAutomationSchema.parse(input),
        ),
      );
      if (result.trigger.id !== id)
        throw localizedError(
          "The server returned a different automation. Please reload.",
        );
      return result;
    },
    async runNow(id: string, context?: RequestContext) {
      return automationRunSchema.parse(
        await write(`${automationPath(id)}/run`, "POST", context),
      );
    },
    async cancelRun(id: string, runId: string, context?: RequestContext) {
      const run = automationRunSchema.parse(
        await write(
          `${automationPath(id)}/runs/${automationIdSchema.parse(runId)}/cancel`,
          "POST",
          context,
        ),
      );
      if (run.id !== runId)
        throw localizedError(
          "The server returned a different run. Please reload.",
        );
      return run;
    },
    async remove(id: string, context?: RequestContext) {
      return deleteAutomationResultSchema.parse(
        await write(automationPath(id), "DELETE", context),
      );
    },
    async preview(schedule: AutomationSchedule, context?: RequestContext) {
      return automationSchedulePreviewSchema.parse(
        await write("/triggers/preview", "POST", context, {
          schedule: scheduleSchema.parse(schedule),
        }),
      );
    },
    async setup(id: string, context?: RequestContext) {
      return automationSetupSchema.parse(
        await request(`/triggers/setup/${automationIdSchema.parse(id)}`, {
          ...contextOptions(context),
          method: "GET",
        }),
      );
    },
    async chats(context?: RequestContext) {
      const options = { ...contextOptions(context), method: "GET" } as const;
      const { channel_agents } = automationChannelListSchema.parse(
        await request(channelPath, options),
      );
      const pages = await Promise.all(
        channel_agents.map(
          async ({ id }) =>
            automationChannelChatListSchema.parse(
              await request(
                `${channelPath}/${encodeURIComponent(id)}/chats`,
                options,
              ),
            ).chats,
        ),
      );
      return pages.flat().filter((chat) => chat.allow_posts);
    },
  };
}
