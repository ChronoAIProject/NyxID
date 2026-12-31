// This service is a ChatGPT subscription (the Codex backend), so it uses the
// OpenAI mark, which is also ChatGPT's.
import { OpenAiGlyph } from "./_shared";

export default function LlmOpenaiCodexIcon({
  className,
}: {
  className?: string;
}) {
  return <OpenAiGlyph data-slug="llm-openai-codex" className={className} />;
}
