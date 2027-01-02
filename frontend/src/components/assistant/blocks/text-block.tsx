import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import {
  createContext,
  memo,
  useContext,
  useMemo,
  type ComponentProps,
  type CSSProperties,
} from "react";
import type { Root } from "mdast";
import { mentionTokens } from "@/lib/assistant/nyxbot-mentions";
import type { InlineMention } from "@/lib/assistant/group-mentions";
import ReactMarkdown, { type Components, type ExtraProps } from "react-markdown";
import rehypeSanitize, { defaultSchema } from "rehype-sanitize";
import { remarkAutolinkPunctuation } from "@/lib/assistant/autolink-punctuation";
import remarkGfm from "remark-gfm";
import remarkCjkFriendly from "remark-cjk-friendly/parseOnly";
import { AssistantLink } from "@/components/assistant/blocks/assistant-link";
import { assistantModalLinkTarget } from "@/lib/assistant/assistant-link-target";
import { isInlineLinkCandidate } from "../../../../../shared/autolinkPunctuation";
import { useSmoothReveal } from "@/hooks/use-smooth-reveal";
import { splitStableMarkdown } from "@/lib/assistant/markdown-stream";
import { parseNyxBotHandoff } from "@/schemas/nyxbot-handoff";
import { NyxBotHandoffCard } from "./nyxbot-handoff-card";

const HandoffRenderingContext = createContext<{ enabled: boolean; messageId?: string }>({ enabled: false });

function MarkdownPre({ node, children }: ComponentProps<"pre"> & ExtraProps) {
  const handoffRendering = useContext(HandoffRenderingContext);
  const code = node?.children[0];
  if (handoffRendering.enabled && node?.children.length === 1 && code?.type === "element" && code.tagName === "code" &&
      Array.isArray(code.properties.className) && code.properties.className.includes("language-nyxbot-handoff") && code.properties.dataHandoffFirst === true) {
    const text = code.children.map((child) => child.type === "text" ? child.value : "").join("");
    const handoff = parseNyxBotHandoff(text);
    if (handoff) return <NyxBotHandoffCard handoff={handoff} messageId={handoffRendering.messageId} />;
  }
  return <pre data-scroll-fade="" className={`${BLOCK} overflow-x-auto rounded-lg border border-hairline bg-overlay px-3 py-2 font-mono type-code text-foreground [&>code]:bg-transparent [&>code]:p-0 [&>code]:text-inherit`}>{children}</pre>;
}

// Everything the assistant may stream should actually render (issue: results
// were flattened). rehype-sanitize still scrubs attributes/urls; these are the
// safe block/inline tags we style.
const ALLOWED_ELEMENTS = [
  "p",
  "strong",
  "em",
  "del",
  "code",
  "pre",
  "a",
  "br",
  "ul",
  "ol",
  "li",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "blockquote",
  "hr",
  "table",
  "thead",
  "tbody",
  "tr",
  "th",
  "td",
  "input",
  "img",
  "span",
  "sup",
  "section",
];

// Keep the sanitizer explicit at the two GFM extension points used here.
// The required rule also forces task-list inputs disabled even if a future
// renderer accidentally omits the prop.
function protocolCaseVariants(protocol: string): string[] {
  let variants = [""];
  for (const character of protocol) {
    variants = variants.flatMap((prefix) => [
      `${prefix}${character.toLowerCase()}`,
      `${prefix}${character.toUpperCase()}`,
    ]);
  }
  return variants;
}

const SANITIZE_SCHEMA = {
  ...defaultSchema,
  attributes: {
    ...defaultSchema.attributes,
    input: [...(defaultSchema.attributes?.input ?? []), "checked"],
    span: [...(defaultSchema.attributes?.span ?? []), "dataGroupMention", "title"],
    code: [...(defaultSchema.attributes?.code ?? []), "dataHandoffFirst"],
    th: [...(defaultSchema.attributes?.th ?? []), "align"],
    td: [...(defaultSchema.attributes?.td ?? []), "align"],
  },
  protocols: {
    ...defaultSchema.protocols,
    href: [
      ...protocolCaseVariants("https"),
      // The renderer below admits HTTP only for this origin's hosted connect links.
      ...protocolCaseVariants("http"),
      ...protocolCaseVariants("mailto"),
    ],
  },
};

