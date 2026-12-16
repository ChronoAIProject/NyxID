import { z } from "zod";
import { automationTimezoneSchema } from "../../features/automations/automationContracts";
import type { RequestOptions } from "./authenticatedTransport";

const settingsPath = "/assistant/nyxagent/settings";

// Match assistant_settings_service::update. The server validates every write.
export const automationBudgetLimits = {
  schedule_minimum_minutes: { min: 5, max: 1440 },
  trigger_runs_per_hour: { min: 1, max: 300 },
  trigger_runs_per_day: { min: 1, max: 3000 },
} as const;

export type AutomationBudgetField = keyof typeof automationBudgetLimits;

function budget(field: AutomationBudgetField) {
  const { min, max } = automationBudgetLimits[field];
  return z.number().int().min(min).max(max);
}

const settingsFields = {
  timezone: automationTimezoneSchema,
  schedule_minimum_minutes: budget("schedule_minimum_minutes"),
  trigger_runs_per_hour: budget("trigger_runs_per_hour"),
  trigger_runs_per_day: budget("trigger_runs_per_day"),
};

const settingsSchema = z.object({
  ...settingsFields,
  timezone: settingsFields.timezone.nullable(),
});

const patchSchema = z
  .strictObject(settingsFields)
  .partial()
  .refine((patch) => Object.values(patch).some((value) => value !== undefined));

export type AutomationPreferences = z.infer<typeof settingsSchema>;
export type AutomationPreferencesPatch = z.infer<typeof patchSchema>;

type JsonRequest = (path: string, options?: RequestOptions) => Promise<unknown>;

export function createAutomationPreferencesApi(request: JsonRequest) {
  return {
    async get(authorityGuard: () => void, signal?: AbortSignal) {
      return settingsSchema.parse(
        await request(settingsPath, { signal, authorityGuard }),
      );
    },
    async update(
      patch: AutomationPreferencesPatch,
      authorityGuard: () => void,
    ) {
      const body = patchSchema.parse(patch);
      return settingsSchema.parse(
        await request(settingsPath, {
          method: "PUT",
          body,
          authorityGuard,
          retryOnAuthFailure: false,
        }),
      );
    },
  };
}
