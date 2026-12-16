import assert from "node:assert/strict";
import test from "node:test";
import { URL, fileURLToPath } from "node:url";
import { hookHarness } from "./assistantHookTestHarness";
import { createRequire } from "node:module";
import { darkColors } from "../../theme/mobileTheme";

const require = createRequire(import.meta.url);
const parserRequire = createRequire(
  require.resolve("react-native-markdown-display"),
);
const MarkdownIt = parserRequire("markdown-it");

function markdownHarness(
  nodes = (text: string) => [{ type: "paragraph", content: text, children: [] }] as any[],
  renderRules: Record<string, (...args: any[]) => unknown> = {},
) {
  const captured = {
    rules: {} as Record<string, (...args: any[]) => any>,
    styles: {} as Record<string, any>,
    renderer: undefined as object | undefined,
    parses: [] as { text: string; markdown: unknown }[],
  };
  return {
    captured,
    module: {
      __esModule: true,
      MarkdownIt,
      renderRules,
      styles: { body: {}, heading1: { fontSize: 32 }, heading2: { fontSize: 24 } },
      removeTextStyleProps: (style: object) => style,
      parser(text: string, project: (parsed: any[]) => unknown, markdown: unknown) {
        captured.parses.push({ text, markdown });
        return project(nodes(text));
      },
      AstRenderer: class {
        constructor(rules: typeof captured.rules, styles: typeof captured.styles) {
          captured.rules = rules;
          captured.styles = styles;
          captured.renderer = this;
        }
        renderNode(node: { type: string; content?: string }) {
          return node.content ?? node.type;
        }
      },
    },
  };
}
const styleSheet = { create: <T,>(styles: T) => styles };

test("private and crew message bodies are memoized and keep parser props stable across parent updates", () => {
  let colors = { textPrimary: "black", primaryOnTint: "purple" };
  const { module, captured } = markdownHarness();
  const h = hookHarness<any>({
    "react/jsx-runtime": {
      jsx: (type: any, props: any) => ({ type, props }),
      jsxs: (type: any, props: any) => ({ type, props }),
    },
    "react-native": { Text: "Text", View: "View", StyleSheet: styleSheet },
    "react-native-markdown-display": module,
    "expo-web-browser": {},
    "../../theme/ThemeContext": { useTheme: () => ({ colors }) },
    "./assistantSelectableMarkdown": {
      assistantSelectableMarkdown: { textgroup: () => "selectable" },
    },
    "./AssistantConnectButton": {
      AssistantConnectButton: "AssistantConnectButton",
    },
  });
  const Body = h.load(
    fileURLToPath(new URL("./AssistantMarkdownBody.tsx", import.meta.url)),
  ).AssistantMarkdownBody as any;
  assert.equal(Body.$$typeof, Symbol.for("react.memo"));
  assert.equal(
    Body.compare,
    null,
    "React shallow comparison includes text and the link handler",
  );
  for (const initial of ["Saved reply", "Streaming reply"]) {
    let text = initial;
    h.mount(() => Body.type({ text }));
    const { styles, rules, renderer } = captured;
    const firstParse = captured.parses.at(-1)!;
    const initialParseCount = captured.parses.length;
    // Every surface retains the full base style (crew previously replaced
    // nested heading, link and code objects with incomplete overrides).
    assert.equal(styles.heading1.lineHeight, 29);
    assert.ok(styles.heading1.fontFamily);
    assert.equal(styles.heading2.lineHeight, 25);
    assert.equal(styles.link.textDecorationLine, "underline");
    assert.ok(styles.code_inline.fontFamily);
    assert.equal(styles.fence.fontSize, 12);
    assert.ok(styles.fence.borderRadius);
    h.render();
    assert.equal(captured.styles, styles);
    assert.equal(captured.rules, rules);
    assert.equal(captured.renderer, renderer);
    assert.equal(captured.parses.length, initialParseCount);
    assert.equal(
      captured.rules.textgroup!({ key: "body" }, [], [], {}),
      "selectable",
    );
    text = "Updated stream";
    h.render();
    assert.equal(h.value().props.children[0].props.children[0], text);
    assert.equal(captured.parses.at(-1)?.text, text);
    assert.equal(captured.parses.at(-1)?.markdown, firstParse.markdown);
    colors = { textPrimary: "white", primaryOnTint: "violet" };
    h.render();
    assert.equal(captured.styles.body.color, "white");
    assert.notEqual(captured.styles, styles);
    h.unmount();
    colors = { textPrimary: "black", primaryOnTint: "purple" };
  }
});