// Inter-block rhythm without a container `space-y-*` — that would also push the
// trailing streaming caret onto its own line. First block hugs the top.
const BLOCK = "mt-[max(0.75em,calc(var(--spacing)*3))] first:mt-0";

function allowedHref(href: string | undefined): string | null {
  if (!href) return null;
  const normalized = href.trim().toLowerCase();
  if (typeof window !== "undefined") {
    const modalTarget = assistantModalLinkTarget(href, window.location.origin);
    if (modalTarget) return modalTarget.href;
  }
  return normalized.startsWith("https:") ||
    normalized.startsWith("mailto:") ||
    normalized.startsWith("#")
    ? href
    : null;
}

function isHttpsHref(href: string): boolean {
  return href.trim().toLowerCase().startsWith("https:");
}

/** Literalize raw HTML and flatten images nested inside Markdown links. */
function remarkSafeModelContent() {
  return (tree: Root) => {
    // Only one top-level artifact may propose owner work. Quotes, lists and
    // additional fences remain ordinary transcript content.
    const first = tree.children.find((node) => node.type === "code" && node.lang === "nyxbot-handoff");
    if (first?.type === "code") {
      first.data = { ...first.data, hProperties: { dataHandoffFirst: true } };
    }
    function visit(node: unknown, insideLink = false): void {
      if (!node || typeof node !== "object") return;
      const candidate = node as {
        type?: string;
        value?: string;
        url?: string;
        alt?: string;
        children?: unknown[];
        data?: unknown;
      };
      if (candidate.type === "html") {
        candidate.type = "text";
        return;
      }
      if (candidate.type === "inlineCode" && !insideLink && typeof window !== "undefined") {
        const value = candidate.value ?? "";
        if (!isInlineLinkCandidate(value)) return;
        const target = assistantModalLinkTarget(value, window.location.origin);
        if (target) {
          Object.assign(candidate, {
            type: "link",
            url: target.href,
            children: [{ type: "text", value: target.kind === "connect" ? target.href : value }],
          });
        }
        return;
      }
      if (candidate.type === "image" && insideLink) {
        Object.assign(candidate, {
          type: "emphasis",
          children: [{ type: "text", value: candidate.alt?.trim() || "Image" }],
          data: {
            hName: "span",
            hProperties: { title: candidate.url },
          },
        });
        return;
      }
      const childrenInsideLink = insideLink || candidate.type === "link" || candidate.type === "linkReference";
      candidate.children?.forEach((child) => visit(child, childrenInsideLink));
    }

    visit(tree);
  };
}

/** Only server-projected group members become inline chips; names remain text. */
function remarkMentionChips(mentions: readonly InlineMention[]) {
  return () => (tree: Root) => {
    type Node = { type: string; value?: string; children?: Node[]; data?: unknown };
    function visit(node: Node) {
      if (!node.children || node.type === "link") return;
      node.children = node.children.flatMap((child) => {
        if (child.type !== "text" || !child.value) { visit(child); return [child]; }
        const text = child.value;
        const nodes: Node[] = [];
        let start = 0;
        for (const token of mentionTokens(text)) {
          const mention = mentions.find((m) => m.handle.toLowerCase() === token.name.toLowerCase());
          if (!mention) continue;
          if (token.start > start) nodes.push({ type: "text", value: text.slice(start, token.start) });
          nodes.push({ type: "emphasis", children: [{ type: "text", value: `@${mention.label}` }], data: { hName: "span", hProperties: { dataGroupMention: "true", title: `@${mention.handle}` } } });
          start = token.start + token.name.length + 1;
        }
        if (start < text.length) nodes.push({ type: "text", value: text.slice(start) });
        return nodes;
      });
    }
    visit(tree);
  };
}

