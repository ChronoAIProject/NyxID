import { afterEach, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import { workspaceLabels } from "./workspace-labels";

afterEach(async () => { await appI18n.changeLanguage("en"); });

it.each([
  ["en", "NyxBot of Mara", "You", "Ada of the workspace"],
  ["zh-CN", "Mara 的 NyxBot", "你", "此工作区 的 Ada"],
  ["zh-TW", "Mara 的 NyxBot", "你", "此工作區 的 Ada"],
])("identifies other owners and duplicate names in %s", async (language, other, you, workspace) => {
  await appI18n.changeLanguage(language);
  const agents = [
    { id: "a", name: "NyxBot", owner: { type: "member", id: "me" } },
    { id: "b", name: "NyxBot", owner: { type: "member", id: "them" } },
    { id: "c", name: "Writer", owner: { type: "member", id: "me" } },
    { id: "d", name: "Ada", owner: { type: "workspace" } },
  ];
  const labels = workspaceLabels(agents, [{ id: "them", display_name: "M\u202eara\n" }], "me");
  expect(labels.names.get("b")).toBe(other);
  expect(labels.lines.get("a")).toBe(you);
  expect(labels.lines.get("b")).toBe("Mara");
  expect(labels.lines.has("c")).toBe(false);
  expect(labels.names.get("d")).toBe(workspace);
  const withoutMember = workspaceLabels(agents, [], "me", "North");
  expect(withoutMember.lines.get("d")).toBe("North");
  expect(withoutMember.names.get("b")).toBe("NyxBot");
});
