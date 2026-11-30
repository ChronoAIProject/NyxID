import { render, screen } from "@testing-library/react-native";
import { AssistantMarkdownBody } from "./AssistantMarkdownBody";

jest.mock("../../lib/api/connectLinksApi", () => ({ connectLinksApi: {} }));

// The published CommonJS build exposes the same rule as the ESM deep import.
jest.mock("markdown-it/lib/rules_inline/image.mjs", () => {
  const MarkdownIt = jest.requireActual("markdown-it");
  return new MarkdownIt().inline.ruler.__rules__.find(
    (rule: { name: string }) => rule.name === "image",
  ).fn;
});

it("keeps the mounted heading and nested list text when a streamed paragraph grows", async () => {
  const prefix = "# Status\n\n- Parent\n  - Nested detail\n\n";
  const view = await render(
    <AssistantMarkdownBody text={`${prefix}Working`} />,
  );
  const heading = screen.getByText("Status");
  const listItem = screen.getByText("Parent");
  const nestedItem = screen.getByText("Nested detail");
  const liveParagraph = screen.getByText("Working");

  await view.rerender(
    <AssistantMarkdownBody text={`${prefix}Working through the list.`} />,
  );

  expect(screen.getByText("Status") === heading).toBe(true);
  expect(screen.getByText("Parent") === listItem).toBe(true);
  expect(screen.getByText("Nested detail") === nestedItem).toBe(true);
  expect(screen.getByText("Working through the list.") === liveParagraph).toBe(
    true,
  );
});