function tableCellStyle(
  style: CSSProperties | undefined,
  align: string | undefined,
): CSSProperties | undefined {
  if (style) return style;
  if (
    align === "left" ||
    align === "center" ||
    align === "right" ||
    align === "justify"
  ) {
    return { textAlign: align };
  }
  return undefined;
}

const InsideFootnoteSectionContext = createContext(false);

function MarkdownHeadingTwo({ children }: ComponentProps<"h2">) {
  useUiTranslation();
  const insideFootnotes = useContext(InsideFootnoteSectionContext);
  return insideFootnotes ? (
    <h2 className="sr-only">{children}</h2>
  ) : (
    <h2 className={`${BLOCK} type-section-heading text-foreground`}>
      {children}
    </h2>
  );
}

const COMPONENTS: Components = {
  span: ({ node, children, ...props }) => node?.properties.dataGroupMention
    ? <span title={props.title} data-group-mention className="inline-block rounded-full border border-border bg-muted px-1.5 py-0.5 text-13">{children}</span>
    : <span {...props}>{children}</span>,
  p: ({ children }) => (
    <p
      className={`${BLOCK} whitespace-pre-wrap text-foreground`}
    >
      {children}
    </p>
  ),
  strong: ({ children }) => (
    <strong className="font-semibold text-foreground">{children}</strong>
  ),
  em: ({ children }) => <em className="text-foreground italic">{children}</em>,
  del: ({ children }) => (
    <del className="text-muted-foreground line-through">{children}</del>
  ),
  h1: ({ children }) => (
    <h1 className={`${BLOCK} type-prose-heading text-foreground`}>
      {children}
    </h1>
  ),
  h2: MarkdownHeadingTwo,
  h3: ({ children }) => (
    <h3 className={`${BLOCK} type-prose-subheading text-foreground`}>
      {children}
    </h3>
  ),
  h4: ({ children }) => (
    <h4 className={`${BLOCK} type-subheading text-foreground`}>
      {children}
    </h4>
  ),
  h5: ({ children }) => (
    <h5 className={`${BLOCK} type-prose-minor-heading text-foreground`}>
      {children}
    </h5>
  ),
  h6: ({ children }) => (
    <h6 className={`${BLOCK} type-prose-minor-heading text-foreground`}>
      {children}
    </h6>
  ),
  ul: ({ children, className }) => (
    <ul
      className={`${BLOCK} space-y-1 text-foreground marker:text-text-tertiary ${
        className?.includes("contains-task-list")
          ? "ml-0 list-none"
          : "ml-4 list-disc"
      }`}
    >
      {children}
    </ul>
  ),
  ol: ({ children, start }) => (
    <ol
      start={start}
      className={`${BLOCK} ml-4 list-decimal space-y-1 text-foreground marker:text-text-tertiary`}
    >
      {children}
    </ol>
  ),
  li: ({ children }) => (
    <li className="[&>p]:mt-0 [&>p]:inline">{children}</li>
  ),
  blockquote: ({ children }) => (
    <blockquote
      className={`${BLOCK} border-l-2 border-hairline pl-3 text-muted-foreground`}
    >
      {children}
    </blockquote>
  ),
  hr: () => <hr className={`${BLOCK} border-hairline`} />,
  pre: MarkdownPre,
  code: ({ className, children }) => {
    // Fenced blocks carry `language-*`; the surrounding <pre> owns the styling.
    if (typeof className === "string" && className.startsWith("language-")) {
      return <code className={className}>{children}</code>;
    }
    return (
      <code className="rounded bg-muted px-1.5 py-0.5 font-mono type-code text-foreground">
        {children}
      </code>
    );
  },
  table: ({ children }) => (
    <div
      data-scroll-fade=""
      className={`${BLOCK} overflow-x-auto rounded-lg border border-hairline`}
    >
      <table className="w-full border-collapse text-left text-14 text-foreground">
        {children}
      </table>
    </div>
  ),
  thead: ({ children }) => (
    <thead className="border-b border-hairline bg-overlay font-medium text-text-tertiary">
      {children}
    </thead>
  ),
  tbody: ({ children }) => (
    <tbody className="divide-y divide-hairline">{children}</tbody>
  ),
  tr: ({ children }) => <tr>{children}</tr>,
  th: ({ children, style, align }) => (
    <th
      className="px-3 py-2 text-left font-medium text-foreground [overflow-wrap:break-word]"
      style={tableCellStyle(style, align)}
    >
      {children}
    </th>
  ),
  td: ({ children, style, align }) => (
    <td
      className="px-3 py-2 align-top"
      style={tableCellStyle(style, align)}
    >
      {children}
    </td>
  ),
  input: ({ type, checked }) => (
    <input
      type={type === "checkbox" ? "checkbox" : undefined}
      checked={Boolean(checked)}
      disabled
      readOnly
      className="mr-1.5 h-3.5 w-3.5 translate-y-[2px] accent-nyx-secondary-400"
    />
  ),
  sup: ({ children }) => (
    <sup className="text-12 text-nyx-secondary-400">
      {children}
    </sup>
  ),
  section: ({ children }) => (
    <section
      className={`${BLOCK} border-t border-hairline pt-2 text-13 text-foreground/90`}
    >
      <div className="mb-1 type-group-label text-muted-foreground">{translateUi("Footnotes")}</div>
      <InsideFootnoteSectionContext.Provider value>
        {children}
      </InsideFootnoteSectionContext.Provider>
    </section>
  ),
  a: ({ href, children }) => {
    const safeHref = allowedHref(href);
    if (!safeHref) {
      return <span className="text-muted-foreground">{children}</span>;
    }
    return <AssistantLink href={safeHref}>{children}</AssistantLink>;
  },
  // Remote model-provided images stay links to prevent tracking/exfiltration.
  img: ({ src, alt }) => {
    const safeHref = allowedHref(typeof src === "string" ? src : undefined);
    const label = alt?.trim() || "Image";
    if (!safeHref) {
      return <span className="text-muted-foreground">{label}</span>;
    }
    return (
      <a
        href={safeHref}
        target={isHttpsHref(safeHref) ? "_blank" : undefined}
        rel="noopener noreferrer"
        className="text-nyx-secondary-400 underline decoration-nyx-secondary-400/40 underline-offset-2 hover:decoration-nyx-secondary-400"
      >
        {label}
      </a>
    );
  },
};

