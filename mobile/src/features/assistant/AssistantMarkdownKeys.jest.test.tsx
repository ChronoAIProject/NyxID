import { longMarkdownPrefix, longMarkdownTail, markdownAppendCases } from "../../../../shared/assistantStreamingFixtures";
import { fireEvent, render, screen } from "@testing-library/react-native";
import { AssistantMarkdownBody } from "./AssistantMarkdownBody";
import * as env from "../../lib/env";

jest.mock("../../lib/api/connectLinksApi", () => ({ connectLinksApi: {} }));

const mockParsed: string[] = [];
jest.mock("./assistantMarkdown", () => {
  const actual = jest.requireActual<typeof import("./assistantMarkdown")>("./assistantMarkdown");
  return {
    ...actual,
    configureAssistantMarkdown(tokenizer: Parameters<typeof actual.configureAssistantMarkdown>[0]) {
      const configured = actual.configureAssistantMarkdown(tokenizer);
      const parse = configured.parse.bind(configured);
      jest.spyOn(configured, "parse").mockImplementation((text, env) => {
        mockParsed.push(text);
        return parse(text, env);
      });
      return configured;
    },
  };
});

it("keeps the mounted heading and nested list text when a streamed paragraph grows", async () => {
  const prefix = "# Status\n\nSummary.\n\n- Parent\n  - Nested detail\n\n";
  const view = await render(
    <AssistantMarkdownBody text={`${prefix}Working`} />,
  );
  const heading = screen.getByText("Status");
  const paragraph = screen.getByText("Summary.");
  const listItem = screen.getByText("Parent");
  const nestedItem = screen.getByText("Nested detail");
  const liveParagraph = screen.getByText("Working");

  await view.rerender(
    <AssistantMarkdownBody text={`${prefix}Working through the list.`} />,
  );

  expect(screen.getByText("Status") === heading).toBe(true);
  expect(screen.getByText("Summary.") === paragraph).toBe(true);
  expect(screen.getByText("Parent") === listItem).toBe(true);
  expect(screen.getByText("Nested detail") === nestedItem).toBe(true);
  expect(screen.getByText("Working through the list.") === liveParagraph).toBe(
    true,
  );
});

it("opens only a complete recognized NyxID page in inline code", async () => {
  const origin = "https://app.example.test";
  const origins = jest.spyOn(env, "firstPartyFrontendUrls").mockReturnValue([origin]);
  const page = `${origin}/assistant?panel=settings`;
  const setup = "/channel-bots/connect/demo?label=Helper";
  const onLinkPress = jest.fn(() => false);
  const text = [
    `\`${page}\``,
    `\`${setup}\``,
    "\`https://example.com/assistant?panel=settings\`",
    `\`${origin}/api/v1/webhooks/example\``,
    `\`open ${page}\``,
    `\`${origin}/channel-bots/connect/demo?label=Helper more text\``,
    `[\`${page}\`](https://example.com/help)`,
    `\`\`\`\n${page}\n\`\`\``,
    `\`\`\`text\n${page}\n\`\`\``,
  ].join("\n\n");
  try {
    await render(<AssistantMarkdownBody text={text} onLinkPress={onLinkPress} />);
    const links = screen.getAllByRole("link");
    expect(links).toHaveLength(3);
    for (const link of links) await fireEvent.press(link);
    expect(onLinkPress.mock.calls).toEqual([
      [page], [origin + setup], ["https://example.com/help"],
    ]);
  } finally {
    origins.mockRestore();
  }
});

it("turns an earlier reference into a working link when its definition arrives", async () => {
  const onLinkPress = jest.fn(() => false);
  const text = "[Guide][docs]";
  const href = "https://example.com/guide";
  const view = await render(
    <AssistantMarkdownBody text={text} onLinkPress={onLinkPress} />,
  );
  expect(screen.getByText(text)).toBeOnTheScreen();
  expect(screen.queryByRole("link")).toBeNull();

  await view.rerender(
    <AssistantMarkdownBody
      text={`${text}\n\n[docs]: ${href}`}
      onLinkPress={onLinkPress}
    />,
  );

  await fireEvent.press(screen.getByRole("link", { name: "Guide" }));
  expect(onLinkPress).toHaveBeenCalledWith(href);
});

it.each(markdownAppendCases)("matches the native whole render after each append for %s", async (_name, chunks) => {
  const split = await render(<AssistantMarkdownBody text="" />);
  const whole = await render(<AssistantMarkdownBody text="" reusePrefix={false} />);
  let text = "";
  for (const chunk of chunks) {
    text += chunk;
    await split.rerender(<AssistantMarkdownBody text={text} />);
    await whole.rerender(<AssistantMarkdownBody text={text} reusePrefix={false} />);
    expect(JSON.stringify(split.toJSON())).toBe(JSON.stringify(whole.toJSON()));
  }
});

it("reuses the native heading and list across splitting and three more chunks", async () => {
  const short = longMarkdownPrefix.replace(/The broker[^\n]+/, "Summary.") + "Working";
  const view = await render(<AssistantMarkdownBody text={short} />);
  const heading = screen.getByText("Status");
  const item = screen.getByText("Nested detail");
  mockParsed.length = 0;
  let tail: string = longMarkdownTail[0];
  await view.rerender(<AssistantMarkdownBody text={longMarkdownPrefix + tail} />);
  // Keep measuring the same heading and list while the established tail grows.
  expect(screen.getByText("Status")).toBe(heading);
  expect(screen.getByText("Nested detail")).toBe(item);
  for (const chunk of longMarkdownTail.slice(1)) {
    tail += chunk;
    await view.rerender(<AssistantMarkdownBody text={longMarkdownPrefix + tail} />);
  }
  expect(screen.getByText("Status")).toBe(heading);
  expect(screen.getByText("Nested detail")).toBe(item);
  expect(mockParsed).toHaveLength(5);
  expect(mockParsed.filter((text) => text.startsWith("# Status"))).toHaveLength(1);

  mockParsed.length = 0;
  for (let count = 1; count <= longMarkdownTail.length; count += 1) {
    await view.rerender(<AssistantMarkdownBody text={longMarkdownPrefix + longMarkdownTail.slice(0, count).join("")} reusePrefix={false} />);
  }
  expect(mockParsed).toHaveLength(4);
  expect(mockParsed.filter((text) => text.startsWith("# Status"))).toHaveLength(4);
});
