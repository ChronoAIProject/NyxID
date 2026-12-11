import { useAppLanguage } from "../../i18n/LanguageProvider";
import { memo, useCallback, useContext, useMemo, useRef, type ReactNode } from "react";
import {
  AccessibilityInfo,
  findNodeHandle,
  Linking,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from "react-native";
import {
  AstRenderer,
  MarkdownIt,
  parser,
  removeTextStyleProps,
  renderRules,
  styles as defaultMarkdownStyles,
  type ASTNode,
  type RenderRules,
} from "react-native-markdown-display";
import * as WebBrowser from "expo-web-browser";
import { useTheme } from "../../theme/ThemeContext";
import { TRANSCRIPT_SIDE_PADDING } from "../display/chatLayout";
import { fonts, radius } from "../../theme/designTokens";
import { assistantSelectableMarkdown } from "./assistantSelectableMarkdown";
import { AssistantLinkContext } from "./AssistantLinkContext";
import { assistantLinkTarget, assistantLinkLabel } from "./assistantLinkTarget";
import { AssistantConnectButton } from "./AssistantConnectButton";
import { firstPartyFrontendUrls } from "../../lib/env";
import {
  assistantMarkdownOptions,
  configureAssistantMarkdown,
  safeAssistantLinkUrl,
} from "./assistantMarkdown";

import { splitStableMarkdown } from "../../../../shared/assistantMarkdownStream";

const markdown = configureAssistantMarkdown(
  MarkdownIt(assistantMarkdownOptions),
);
// The published declaration describes a single node and View, but parser
// passes the root's children to the supplied projection and returns its result.
const parseNodes = parser as unknown as (
  text: string,
  project: (nodes: ASTNode[]) => ASTNode[],
  tokenizer: typeof markdown,
) => ASTNode[];

function nodeText(node: ASTNode): string {
  return node.children.map((child) => child.content ?? nodeText(child)).join("");
}

type ConnectLink = { href: string; label: string };
type RenderedBlock = { type: string; content: ReactNode; links: ConnectLink[] };

function connectLinks(node: ASTNode, found: ConnectLink[] = []) {
  if (node.type === "link") {
    const href = node.attributes.href ?? "";
    const target = assistantLinkTarget(href, firstPartyFrontendUrls());
    if (target?.kind === "connect" || target?.kind === "service")
      found.push({ href, label: assistantLinkLabel(target, nodeText(node)) });
    return found;
  }
  for (const child of node.children) connectLinks(child, found);
  return found;
}

function renderMarkdownBlocks(text: string, renderer: AstRenderer): RenderedBlock[] {
  if (!text) return [];
  const nodes = parseNodes(text, (result) => result, markdown);
  const body = { type: "body", children: nodes };
  return nodes.map((node) => ({
    type: node.type,
    // The enclosing View owns the global block position. A block can move
    // across the parse boundary without changing keys in its own subtree.
    content: renderer.renderNode({ ...node, index: 0 }, [body]),
    links: connectLinks(node),
  }));
}

function openLink(url: string) {
  const safe = safeAssistantLinkUrl(url);
  if (safe) void WebBrowser.openBrowserAsync(safe).catch(() => undefined);
  return false;
}

// The library assigns a fresh key to every node on each parse. Keep sibling
// identity across streaming updates. A change of node type still remounts it.
function replyRenderRules(overrides: RenderRules): RenderRules {
  const rules: RenderRules = {};
  const combined: RenderRules = { ...renderRules, ...overrides };
  for (const type of Object.keys(combined)) {
    const render = combined[type];
    if (!render) continue;
    rules[type] = (node, children, parents, styles, ...extra) =>
      render(
        { ...node, key: `${type}-${node.index ?? 0}` },
        children,
        parents,
        styles,
        ...extra,
      );
  }
  return rules;
}

/** Stable message bodies avoid reparsing earlier replies on every composer edit. */
export const AssistantMarkdownBody = memo(function AssistantMarkdownBody({
  text,
  onLinkPress = openLink,
  reusePrefix = true,
}: {
  text: string;
  onLinkPress?: (url: string) => boolean;
  reusePrefix?: boolean;
}) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const linkHost = useContext(AssistantLinkContext);
  const anchors = useRef(new Map<string, Text>());
  const openHref = useCallback(
    (url: string, trigger?: number, bareAutolink = false) => {
      const safe = safeAssistantLinkUrl(
        url,
        firstPartyFrontendUrls(),
        bareAutolink,
      );
      if (!safe) return false;
      if (safe.startsWith("#")) {
        const target = anchors.current.get(safe.slice(1));
        if (target)
          requestAnimationFrame(() => {
            if (anchors.current.get(safe.slice(1)) !== target) return;
            const handle = findNodeHandle(target);
            if (handle) AccessibilityInfo.setAccessibilityFocus(handle);
          });
        return false;
      }
      if (safe.startsWith("mailto:")) {
        void Linking.openURL(safe).catch(() => undefined);
        return false;
      }
      if (linkHost?.(safe, trigger, bareAutolink)) return false;
      return onLinkPress(safe);
    },
    [onLinkPress, linkHost],
  );
  const markdownStyle = useMemo(
    () => ({
      body: {
        color: colors.textPrimary,
        fontFamily: fonts.bodyRegular,
        fontSize: 14,
        lineHeight: 23,
      },
      paragraph: { marginTop: 0, marginBottom: 0 },
      heading1: {
        fontFamily: fonts.displaySemi,
        fontSize: 22,
        lineHeight: 29,
        color: colors.textPrimary,
      },
      heading2: {
        fontFamily: fonts.displaySemi,
        fontSize: 18,
        lineHeight: 25,
        color: colors.textPrimary,
      },
      link: {
        color: colors.primaryOnTint,
        textDecorationLine: "underline" as const,
      },
      code_inline: {
        fontFamily: fonts.mono,
        backgroundColor: colors.cardSoft,
        color: colors.textPrimary,
      },
      fence: {
        fontFamily: fonts.mono,
        fontSize: 12,
        backgroundColor: colors.cardSoft,
        color: colors.textPrimary,
        borderColor: colors.border,
        borderRadius: radius.md,
      },
      blockquote: {
        backgroundColor: colors.cardSoft,
        borderColor: colors.primary,
        color: colors.textSecondary,
      },
      table: { borderColor: colors.border },
      tr: { borderColor: colors.border },
      th: { paddingHorizontal: 12, paddingVertical: 8, minWidth: 140 },
      td: { paddingHorizontal: 12, paddingVertical: 8, minWidth: 140 },
    }),
    [colors],
  );

  const rules = useMemo(() => {
    const overrides: RenderRules = {
      ...assistantSelectableMarkdown,
      blocklink: (node, children, parents, styles) =>
        renderRules.blocklink?.(node, children, parents, styles, onLinkPress),
      link: (node, children) => {
        const target = assistantLinkTarget(
          node.attributes.href,
          firstPartyFrontendUrls(),
          node.attributes["data-nyx-bare-autolink"] === "true",
        );
        const label = node.children
          .map((child) => child.content ?? "")
          .join("");
        // The body renders connector actions as buttons; the sentence keeps
        // meaningful words, but a bare URL or "Connect service" would only
        // repeat the button under it.
        if (target?.kind === "connect" || target?.kind === "service") {
          const words = assistantLinkLabel(target, label);
          if (/^connect service$/i.test(words)) return null;
          return (
            <Text
              key={node.key}
              style={{ fontFamily: fonts.bodySemi, color: colors.textPrimary }}
            >
              {words}
            </Text>
          );
        }
        return (
          <Text
            key={node.key}
            accessibilityRole="link"
            style={markdownStyle.link}
            onPress={(event) => {
              const handle = Number(event?.nativeEvent?.target);
              openHref(
                node.attributes.href,
                Number.isFinite(handle) ? handle : undefined,
                node.attributes["data-nyx-bare-autolink"] === "true",
              );
            }}
          >
            {target?.kind === "channel"
              ? assistantLinkLabel(target, label)
              : children}
          </Text>
        );
      },
      image: (node) => {
        const safe = safeAssistantLinkUrl(node.attributes.src ?? "");
        return (
          <Text
            key={node.key}
            accessibilityRole={safe ? "link" : undefined}
            style={{
              color: safe ? colors.primaryOnTint : colors.textSecondary,
            }}
            onPress={safe ? () => openHref(safe) : undefined}
          >
            {typeof node.attributes.alt === "string" &&
            node.attributes.alt.trim()
              ? node.attributes.alt
              : t("Image")}
          </Text>
        );
      },
      list_item: (node, children, ...args) => {
        const task = node.attributes["data-task-checked"];
        if (task === undefined)
          return renderRules.list_item?.(node, children, ...args);
        const checked = task === "true";
        return (
          <View
            key={node.key}
            style={{ flexDirection: "row", gap: 6, alignItems: "flex-start" }}
          >
            <View
              accessibilityRole="checkbox"
              accessibilityLabel={t("Task")}
              accessibilityState={{ checked, disabled: true }}
              style={{
                width: 15,
                height: 15,
                marginTop: 4,
                borderWidth: 1,
                borderRadius: 3,
                alignItems: "center",
                justifyContent: "center",
                borderColor: checked ? colors.primaryOnTint : colors.textMuted,
                backgroundColor: checked
                  ? colors.primaryTone.bg
                  : "transparent",
              }}
            >
              {checked ? (
                <Text
                  accessible={false}
                  style={{
                    color: colors.primaryOnTint,
                    fontSize: 11,
                    lineHeight: 13,
                  }}
                >
                  ✓
                </Text>
              ) : null}
            </View>
            <View style={{ flex: 1 }}>{children}</View>
          </View>
        );
      },
      table: (node, children) => {
        const header = node.children.find((row) => row.type === "thead")
          ?.children[0];
        const columns = header?.children.length ?? 1;
        return (
          <ScrollView
            key={node.key}
            horizontal
            accessibilityLabel={t("Table")}
            contentContainerStyle={{
              flexGrow: 1,
              paddingRight: TRANSCRIPT_SIDE_PADDING,
            }}
            style={{ maxWidth: "100%" }}
          >
            <View
              style={{
                flexGrow: 1,
                minWidth: columns * 140,
                borderColor: colors.border,
                borderWidth: 1,
                borderRadius: radius.md,
                overflow: "hidden",
              }}
            >
              {children}
            </View>
          </ScrollView>
        );
      },
      th: (node, children) => (
        <View
          key={node.key}
          style={{
            flex: 1,
            minWidth: 140,
            paddingHorizontal: 12,
            paddingVertical: 8,
            backgroundColor: colors.cardSoft,
          }}
        >
          {children}
        </View>
      ),
      td: (node, children) => (
        <View
          key={node.key}
          style={{
            flex: 1,
            minWidth: 140,
            paddingHorizontal: 12,
            paddingVertical: 8,
          }}
        >
          {children}
        </View>
      ),
      textgroup: (node, children, parents, styles, ...rest) => {
        const cell = parents.find(
          (parent) => parent.type === "th" || parent.type === "td",
        );
        if (!cell)
          return assistantSelectableMarkdown.textgroup?.(
            node,
            children,
            parents,
            styles,
            ...rest,
          );
        const align = /text-align:(left|center|right)/.exec(
          cell.attributes.style ?? "",
        )?.[1] as "left" | "center" | "right" | undefined;
        return (
          <Text
            key={node.key}
            selectable
            style={[styles.textgroup, { textAlign: align }]}
          >
            {children}
          </Text>
        );
      },
      footnote_block: (node, children) => (
        <View
          key={node.key}
          style={{
            borderTopWidth: 1,
            borderColor: colors.border,
            paddingTop: 8,
          }}
        >
          <Text
            accessibilityRole="header"
            style={{
              color: colors.textSecondary,
              fontFamily: fonts.body,
              fontSize: 11,
              marginBottom: 4,
            }}
          >
            {t("Footnotes")}
          </Text>
          {children}
        </View>
      ),
      footnote: (node, children) => (
        <View key={node.key} style={{ flexDirection: "row", gap: 6 }}>
          <Text
            ref={(target) => {
              if (target) anchors.current.set(node.attributes.id, target);
              else anchors.current.delete(node.attributes.id);
            }}
            accessibilityLabel={t("Footnote {{details}}", {
              details: node.attributes["data-number"],
            })}
            style={{ color: colors.textSecondary, fontSize: 11 }}
          >
            {node.attributes["data-number"]}.
          </Text>
          <View style={{ flex: 1 }}>{children}</View>
        </View>
      ),
      footnote_ref: (node) => (
        <Text
          key={node.key}
          ref={(target) => {
            if (target) anchors.current.set(node.attributes.id, target);
            else anchors.current.delete(node.attributes.id);
          }}
          accessibilityRole="link"
          accessibilityLabel={t("Footnote {{details}}", {
            details: node.attributes["data-number"],
          })}
          onPress={() => openHref(node.attributes.href)}
          style={{ color: colors.primaryOnTint, fontSize: 10 }}
        >
          [{node.attributes["data-number"]}]
        </Text>
      ),
      footnote_anchor: (node) => (
        <Text
          key={node.key}
          accessibilityRole="link"
          accessibilityLabel={t("Back to footnote {{details}} reference", {
            details: node.attributes["data-number"],
          })}
          onPress={() => openHref(node.attributes.href)}
          style={{ color: colors.primaryOnTint, fontSize: 12 }}
        >
          {" "}
          ↩
        </Text>
      ),
    };
    return replyRenderRules(overrides);
  }, [markdownStyle, colors, onLinkPress, openHref, t]);
  const styles = useMemo(() => {
    const merged: typeof defaultMarkdownStyles = { ...defaultMarkdownStyles, ...markdownStyle };
    for (const [name, defaults] of Object.entries(defaultMarkdownStyles)) {
      merged[name] = { ...defaults, ...merged[name] };
    }
    for (const [name, style] of Object.entries(merged)) {
      merged[`_VIEW_SAFE_${name}`] = removeTextStyleProps(style);
    }
    return StyleSheet.create(merged);
  }, [markdownStyle]);
  const renderer = useMemo(() => new AstRenderer(rules, styles), [rules, styles]);
  const { prefix, tail } = reusePrefix ? splitStableMarkdown(text) : { prefix: "", tail: text };
  const settled = useMemo(() => renderMarkdownBlocks(prefix, renderer), [prefix, renderer]);
  const live = useMemo(() => renderMarkdownBlocks(tail, renderer), [tail, renderer]);
  const shown = new Set<string>();
  const blocks = [...settled, ...live];

  return (
    <View style={styles._VIEW_SAFE_body}>
      {blocks.map(({ type, content, links }, index) => {
        const previous = blocks[index - 1]?.type ?? "";
        const gap = index === 0 ? 0 : type === "heading1" ? 20
          : type.startsWith("heading") ? 16 : previous.startsWith("heading") ? 8 : 12;
        const connect = links.filter(({ href }) => {
          if (shown.has(href)) return false;
          shown.add(href);
          return true;
        });
        return (
          <View key={`${type}-${index}`} style={{ marginTop: gap }}>
            {content}
            {connect.map(({ href, label }) => (
              <AssistantConnectButton
                key={href}
                label={label}
                href={href}
                onPress={(trigger) => openHref(href, trigger)}
              />
            ))}
          </View>
        );
      })}
    </View>
  );
});
