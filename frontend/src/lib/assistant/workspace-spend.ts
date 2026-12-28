import { decimalCredits, parseCredits } from "@/lib/credits";

// Guild stores integer millionths. Billing helpers operate in picocredits.
const picoPerMicro = 1_000_000n;
export const highestMicros = 9_007_199_254_740_991n;
const defaultGoal = "20000000";
const defaultPeriod = "100000000";

export function creditsFromMicros(value: string | bigint) {
  return decimalCredits(BigInt(value) * picoPerMicro);
}

export function spendFields(limits?: { goal?: string | null; period?: string | null }) {
  return {
    goal: creditsFromMicros(limits?.goal ?? defaultGoal),
    period: creditsFromMicros(limits?.period ?? defaultPeriod),
  };
}

export type SpendFields = ReturnType<typeof spendFields>;

function micros(text: string) {
  if (!/^[0-9]{1,10}(?:[.][0-9]{1,6})?$/.test(text)) return;
  const n = parseCredits(text) / picoPerMicro;
  if (n <= highestMicros) return n;
}

export function spendChanges(initial: SpendFields, input: SpendFields, maximum?: bigint) {
  const goal = micros(input.goal);
  const period = micros(input.period);
  const over = period != null && maximum != null && period > maximum && period !== micros(initial.period);
  const goal_credits = goal != null && goal !== micros(initial.goal) ? creditsFromMicros(goal) : undefined;
  const period_credits = period != null && period !== micros(initial.period) ? creditsFromMicros(period) : undefined;
  return {
    invalid: goal == null || period == null || over,
    invalidGoal: goal == null, invalidPeriod: period == null, over,
    goal_credits, period_credits,
  };
}

export function spendMaximum(daily: string, seconds: number) {
  const scaled = BigInt(daily) * BigInt(Math.max(seconds, 86400)) / 86400n;
  return scaled < highestMicros ? scaled : highestMicros;
}

export function refusedMaximum(response: object) {
  if (!("maximum_micros" in response)) return;
  const n = response.maximum_micros;
  if (typeof n === "string" && /^[0-9]{1,16}$/.test(n) && BigInt(n) <= highestMicros) return BigInt(n);
}
