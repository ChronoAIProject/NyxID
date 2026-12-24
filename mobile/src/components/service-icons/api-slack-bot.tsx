// Slack Bot uses the plain Slack mark.
import { SlackGlyph } from "./_shared";

export default function ApiSlackBotIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <SlackGlyph data-slug="api-slack-bot" size={size} color={color} />;
}
