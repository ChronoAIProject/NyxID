import assert from "node:assert/strict";
import test from "node:test";
import { limitsPatch, nyxbotLimitsSchema } from "./nyxbotLimits";

const baseline = nyxbotLimitsSchema.parse({
  max_auto_continuations: 8,
  max_auto_continuations_limit: 32,
  max_live_subagents: 5,
  max_live_subagents_limit: 10,
  max_concurrent_subagent_turns: 3,
  max_concurrent_subagent_turns_limit: 10,
  max_group_handoffs: 6,
  max_group_handoffs_limit: 24,
  max_group_handoffs_per_hour: 60,
  max_group_handoffs_per_hour_limit: 600,
});

test("only edited limits are sent even when another field changed", () => {
  assert.deepEqual(limitsPatch(
    { max_auto_continuations: "0" },
    baseline,
    { ...baseline, max_group_handoffs: 9 },
  ), { patch: { max_auto_continuations: 0 } });
});

test("refuses newer edits to the edited field and revalidates a changed ceiling", () => {
  assert.deepEqual(limitsPatch(
    { max_concurrent_subagent_turns: "4" },
    baseline,
    { ...baseline, max_concurrent_subagent_turns: 2 },
  ), { error: "conflict" });
  assert.deepEqual(limitsPatch(
    { max_concurrent_subagent_turns: "4" },
    baseline,
    { ...baseline, max_concurrent_subagent_turns_limit: 3 },
  ), { error: "range", field: "max_concurrent_subagent_turns" });
});
