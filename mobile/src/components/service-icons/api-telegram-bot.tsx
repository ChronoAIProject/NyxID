// Telegram Bot uses the plain Telegram mark.
import { TelegramGlyph } from "./_shared";

export default function ApiTelegramBotIcon({
  size = 20,
  color,
}: {
  size?: number;
  color?: string;
}) {
  return (
    <TelegramGlyph
      data-slug="api-telegram-bot"
      size={size}
      color={color}
    />
  );
}
