import { api, calls, failure, fetchMock, json, pin, replies, show } from "./agent-skills.request-fixture";
import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import { translateUi } from "@/i18n/use-ui-translation";

const previewPath = `${api}/skills/skill-id/preview`;
const preview = {
  skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64),
  disabled: false, description: "Research guide", size_bytes: 1000, readable: true,
  excerpt: "# Research\n<script>Step one</script>",
};
const excerptLabel = "research SKILL.md excerpt";
const checkAccess = () => screen.getByRole("button", { name: translateUi("Check access to {{value1}}", { value1: preview.name }) });
const ownerBoundary = "This preview does not verify the agent's access when it runs.";

afterEach(async () => {
  await act(async () => { await appI18n.changeLanguage("en"); });
});

it.each([
  ["en", "Package readable for you: research 1.0.0 (1,000 bytes).", ownerBoundary],
  ["zh-CN", "你可以读取此技能包：research 1.0.0（1,000 字节）。", "此预览不验证智能体运行时的访问权限。"],
  ["zh-TW", "你可以讀取此技能套件：research 1.0.0（1,000 位元組）。", "此預覽不會驗證智慧體執行時的存取權限。"],
])("previews the pinned package as the owner on request in %s", async (locale, readable, boundary) => {
  await act(async () => { await appI18n.changeLanguage(locale); });
  const user = userEvent.setup();
  replies[`GET ${previewPath}`] = [{ status: 200, body: preview }];
  await show();
  await screen.findByText("Research guide", { selector: "[data-grouped-footer] > p" });
  expect(calls("GET", previewPath)).toHaveLength(0);
  expect(screen.queryByText(readable)).not.toBeInTheDocument();
  expect(screen.queryByText(boundary)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(excerptLabel)).not.toBeInTheDocument();
  const initialRequests = fetchMock.mock.calls.length;

  await user.click(checkAccess());
  const excerpt = await screen.findByLabelText(excerptLabel);
  const result = within(excerpt.closest('[role="status"]')!);
  expect(result.getByText(readable)).toBeVisible();
  expect(result.getByText(boundary)).toBeVisible();
  expect(result.queryByText(/the agent reads|智能体读取的是|智慧體讀取的是/)).not.toBeInTheDocument();
  expect(excerpt).toHaveTextContent("# Research <script>Step one</script>");
  expect(excerpt.querySelector("script")).toBeNull();
  expect(calls("GET", previewPath)).toHaveLength(1);
  expect(fetchMock.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
  expect(fetchMock.mock.calls.slice(initialRequests).map(([url, init]) => [init?.method ?? "GET", url])).toEqual([
    ["GET", previewPath],
  ]);
});

it("reports a disabled pin and a failed test", async () => {
  const user = userEvent.setup();
  replies[`GET ${api}/skills/skill-id/preview`] = [
    { status: 200, body: { skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64), disabled: true, description: "Research guide", size_bytes: 1000, readable: false, excerpt: "" } },
    failure(409, "conflict", "Ornn now serves different content for this pinned version; reattach the skill"),
  ];
  await show();
  await user.click(await screen.findByRole("button", { name: "Check access to research" }));
  expect(await screen.findByRole("status")).toHaveTextContent("research 1.0.0 is disabled, so the agent does not read it. Enable it to use it again.");
  expect(screen.queryByText(ownerBoundary)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(excerptLabel)).not.toBeInTheDocument();
  // A second click on the same pin runs the test again.
  await user.click(screen.getByRole("button", { name: "Check access to research" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not read skill: Ornn now serves different content for this pinned version; reattach the skill");
  expect(screen.queryByText(ownerBoundary)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(excerptLabel)).not.toBeInTheDocument();
  expect(calls("GET", `${api}/skills/skill-id/preview`)).toHaveLength(2);
});

it("uses the owner preview for an enabled built-in skill", async () => {
  const user = userEvent.setup();
  const builtIn = { skill_id: "builtin", name: "NyxBot guide", version: "1.0.0", description: "Built-in guide" };
  replies[`GET ${api}/skills`] = [{ status: 200, body: {
    agent_id: "agent", revision: 4, skills: [pin], metadata: {},
    system_skills: [{ ...builtIn, enabled: true, effective: true, override: null, source: "nyxbot_default", shadowed_by_pin: false }],
  } }];
  const path = `${api}/skills/builtin/preview`;
  replies[`GET ${path}`] = [{ status: 200, body: { ...preview, ...builtIn } }];
  await show();
  await user.click(screen.getByRole("button", { name: "Back to Skills" }));
  expect(calls("GET", path)).toHaveLength(0);
  await user.click(screen.getByRole("button", { name: "Test built-in NyxBot guide" }));
  const result = (await screen.findByLabelText("NyxBot guide SKILL.md excerpt")).closest('[role="status"]');
  expect(result).toHaveTextContent("Package readable for you: NyxBot guide 1.0.0 (1,000 bytes).");
  expect(result).toHaveTextContent(ownerBoundary);
  expect(calls("GET", path)).toHaveLength(1);
  expect(fetchMock.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
});

it("hides the earlier success while rechecking and after a refusal", async () => {
  const user = userEvent.setup();
  replies[`GET ${previewPath}`] = [{ status: 200, body: preview }];
  await show();
  await user.click(checkAccess());
  expect(await screen.findByText(ownerBoundary)).toBeVisible();
  expect(screen.getByLabelText(excerptLabel)).toBeVisible();

  let finishPreview!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => { finishPreview = resolve; });
  const send = fetchMock.getMockImplementation()!;
  fetchMock.mockImplementation((url, init) => url === previewPath ? pending : send(url, init));
  await user.click(checkAccess());
  expect(await screen.findByText("Checking skill access…")).toHaveAttribute("role", "status");
  expect(checkAccess()).toBeDisabled();
  expect(screen.queryByText(ownerBoundary)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(excerptLabel)).not.toBeInTheDocument();

  await act(async () => { finishPreview(json(failure(403, "forbidden", "Skill is not visible"))); });
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not read skill: Skill is not visible");
  expect(screen.queryByText(ownerBoundary)).not.toBeInTheDocument();
  expect(screen.queryByLabelText(excerptLabel)).not.toBeInTheDocument();
  expect(checkAccess()).toBeEnabled();
  expect(calls("GET", previewPath)).toHaveLength(2);
});
