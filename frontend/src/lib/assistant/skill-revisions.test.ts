import { describe, expect, it } from "vitest";
import { mergeByRevision, newer } from "./skill-revisions";
import { skillRun } from "./__fixtures__/skill-records";

describe("the skill revision rule", () => {
  it("keeps the highest revision and never replaces newer with older", () => {
    const current = skillRun({ revision: 5, state: "waiting" });
    expect(newer(current, skillRun({ revision: 4, state: "running" }))).toBe(current);
    const later = skillRun({ revision: 6, state: "done" });
    expect(newer(current, later)).toBe(later);
    expect(newer(undefined, later)).toBe(later);
  });

  it("takes an equal revision's newer derived fields but keeps an identical object", () => {
    const current = skillRun({ revision: 5 });
    expect(newer(current, skillRun({ revision: 5 }))).toBe(current);
    const stale = skillRun({ revision: 5, stale: "pin_changed", actions: { stop: false, resume: false, retry: false } });
    expect(newer(current, stale)).toBe(stale);
  });

  it("merges by ID and keeps records only the existing list has", () => {
    const kept = skillRun({ id: "older-page", revision: 3 });
    const shown = skillRun({ id: "run-1", revision: 7 });
    const merged = mergeByRevision([kept, shown], [skillRun({ id: "run-1", revision: 6 }), skillRun({ id: "new", revision: 1 })]);
    expect(merged.map((run) => `${run.id}:${String(run.revision)}`)).toEqual(["older-page:3", "run-1:7", "new:1"]);
    expect(merged[1]).toBe(shown);
  });
});
