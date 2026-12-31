// This service is a ChatGPT subscription (the Codex backend), so it uses the
// OpenAI mark, which is also ChatGPT's.
import { OpenAiGlyph } from "./_shared";

export default function LlmOpenaiCodexIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <OpenAiGlyph data-slug="llm-openai-codex" size={size} color={color} />;
}
