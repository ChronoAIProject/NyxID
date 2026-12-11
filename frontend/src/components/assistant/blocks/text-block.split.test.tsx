import { longMarkdownPrefix, longMarkdownTail, markdownAppendCases } from "../../../../../shared/assistantStreamingFixtures";
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const parsed = vi.hoisted(() => [] as string[]);
vi.mock("react-markdown", async (original) => {
  const actual = await original<typeof import("react-markdown")>();
  return {
    ...actual,
    default: (props: React.ComponentProps<typeof actual.default>) => {
      parsed.push(props.children ?? "");
      return <actual.default {...props} />;
    },
  };
});
import { splitStableMarkdown } from "@/lib/assistant/markdown-stream";

/**
 * The streaming optimisation is only allowed to be faster, never different.
 * These render each document twice — once through the real splitter, once with
 * splitting stubbed out — and require the resulting DOM to be identical.
 *
 * A whole-text parse is the reference implementation, so any divergence here is
 * the optimisation changing meaning: an ordered list renumbering, a table
 * losing its header, a fence swallowing prose.
 */
async function renderTextBlock(
  text: string,
  { split }: { readonly split: boolean },
): Promise<string> {
  vi.resetModules();
  if (split) {
    vi.doUnmock("@/lib/assistant/markdown-stream");
  } else {
    vi.doMock("@/lib/assistant/markdown-stream", () => ({
      splitStableMarkdown: (value: string) => ({ prefix: "", tail: value }),
    }));
  }
  const { TextBlock } = await import("@/components/assistant/blocks/text-block");
  const { container } = render(<TextBlock text={text} />);
  const html = container.innerHTML;
  cleanup();
  return html;
}

/** One paragraph, long enough on its own to make each document splittable. */
const INTRO =
  "NyxID brokered the call with a scoped credential and never handed the raw " +
  "token to the agent. The node injected it at the edge, so the transcript " +
  "below records only metadata: which service, which scope, and how long the " +
  "hop took end to end. Nothing in this paragraph is a list marker, a table " +
  "row, a blockquote or an indented line, so it is exactly the shape the " +
  "splitter is allowed to freeze once what follows has settled into its own " +
  "block, which makes it a useful preamble for every case below here. It " +
  "runs on for a few more clauses purely so that the fixture clears the " +
  "splitter's minimum length without any document needing to pad it.";

const DOCUMENTS: ReadonlyArray<readonly [string, string]> = [
  ["headings and prose", `${INTRO}\n\n## Result\n\nThe call succeeded.`],
  ["an ordered list", `${INTRO}\n\n1. First item\n\n2. Second item\n\n3. Third`],
  ["a loose unordered list", `${INTRO}\n\n- alpha\n\n- beta\n\n- gamma`],
  ["a task list", `${INTRO}\n\n- [x] Brokered\n\n- [ ] Pending`],
  [
    "a table",
    `${INTRO}\n\n| Step | Status |\n| --- | --- |\n| resolve | ok |\n\nAfter the table.`,
  ],
  [
    "a closed code fence",
    `${INTRO}\n\n\`\`\`ts\nconst a = 1;\n\nconst b = 2;\n\`\`\`\n\nDone.`,
  ],
  ["an open code fence", `${INTRO}\n\n\`\`\`ts\nconst a = 1;\n\nconst b = 2;`],
  ["a blockquote", `${INTRO}\n\n> Quoted\n\n> Still quoted\n\nOut again.`],
  ["nested lists", `${INTRO}\n\n1. outer\n\n   - inner\n\n2. outer again`],
  [
    "a footnote",
    `${INTRO}\n\nSee the note.[^1]\n\nMore prose here.\n\n[^1]: The note body.`,
  ],
  [
    "a link reference definition",
    `${INTRO}\n\nSee [the docs][d].\n\nMore prose.\n\n[d]: https://example.com`,
  ],
  ["a horizontal rule", `${INTRO}\n\n---\n\nBelow the rule.`],
  ["inline emphasis across the seam", `${INTRO}\n\n**Bold** and \`code\`.`],
];

afterEach(() => {
  vi.doUnmock("@/lib/assistant/markdown-stream");
});

describe("TextBlock splitting", () => {
  it.each(DOCUMENTS)("renders %s identically split and unsplit", async (
    _case,
    text,
  ) => {
    // Sequential, never concurrent: each render swaps the module registry.
    const split = await renderTextBlock(text, { split: true });
    const whole = await renderTextBlock(text, { split: false });
    expect(split).toBe(whole);
  });

  it("actually exercises the split path across the corpus", () => {
    const splittable = DOCUMENTS.filter(
      ([, text]) => splitStableMarkdown(text).prefix !== "",
    );
    // Without this the equivalence above passes vacuously: two identical
    // whole-text parses always match. The declined cases (lists, footnotes,
    // reference links) are deliberately still in the corpus — they assert the
    // splitter's refusals, and their equivalence IS trivially true.
    expect(splittable.map(([name]) => name)).toContain("headings and prose");
    expect(splittable.length).toBeGreaterThanOrEqual(4);
  });

  it("renders every prefix of a streaming answer identically to a whole parse", async () => {
    const full = `${INTRO}\n\n## Result\n\nThe call succeeded and the token never left the node.\n\n- one\n\n- two`;
    for (let length = 620; length <= full.length; length += 37) {
      const text = full.slice(0, length);
      const split = await renderTextBlock(text, { split: true });
      const whole = await renderTextBlock(text, { split: false });
      expect(split, `diverged at ${String(length)} chars`).toBe(whole);
    }
  });
});

describe("shared streaming Markdown workload", () => {
  it.each(markdownAppendCases)("matches full rendering after each append for %s", async (_name, chunks) => {
    let text = "";
    for (const chunk of chunks) {
      text += chunk;
      expect(await renderTextBlock(text, { split: true })).toBe(await renderTextBlock(text, { split: false }));
    }
  });

  it("parses the long prefix once and keeps its heading and list mounted", async () => {
    vi.doUnmock("@/lib/assistant/markdown-stream");
    vi.resetModules();
    const { TextBlock } = await import("@/components/assistant/blocks/text-block");
    parsed.length = 0;
    let tail: string = longMarkdownTail[0];
    const view = render(<TextBlock text={longMarkdownPrefix + tail} />);
    const heading = view.getByRole("heading", { name: "Status" });
    const list = view.getByText("Nested detail");
    for (const chunk of longMarkdownTail.slice(1)) {
      tail += chunk;
      view.rerender(<TextBlock text={longMarkdownPrefix + tail} />);
    }
    expect(view.getByRole("heading", { name: "Status" })).toBe(heading);
    expect(view.getByText("Nested detail")).toBe(list);
    expect(parsed).toHaveLength(5);
    expect(parsed.filter((text) => text.startsWith("# Status"))).toHaveLength(1);
    for (let count = 1; count <= longMarkdownTail.length; count += 1) {
      expect(await renderTextBlock(longMarkdownPrefix + longMarkdownTail.slice(0, count).join(""), { split: false })).toContain("Nested detail");
    }
    expect(parsed).toHaveLength(9);
    expect(parsed.filter((text) => text.startsWith("# Status"))).toHaveLength(5);
  });
});
