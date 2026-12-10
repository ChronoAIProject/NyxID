import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { api, calls, failure, replies, show } from "./agent-skills.request-fixture";

it("tests a pin only on request and shows what the agent reads", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills/skill-id/preview`] = [{
    status: 200,
    body: { skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64), disabled: false, description: "Research guide", size_bytes: 1000, readable: true, excerpt: "# Research\nStep one" },
  }];
  await show();
  await screen.findByText("Research guide", { selector: "[data-grouped-footer] > p" });
  expect(calls("GET", `${api}/skills/skill-id/preview`)).toHaveLength(0);
  await user.click(screen.getByRole("button", { name: "Check access to research" }));
  expect(await screen.findByText("Package readable: the agent reads research 1.0.0 (1,000 bytes).")).toBeVisible();
  expect(screen.getByLabelText("research SKILL.md excerpt")).toHaveTextContent("# Research Step one");
  expect(calls("GET", `${api}/skills/skill-id/preview`)).toHaveLength(1);
});

it("reports a disabled pin and a failed test", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills/skill-id/preview`] = [
    { status: 200, body: { skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64), disabled: true, description: "Research guide", size_bytes: 1000, readable: false, excerpt: "" } },
    failure(409, "conflict", "Ornn now serves different content for this pinned version; reattach the skill"),
  ];
  await show();
  await user.click(await screen.findByRole("button", { name: "Check access to research" }));
  expect(await screen.findByText("research 1.0.0 is disabled, so the agent does not read it. Enable it to use it again.")).toBeVisible();
  // A second click on the same pin runs the test again.
  await user.click(screen.getByRole("button", { name: "Check access to research" }));
  expect(await screen.findByText("Could not read skill: Ornn now serves different content for this pinned version; reattach the skill")).toBeVisible();
  expect(calls("GET", `${api}/skills/skill-id/preview`)).toHaveLength(2);
});
