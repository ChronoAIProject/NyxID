// Slack Bot uses the plain Slack mark.
import { SlackGlyph } from "./_shared";

export default function ApiSlackBotIcon({
  className,
}: {
  className?: string;
}) {
  return <SlackGlyph data-slug="api-slack-bot" className={className} />;
}