// Hoisted so the plugin arrays keep a stable identity across renders — rebuilt
// inline they defeat every memo react-markdown applies internally.
type MarkdownProps = ComponentProps<typeof ReactMarkdown>;
const REMARK_PLUGINS: MarkdownProps["remarkPlugins"] = [
  remarkGfm,
  remarkAutolinkPunctuation,
  // Parse CJK punctuation boundaries without rewriting code or escaped markers.
  remarkCjkFriendly,
  remarkSafeModelContent,
];
const REHYPE_PLUGINS: MarkdownProps["rehypePlugins"] = [
  [rehypeSanitize, SANITIZE_SCHEMA],
];
const urlTransform: MarkdownProps["urlTransform"] = (url) =>
  allowedHref(url) ?? "";

/**
 * One parse, memoized on the text it parsed.
 *
 * react-markdown holds no internal cache: a parent re-render re-runs remark,
 * rehype-sanitize and the whole JSX build for text that has not changed by a
 * character. Measured at ~15 ms for a 4 000-character answer — per re-render,
 * per block. Memoizing here is what keeps a settled transcript out of the
 * streaming block's frame budget.
 *
 * Rendered WITHOUT a wrapper element, deliberately: react-markdown emits its
 * blocks into a fragment, so a split block's prefix and tail remain siblings
 * under one parent and the `first:mt-0` rhythm still resolves across the seam.
 */
