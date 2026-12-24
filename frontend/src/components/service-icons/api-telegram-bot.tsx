// Telegram Bot uses the plain Telegram mark.
import { TelegramGlyph } from "./_shared";

export default function ApiTelegramBotIcon({
  className,
}: {
  className?: string;
}) {
  return <TelegramGlyph data-slug="api-telegram-bot" className={className} />;
}