test("private and crew GFM render accessible tasks, scrollable aligned tables, safe image links and local footnotes", async () => {
  const opened: string[] = [];
  const focused: number[] = [];
  const emails: string[] = [];
  const types = ["heading1", "paragraph", "fence", "table", "heading2", "paragraph", "blockquote", "bullet_list", "image"];
  const { module, captured } = markdownHarness(
    () => types.map((type) => ({ type, children: [] })),
    { list_item: () => "ordinary list item" },
  );
  const h = hookHarness<any>({
    "react/jsx-runtime": {
      jsx: (type: any, props: any) => ({ type, props }),
      jsxs: (type: any, props: any) => ({ type, props }),
    },
    "react-native": {
      Text: "Text",
      View: "View",
      ScrollView: "ScrollView",
      StyleSheet: styleSheet,
      AccessibilityInfo: {
        setAccessibilityFocus: (handle: number) => focused.push(handle),
      },
      findNodeHandle: (target: { handle: number }) => target.handle,
      Linking: {
        openURL: async (url: string) => {
          emails.push(url);
        },
      },
    },
    "react-native-markdown-display": module,
    "expo-web-browser": {
      openBrowserAsync: async (url: string) => opened.push(url),
    },
    "../../theme/ThemeContext": { useTheme: () => ({ colors: darkColors }) },
    "./assistantSelectableMarkdown": {
      assistantSelectableMarkdown: { textgroup: () => "selectable" },
    },
    "./AssistantConnectButton": {
      AssistantConnectButton: "AssistantConnectButton",
    },
  });
  const Body = h.load(
    fileURLToPath(new URL("./AssistantMarkdownBody.tsx", import.meta.url)),
  ).AssistantMarkdownBody as any;
  const node = (
    attributes: Record<string, any> = {},
    children: any[] = [],
  ) => ({ key: "node", attributes, children });
  for (const text of ["GFM", "Crew GFM"]) {
    h.mount(() => Body.type({ text }));
    const { rules } = captured;
    for (const checked of [true, false]) {
      const task = rules.list_item!(
        node({ "data-task-checked": String(checked) }),
        ["Task text"],
      );
      const checkbox = task.props.children[0];
      assert.equal(checkbox.props.accessibilityRole, "checkbox");
      assert.equal(checkbox.props.accessibilityState.checked, checked);
      assert.equal(checkbox.props.accessibilityState.disabled, true);
      assert.equal(checkbox.props.onPress, undefined);
    }
    assert.equal(rules.list_item!(node(), []), "ordinary list item");
    const body = h.value();
    assert.deepEqual(
      Array.from(body.props.children, (child: any) => child.props.style.marginTop),
      [0, 8, 12, 12, 16, 8, 12, 12, 12],
    );
    assert.equal(
      body.props.children.at(-1).props.style.marginBottom,
      undefined,
    );
    assert.equal(captured.styles.paragraph.marginBottom, 0);
    const table = rules.table!(
      node({}, [{ type: "thead", children: [{ children: [1, 2, 3] }] }]),
      ["cells"],
    );
    assert.equal(table.type, "ScrollView");
    assert.equal(table.props.horizontal, true);
    assert.equal(table.props.contentContainerStyle.paddingRight, 12);
    assert.equal(table.props.style.marginBottom, undefined);
    assert.equal(table.props.children.props.style.minWidth, 420);
    const cell = rules.textgroup!(
      node(),
      ["right"],
      [{ type: "td", attributes: { style: "text-align:right" } }],
      { textgroup: {} },
    );
    assert.equal(cell.props.selectable, true);
    assert.equal(cell.props.style[1].textAlign, "right");
    const unsafeImage = rules.image!(
      node({ src: "file:///secret", alt: "Private" }),
    );
    assert.equal(
      unsafeImage.type,
      "Text",
      "model image creates no native Image or request",
    );
    assert.equal(unsafeImage.props.children, "Private");
    assert.equal(unsafeImage.props.onPress, undefined);
    const image = rules.image!(
      node({ src: "https://example.test/chart", alt: "Chart" }),
    );
    image.props.onPress();
    assert.equal(opened.at(-1), "https://example.test/chart");
    const mail = rules.link!(node({ href: "mailto:review@example.test" }), [
      "Email",
    ]);
    mail.props.onPress();
    assert.equal(emails.at(-1), "mailto:review@example.test");
    const section = rules.footnote_block!(node(), ["definitions"]);
    assert.equal(section.props.children[0].props.children, "Footnotes");
    const definition = rules.footnote!(node({ id: "fn1", "data-number": "1" }), [
      "Note",
    ]);
    const heading = definition.props.children[0];
    heading.props.ref({ handle: 81 });
    const reference = rules.footnote_ref!(
      node({ id: "fnref1", href: "#fn1", "data-number": "1" }),
    );
    reference.props.ref({ handle: 82 });
    reference.props.onPress();
    await new Promise((resolve) => setTimeout(resolve, 10));
    await h.settle();
    assert.equal(focused.at(-1), 81);
    const back = rules.footnote_anchor!(
      node({ href: "#fnref1", "data-number": "1" }),
    );
    back.props.onPress();
    await new Promise((resolve) => setTimeout(resolve, 10));
    await h.settle();
    assert.equal(focused.at(-1), 82);
    assert.equal(
      opened.some((url) => url.startsWith("#")),
      false,
    );
    heading.props.ref(null);
    reference.props.ref(null);
    h.unmount();
  }
});

