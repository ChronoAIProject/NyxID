import type { translateUi } from "@/i18n/use-ui-translation";
import type { CardLines, NyxAgentAcknowledgement } from "@/schemas/assistant-nyxagent";

// Only fixed machine actions can be translation keys. Published operation
// names, file names and every other substitution are literal data.
const fileActions = new Set([
  "List files", "Read a file", "Write a file", "Edit a file", "Save an attachment", "Share a file",
]);

export function cardText(lines: CardLines, t: typeof translateUi) {
  return lines.map(({ template, name, detail }) => {
    if (template === "{{name}} · {{detail}}" && fileActions.has(name)) name = t(name);
    if (template === "{{name}}: only {{detail}}") {
      // Match the final quoted operation, preserving “and” inside a name.
      const pair = /^(.+) and ("(?:[^"\\]|\\.)*"(?: \([\w.-]+\))?)$/.exec(detail);
      if (pair) detail = t("{{first}} and {{last}}", { first: pair[1], last: pair[2] });
    }
    return t(template, { name, detail });
  }).join("\n");
}

export function cardSummary(row: NyxAgentAcknowledgement, t: typeof translateUi) {
  const lines = row.confirmation?.presentation?.lines;
  if (!lines?.length) return row.summary;
  // Never drop server warnings added to the stored text or projected on read.
  const original = lines.map(({ template, name, detail }) =>
    template.replace(/{{(name|detail)}}/g, (_, key) => key === "name" ? name : detail)).join("\n");
  return row.summary === original ? cardText(lines, t) : row.summary;
}
