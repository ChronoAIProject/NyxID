// Discord Bot uses the plain Discord mark.
import { DiscordGlyph } from "./_shared";

export default function ApiDiscordBotIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return <DiscordGlyph data-slug="api-discord-bot" size={size} color={color} />;
}