test("hosted connect links render one button under their block and keep plain words inline", () => {
  const origin = "https://app.example.test";
  const href = `${origin}/connect/nyx_clk_synthetic_review`;
  const opened: { url: string; trigger?: number }[] = [];
  let blocksToRender: any[] = [];
  const { module, captured } = markdownHarness(() => blocksToRender);
  const h = hookHarness<any>({
    "react/jsx-runtime": {
      jsx: (type: any, props: any) => ({ type, props }),
      jsxs: (type: any, props: any) => ({ type, props }),
    },
    "react-native": { Text: "Text", View: "View", ScrollView: "ScrollView", StyleSheet: styleSheet },
    "react-native-markdown-display": module,
    "expo-web-browser": {},
    "../../theme/ThemeContext": { useTheme: () => ({ colors: darkColors }) },
    "./assistantSelectableMarkdown": { assistantSelectableMarkdown: {} },
    "./AssistantConnectButton": {
      AssistantConnectButton: "AssistantConnectButton",
    },
    "./AssistantLinkContext": {
      AssistantLinkContext: {
        value: (url: string, trigger?: number) => {
          opened.push({ url, trigger });
          return true;
        },
      },
    },
    "./assistantMarkdown": {
      assistantMarkdownOptions: {},
      configureAssistantMarkdown: (parser: unknown) => parser,
      safeAssistantLinkUrl: (url: string) => url,
    },
    "../../lib/env": { firstPartyFrontendUrls: () => [origin] },
  });
  const Body = h.load(
    fileURLToPath(new URL("./AssistantMarkdownBody.tsx", import.meta.url)),
  ).AssistantMarkdownBody as any;
  const link = (target: string, text: string) => ({
    type: "link",
    attributes: { href: target },
    children: [{ type: "text", content: text }],
  });
  const paragraph = (key: string, children: any[]) => ({
    type: "paragraph",
    key,
    children: [{ type: "textgroup", children }],
  });
  const ast = {
    key: "body",
    attributes: {},
    children: [
      paragraph("a", [
        { type: "text", content: "Your mailbox needs connecting. ", children: [] },
        link(href, "Connect your email securely"),
      ]),
      paragraph("b", [link("https://example.test/docs", "docs")]),
      paragraph("c", [link(href, href)]),
      paragraph("d", [
        link(
          `${origin}/keys?tab=services&action=add-service&slug=api-github`,
          "Connect another GitHub account",
        ),
      ]),
    ],
  };
  blocksToRender = ast.children.map((node, index) => ({
    ...node,
    content: ["A", "B", "C", "D"][index],
  }));
  h.mount(() => Body.type({ text: "connect" }));
  const { rules } = captured;
  const blocks = h.value().props.children;
  const buttons = (block: any) =>
    block.props.children[1].filter(
      (child: any) => child.type === "AssistantConnectButton",
    );
  assert.equal(blocks[0].props.children[0], "A");
  assert.equal(
    buttons(blocks[0])
      .map((button: any) => button.props.label)
      .join("|"),
    "Connect your email securely",
  );
  assert.equal(buttons(blocks[1]).length, 0, "ordinary links stay links");
  assert.equal(buttons(blocks[2]).length, 0, "one button per connect link");
  assert.equal(
    buttons(blocks[3])
      .map((button: any) => button.props.label)
      .join("|"),
    "Connect another GitHub account",
    "add-service links are connector buttons too",
  );
  assert.equal(
    buttons(blocks[0])[0].props.href,
    href,
    "the button follows its link's live state",
  );
  buttons(blocks[0])[0].props.onPress(42);
  assert.equal(
    JSON.stringify(opened),
    JSON.stringify([{ url: href, trigger: 42 }]),
  );

  const inline = rules.link!(
    { key: "l", attributes: { href }, children: [{ content: href }] },
    [href],
  );
  assert.equal(inline, null, "a bare connect URL would only repeat its button");
  const named = rules.link!(
    { key: "n", attributes: { href }, children: [{ content: "GitHub" }] },
    ["GitHub"],
  );
  assert.equal(named.type, "Text");
  assert.equal(named.props.children, "Connect GitHub");
  assert.ok(
    named.props.style.color,
    "the bold service name takes the theme's text colour, never the system default",
  );
  assert.equal(named.props.onPress, undefined);
  assert.equal(named.props.accessibilityRole, undefined);
  const ordinary = rules.link!(
    {
      key: "o",
      attributes: { href: "https://example.test/docs" },
      children: [{ content: "docs" }],
    },
    ["docs"],
  );
  assert.equal(ordinary.props.accessibilityRole, "link");
  ordinary.props.onPress({ nativeEvent: { target: 7 } });
  assert.equal(opened.at(-1)!.url, "https://example.test/docs");
  h.unmount();
});
