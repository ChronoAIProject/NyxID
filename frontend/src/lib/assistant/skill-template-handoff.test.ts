import { afterEach, beforeEach, expect, it } from "vitest";
import { claimSkillSetup, clearPendingSkillSetup, createSkillSetup, discardUnrelatedSkillSetup } from "./skill-template-handoff";
const slug = "research-paper-writing-rigor";
beforeEach(() => { clearPendingSkillSetup(); sessionStorage.clear(); });
afterEach(() => clearPendingSkillSetup());
it("keeps the selected welcome intent while session restoration and navigation settle", () => {
  const setup = createSkillSetup(slug, "owner");
  discardUnrelatedSkillSetup("/testing/welcome", `?skill=${slug}`);
  expect(claimSkillSetup(setup, "owner")).toBe(true);
  expect(claimSkillSetup(setup, "owner")).toBe(false);
});
it("returning to the gallery clears an unconsumed welcome intent", () => {
  const setup = createSkillSetup(slug, "owner");
  discardUnrelatedSkillSetup("/testing", `?skill=${slug}`);
  expect(claimSkillSetup(setup, "owner")).toBe(false);
});
it("an unrelated template cannot retain the previous intent", () => {
  const setup = createSkillSetup(slug, "owner");
  discardUnrelatedSkillSetup("/testing/welcome", "?skill=research-claim-fidelity-reviewer");
  expect(claimSkillSetup(setup, "owner")).toBe(false);
});
it("keeping the welcome intent never transfers it to a different owner", () => {
  const setup = createSkillSetup(slug, "owner");
  discardUnrelatedSkillSetup("/testing/welcome", `?skill=${slug}`);
  expect(claimSkillSetup(setup, "other-owner")).toBe(false);
});
