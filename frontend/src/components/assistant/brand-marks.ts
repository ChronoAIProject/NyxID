import type { SPEC_CATALOG_SLUGS } from "@/components/service-icons";

/**
 * Which full-colour mark each service shows (DESIGN.md "Assistant workspace
 * pages"). `file` names an SVG in `public/assistant/brands/`. At night, `mono`
 * marks (officially black or white) are inverted and `plate` marks (coloured,
 * with dark details) sit on a small white plate; every other mark is unchanged.
 */
export type BrandMark = { readonly file: string } & (
  | { readonly mono?: true; readonly plate?: never }
  | { readonly mono?: never; readonly plate?: true }
);

/** Catalogue slugs, provider slugs and tools name one service with different prefixes. */
type BareSlug<Slug extends string> = Slug extends `${"api" | "llm"}-${infer Name}` ? Name : Slug;

/**
 * Keyed by slug without its prefix. The type covers every catalogue slug, so
 * adding a service without a mark fails the type check.
 */
export const BRANDS = {
  airtable: { file: "airtable" },
  anthropic: { file: "anthropic", mono: true },
  asana: { file: "asana" },
  attio: { file: "attio", mono: true },
  aurinko: { file: "aurinko" },
  "aws-cost-explorer": { file: "aws-cost-explorer" },
  bitbucket: { file: "bitbucket" },
  box: { file: "box" },
  calendly: { file: "calendly" },
  "capsule-crm": { file: "capsule-crm" },
  clickup: { file: "clickup" },
  cloudflare: { file: "cloudflare" },
  cohere: { file: "cohere", plate: true },
  crowdin: { file: "crowdin" },
  deepseek: { file: "deepseek" },
  dialpad: { file: "dialpad", plate: true },
  discord: { file: "discord" },
  "discord-bot": { file: "discord" },
  dropbox: { file: "dropbox" },
  elevenlabs: { file: "elevenlabs", mono: true },
  eventbrite: { file: "eventbrite" },
  facebook: { file: "facebook" },
  // Feishu is Lark's name in China; the icon is the same.
  feishu: { file: "lark", plate: true },
  "feishu-bot": { file: "lark", plate: true },
  figma: { file: "figma" },
  firecrawl: { file: "firecrawl" },
  github: { file: "github", mono: true },
  "github-pat": { file: "github", mono: true },
  gitlab: { file: "gitlab" },
  google: { file: "google" },
  "google-ai": { file: "google-ai" },
  "google-calendar": { file: "google-calendar" },
  "google-cloud": { file: "google-cloud" },
  "google-docs": { file: "google-docs" },
  "google-drive": { file: "google-drive" },
  "google-gmail": { file: "gmail" },
  "google-sheets": { file: "google-sheets" },
  "google-slides": { file: "google-slides" },
  "google-workspace": { file: "google" },
  hubspot: { file: "hubspot" },
  ifttt: { file: "ifttt" },
  "ifttt-mcp": { file: "ifttt" },
  intercom: { file: "intercom" },
  jira: { file: "jira" },
  lark: { file: "lark", plate: true },
  "lark-bot": { file: "lark", plate: true },
  linear: { file: "linear", mono: true },
  linkedin: { file: "linkedin" },
  microsoft: { file: "microsoft" },
  miro: { file: "miro" },
  mistral: { file: "mistral" },
  n8n: { file: "n8n" },
  notion: { file: "notion", mono: true },
  openai: { file: "openai", mono: true },
  "openai-codex": { file: "openai", mono: true },
  openclaw: { file: "openclaw" },
  openrouter: { file: "openrouter" },
  pagerduty: { file: "pagerduty" },
  posthog: { file: "posthog", plate: true },
  "posthog-eu": { file: "posthog", plate: true },
  productboard: { file: "productboard" },
  railway: { file: "railway", mono: true },
  reddit: { file: "reddit" },
  sentry: { file: "sentry", plate: true },
  shippo: { file: "shippo" },
  slack: { file: "slack" },
  "slack-bot": { file: "slack" },
  spotify: { file: "spotify" },
  square: { file: "square", mono: true },
  stripe: { file: "stripe" },
  supabase: { file: "supabase" },
  "supabase-management": { file: "supabase" },
  "telegram-bot": { file: "telegram" },
  telnyx: { file: "telnyx" },
  tiktok: { file: "tiktok" },
  todoist: { file: "todoist" },
  twilio: { file: "twilio" },
  twitch: { file: "twitch" },
  twitter: { file: "x", mono: true },
  "whatsapp-business": { file: "whatsapp" },
  xai: { file: "xai", mono: true },
  "zoho-mail": { file: "zoho-mail" },
  zoom: { file: "zoom" },
} satisfies Readonly<Record<BareSlug<(typeof SPEC_CATALOG_SLUGS)[number]> | "n8n" | "zoho-mail", BrandMark>>;

/**
 * The service a slug names in any of its forms: "llm-openai", a provider's
 * "openai", "tools-firecrawl", "platform-telnyx". Approvals adds `api-` to
 * whatever the request names, so prefixes can also stack ("api-llm-openai").
 */
export function bareSlug(slug: string): string {
  return slug.replace(/^(?:(?:api|llm|tools|platform)-)+/, "");
}

export function brandFor(slug: string): BrandMark | undefined {
  const bare = bareSlug(slug);
  return Object.hasOwn(BRANDS, bare) ? BRANDS[bare as keyof typeof BRANDS] : undefined;
}
