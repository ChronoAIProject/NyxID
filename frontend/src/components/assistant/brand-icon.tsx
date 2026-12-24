import { ServiceIcon, type ServiceIconSize } from "@/components/service-icon";
import { cn } from "@/lib/utils";

/**
 * Full-colour brand marks for the assistant (DESIGN.md "Assistant workspace
 * pages"). The shared catalogue glyphs stay monochrome everywhere else, Plugins
 * included; in chat, the New agent app picker and Approvals the best-known
 * services show their own colours. Files live in `public/assistant/brands/`.
 *
 * `mono` marks are drawn in black only, so night mode turns them white.
 */
const BRANDS: Readonly<Record<string, { readonly file: string; readonly mono?: true }>> = {
  "llm-anthropic": { file: "claude" },
  "api-discord": { file: "discord" },
  "api-discord-bot": { file: "discord" },
  "api-elevenlabs": { file: "elevenlabs", mono: true },
  "api-github": { file: "github", mono: true },
  "api-github-pat": { file: "github", mono: true },
  "api-google-gmail": { file: "gmail" },
  "api-google-calendar": { file: "google-calendar" },
  "api-google-drive": { file: "google-drive" },
  "api-google-sheets": { file: "google-sheets" },
  "api-notion": { file: "notion", mono: true },
  "llm-openai": { file: "openai", mono: true },
  "llm-openai-codex": { file: "openai", mono: true },
  "api-n8n": { file: "n8n" },
  "api-slack": { file: "slack" },
  "api-slack-bot": { file: "slack" },
  "api-stripe": { file: "stripe" },
  "api-telegram-bot": { file: "telegram" },
  "api-twilio": { file: "twilio" },
  "api-whatsapp-business": { file: "whatsapp" },
  "api-twitter": { file: "x", mono: true },
  "tools-elevenlabs": { file: "elevenlabs", mono: true },
};

/**
 * Catalogue slugs come with or without their `api-` / `llm-` prefix ("openai"), as in
 * `SERVICE_ICONS`; Approvals adds `api-` to whatever the request names ("api-llm-openai").
 */
function brandFor(slug: string) {
  const bare = slug.replace(/^(?:api|llm|tools)-/, "");
  return BRANDS[slug] ?? BRANDS[`api-${bare}`] ?? BRANDS[`llm-${bare}`] ?? BRANDS[bare];
}

/** Same scale as `ServiceIcon`, so a brand mark and a catalogue glyph swap in place. */
const SIZE_CLASS: Readonly<Record<ServiceIconSize, string>> = {
  "2xs": "h-3.5 w-3.5",
  xs: "h-4 w-4",
  sm: "h-5 w-5",
  md: "h-6 w-6",
  lg: "h-8 w-8",
  xl: "h-9 w-9",
};

/**
 * A service's icon in the assistant: its colour brand mark when the service is
 * one of the brands above, otherwise the shared catalogue icon (or its image).
 * The brand mark wins over an icon URL, because that URL is usually the
 * catalogue's own logo, which the shared icon greys out.
 */
export function BrandIcon({
  slug,
  iconUrl,
  size = "sm",
  className,
}: {
  readonly slug?: string | null;
  readonly iconUrl?: string | null;
  readonly size?: ServiceIconSize;
  readonly className?: string;
}) {
  const brand = slug ? brandFor(slug) : undefined;
  if (!brand) return <ServiceIcon slug={slug} iconUrl={iconUrl} size={size} className={className} />;
  return (
    <img
      loading="lazy"
      decoding="async"
      src={`/assistant/brands/${brand.file}.svg`}
      alt=""
      aria-hidden="true"
      draggable={false}
      data-brand-icon={brand.file}
      className={cn(SIZE_CLASS[size], "shrink-0 object-contain", brand.mono && "dark:invert", className)}
    />
  );
}
