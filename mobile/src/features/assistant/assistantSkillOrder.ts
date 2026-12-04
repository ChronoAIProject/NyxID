import type { SkillCard } from "./assistantSkillTypes";

/** Main card first, then alternatives by position. */
export function proposalOrderOf(cards: readonly SkillCard[]): SkillCard[] {
  return [...cards].sort(
    (a, b) =>
      Number(a.role !== "main") - Number(b.role !== "main") ||
      a.position - b.position,
  );
}
