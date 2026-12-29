import { MarkdownContent } from "./blocks/text-block";

/** Goals, results, comments and questions are Markdown that people and agents write. */
export function WorkspaceText({ text, className = "type-body" }: { readonly text: string; readonly className?: string }) {
  return <div dir="auto" className={`min-w-0 [overflow-wrap:anywhere] ${className}`}>
    <MarkdownContent text={text} nestedHeadings />
  </div>;
}