const NESTED_COMPONENTS: Components = {
  ...COMPONENTS,
  h1: ({ children }) => <h3 className={`${BLOCK} type-card-title text-foreground`}>{children}</h3>,
  h2: ({ children }) => <h3 className={`${BLOCK} type-card-title text-foreground`}>{children}</h3>,
  h3: ({ children }) => <h4 className={`${BLOCK} type-row-title text-foreground`}>{children}</h4>,
};

export const MarkdownContent = memo(function MarkdownContent({
  text, mentions, nestedHeadings = false,
}: {
  readonly text: string;
  readonly mentions?: readonly InlineMention[];
  /** Text embedded under a page heading uses h3 for author h1/h2 and h4 for h3. */
  readonly nestedHeadings?: boolean;
}) {
  const plugins = useMemo(() => mentions?.length ? [...REMARK_PLUGINS!, remarkMentionChips(mentions)] : REMARK_PLUGINS, [mentions]);
  return (
    <ReactMarkdown
      allowedElements={ALLOWED_ELEMENTS}
      remarkPlugins={plugins}
      rehypePlugins={REHYPE_PLUGINS}
      urlTransform={urlTransform}
      components={nestedHeadings ? NESTED_COMPONENTS : COMPONENTS}
    >
      {text}
    </ReactMarkdown>
  );
});

export const TextBlock = memo(function TextBlock({
  text,
  streaming = false,
  mentions,
  allowHandoff = false,
  handoffMessageId,
}: {
  readonly text: string;
  /**
   * True for the actively-streaming text block: paces the reveal against the
   * frame clock and renders a blinking caret glued to the end of the last line,
   * so the turn reads as "still writing" rather than freezing between chunks.
   */
  readonly streaming?: boolean;
  readonly mentions?: readonly InlineMention[];
  readonly allowHandoff?: boolean;
  readonly handoffMessageId?: string;
}) {
  const revealed = useSmoothReveal(text, streaming);
  // Everything above the last settled block is frozen and memoized; only the
  // live tail is re-parsed per frame. Splitting is refused wherever it could
  // change meaning, in which case this is a whole-text parse as before.
  const { prefix, tail } = useMemo(
    () => allowHandoff && revealed.includes("nyxbot-handoff")
      ? { prefix: "", tail: revealed }
      : splitStableMarkdown(revealed),
    [revealed, allowHandoff],
  );

  return (
    <HandoffRenderingContext value={{ enabled: allowHandoff && !streaming, messageId: handoffMessageId }}>
    <div
      // Reply text stops at 35em (about 73 characters a line) however wide the
      // chat column is dragged; tables, code and cards still use the column.
      className={`min-w-0 break-words type-chat-message [overflow-wrap:anywhere] [&>:is(p,ul,ol,blockquote,h1,h2,h3,h4,h5,h6)]:max-w-[35em] ${streaming ? "[&>p:has(+_[data-streaming-caret])]:inline" : ""}`}
    >
      {prefix ? (
        <>
          <MarkdownContent text={prefix} mentions={mentions} />
          {/* mdast-util-to-hast separates top-level blocks with a newline text
              node. Two parses each produce their own but none at the seam, so
              this restores it and keeps split output byte-identical to a whole
              parse — see text-block.split.test.tsx. */}
          {"\n"}
        </>
      ) : null}
      <MarkdownContent text={tail} mentions={mentions} />
      {streaming ? (
        <span
          aria-hidden
          data-streaming-caret
          className="ml-0.5 inline-block h-[0.95em] w-[2px] translate-y-[2px] animate-pulse rounded-full bg-nyx-secondary-400 align-baseline"
        />
      ) : null}
    </div>
    </HandoffRenderingContext>
  );
});
