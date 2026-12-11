const introduction = "# Status\n\n" + "The broker completed the request and recorded its result. ".repeat(35) +
  "\n\n- Parent\n  - Nested detail\n\n";
export const longMarkdownPrefix = introduction;
export const longMarkdownTail = [
  "Working",
  " through the list",
  " and checking the results",
  " for every requested service.",
] as const;

export const markdownAppendCases = [
  ["late reference", [introduction + "[Guide][docs]\n\nMore prose", "\n\n> [docs]: https://example.com/guide"]],
  ["late footnote", [introduction + "See the note", ".[^note]\n\nMore prose", "\n\n[^note]: The note body."]],
  ["nested loose list", [introduction, "1. Outer", "\n\n   - Inner", "\n\n2. Again", "\n\nA separate paragraph"]],
  ["table", [introduction, "Step | Result", "\n--- | ---", "\nResolve | OK", "\n\nAfterward"]],
  ["unfinished fence", [introduction, "```ts\nconst x = 1", "\n\nconst y = 2", "\n```\n\nDone"]],
  ["fence with non-ASCII whitespace", [introduction, "```ts\ncode\n```\u00a0", "\n\nStill fenced"]],
  ["raw block spanning a blank", [introduction + "<!-- Readable\n\n", "Still in the comment\n\n", "-->\n\nDone"]],
  ["CRLF", [introduction.replace(/\n/g, "\r\n"), "Work", " in progress"]],
] as const;

export const longTranscriptSize = 80;
export const longTranscriptPageSize = 20;
export function transcriptFixtureText(seq: number) {
  return `Transcript message ${seq}. The earlier conversation stays readable while the reply grows.`;
}
