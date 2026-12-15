// Derivation logic for the assistant Plugins marketplace (Connectors tab).
// Merges the user's real connected services (`GET /api/v1/keys`) with the
// service catalog (`GET /api/v1/catalog`): connected rows render as "Added",
// catalog entries with no matching connection as "Available to add".

import { credentialVerificationMeta, connectionVerificationLabel } from "@/lib/credential-verification";
import type { StatusVariant } from "@/lib/status-contract";
import type { CatalogEntry, KeyInfo } from "@/types/keys";
import type { ConnectCardContentBlock } from "@/types/assistant";

export type PluginKind = "connector" | "skill";

export interface ConnectorCardItem {
  readonly id: string;
  readonly name: string;
  readonly initial: string;
  /** Catalog slug for the shared ServiceIcon brand glyph; null = custom
   *  service with no catalog backing (tile falls back to the initial). */
  readonly iconSlug: string | null;
  /** Uploaded icon (connection override, else catalog icon); preferred over
   *  the slug glyph when present. */
  readonly iconUrl?: string | null;
  readonly category: string;
  readonly description: string;
  /** Footer meta shown for not-yet-added items (e.g. "api key", "oauth"). */
  readonly meta: string;
  readonly added: boolean;
  /**
   * Added items only: every UserService id behind this card. A service with
   * several credentials keeps them all here so the manage modal can show them
   * together rather than handing the user off to the Studio keys list.
   */
  readonly manageKeyIds?: readonly string[];
  /**
   * Added items only: every connection behind this card is disabled, so the
   * assistant cannot use it. A card with a mix of enabled and disabled
   * connections is NOT marked — it still has a working way in, and flagging it
   * would misreport the service as unavailable.
   *
   * Disabled connections are deliberately still listed under "Added" rather
   * than falling back to "Available to add": the catalog card is the connect
   * affordance, so showing one here would invite a user to create a second
   * connection when what they wanted was to re-enable the one they have.
   */
  readonly disabled?: boolean;
  readonly verificationLabel?: string;
  /** The status tone behind `verificationLabel` (green, amber or red dot). */
  readonly verificationVariant?: StatusVariant;
  /** Available items only: catalog slug for the hosted connect link. */
  readonly connectSlug?: string;
  /** Added org-only items: catalog slug for a personal "Connect your own" link. */
  readonly connectOwnSlug?: string;
  /** Available items the hosted page cannot set up (SSH): Studio catalog slug. */
  readonly advancedSetupSlug?: string;
}

export interface ConnectorItems {
  readonly added: readonly ConnectorCardItem[];
  readonly available: readonly ConnectorCardItem[];
  readonly models: readonly ConnectorCardItem[];
}

/** Tile initial: first letters of the first two words ("OpenClaw Gateway"
 *  → "OG"), or the first letter for single-word names ("Stripe" → "S"). */
export function connectorInitial(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const first = words[0]?.charAt(0) ?? "?";
  const second = words.length > 1 ? (words[1]?.charAt(0) ?? "") : "";
  return `${first}${second}`.toUpperCase();
}

/** Human auth-kind label for a catalog entry, mirroring the connect flow
 *  the entry drives (same shape detection as the CLI wizard catalog grid). */
function catalogMeta(entry: CatalogEntry): string {
  if (entry.service_type === "ssh") return "SSH";
  const providerType = (entry.provider_type ?? "").toLowerCase();
  if (providerType === "oauth2") return "OAuth";
  if (providerType === "device_code") return "Device code";
  if (!entry.requires_credential) return "No credential required";
  if (
    entry.token_exchange_credential_fields &&
    entry.token_exchange_credential_fields.length > 0
  ) {
    return "Token exchange";
  }
  if (entry.requires_gateway_url) return "Self-hosted";
  return "API key";
}

function categoryOf(serviceType: string): string {
  return serviceType === "ssh" ? "Connector · SSH" : "Connector";
}

/**
 * Which connect modality a catalog entry actually drives.
 *
 * The assistant's `connect_card` block carries an `auth_kind`, but it is
 * display data only — the live authorization frame doesn't know the modality,
 * so the transport fills in `"api_key"` as a placeholder. The card must
 * resolve the real one from the catalog before choosing an affordance, or an
 * OAuth service gets offered a paste-your-key button.
 *
 * Same detection as `catalogMeta` above, narrowed to the three modalities the
 * card renders. Anything that isn't OAuth or device code is handled by the
 * credential form, so it maps to `api_key`.
 */
export function catalogAuthKind(
  entry: CatalogEntry,
): ConnectCardContentBlock["auth_kind"] {
  const providerType = (entry.provider_type ?? "").toLowerCase();
  if (providerType === "oauth2") return "oauth";
  if (providerType === "device_code") return "device_code";
  return "api_key";
}

/** The tone of the label `connectionVerificationLabel` chose for these keys. */
function verificationVariant(keys: readonly KeyInfo[], label: string | undefined): StatusVariant | undefined {
  if (!label) return undefined;
  return keys
    .filter((key) => key.is_active)
    .map(credentialVerificationMeta)
    .find((meta) => meta?.label === label)?.variant;
}

/** One card per connected SERVICE: a service with several credentials still
 *  renders once (no duplicates), with the connection count as its meta. */
function addedServiceItem(
  slug: string,
  group: readonly KeyInfo[],
  catalogBySlug: ReadonlyMap<string, CatalogEntry>,
): ConnectorCardItem {
  const first = group[0] as KeyInfo;
  const catalogEntry = catalogBySlug.get(slug);
  const name = catalogEntry?.name ?? first.catalog_service_name ?? first.label;
  const verificationLabel = connectionVerificationLabel(group);
  const endpointDescription = credentialVerificationMeta(first)?.tooltip ?? (!first.auto_connected && first.endpoint_url
    ? `Connected through the NyxID proxy (${first.endpoint_url}).`
    : "Connected through the NyxID proxy.");
  return {
    id: `service:${slug}`,
    name,
    initial: connectorInitial(name),
    iconSlug: slug,
    iconUrl:
      (group.length === 1 ? first.icon_url : null) ||
      first.catalog_icon_url ||
      catalogEntry?.icon_url ||
      null,
    category: categoryOf(first.service_type),
    description:
      catalogEntry?.description?.trim() ||
      first.description?.trim() ||
      endpointDescription,
    meta:
      group.length > 1
        ? `${String(group.length)} connections`
        : first.credential_type.replaceAll("_", " "),
    added: true,
    verificationLabel,
    verificationVariant: verificationVariant(group, verificationLabel),
    disabled: group.every((key) => key.is_active === false),
    manageKeyIds: group.map((key) => key.id),
    connectOwnSlug:
      catalogEntry &&
      catalogEntry.service_type !== "ssh" &&
      catalogEntry.requires_credential &&
      group.every((key) => key.credential_source?.type === "org")
        ? slug
        : undefined,
  };
}

function addedCustomItem(key: KeyInfo): ConnectorCardItem {
  const endpointDescription = credentialVerificationMeta(key)?.tooltip ?? (!key.auto_connected && key.endpoint_url
    ? `Connected through the NyxID proxy (${key.endpoint_url}).`
    : "Connected through the NyxID proxy.");
  return {
    id: `key:${key.id}`,
    name: key.label,
    initial: connectorInitial(key.label),
    iconSlug: null,
    iconUrl: key.icon_url ?? null,
    category: categoryOf(key.service_type),
    description:
      key.description?.trim() ||
      endpointDescription,
    meta: key.credential_type.replaceAll("_", " "),
    added: true,
    verificationLabel: connectionVerificationLabel([key]),
    verificationVariant: verificationVariant([key], connectionVerificationLabel([key])),
    disabled: key.is_active === false,
    manageKeyIds: [key.id],
  };
}

function availableItem(entry: CatalogEntry): ConnectorCardItem {
  return {
    id: `catalog:${entry.slug}`,
    name: entry.name,
    initial: connectorInitial(entry.name),
    iconSlug: entry.slug,
    iconUrl: entry.icon_url,
    category: categoryOf(entry.service_type),
    description: entry.description?.trim() || `Proxy requests to ${entry.base_url}.`,
    meta: catalogMeta(entry),
    added: false,
    connectSlug: entry.service_type === "ssh" ? undefined : entry.slug,
    advancedSetupSlug: entry.service_type === "ssh" ? entry.slug : undefined,
  };
}

/**
 * Split the marketplace into Added (one card per connected service — several
 * credentials for the same service dedupe into a single card with a
 * connection count; custom services with no catalog slug get one card per
 * key) and Available to add (catalog entries with no connection). Automatic
 * connections are hidden from both sections and excluded from management.
 * The join key is `catalog_service_slug` — never `KeyInfo.slug`, which is the
 * user-facing proxy path and can diverge from the catalog entry (custom
 * labels, auto-suffixing).
 */
export function deriveConnectorItems(
  keys: readonly KeyInfo[],
  catalog: readonly CatalogEntry[],
): ConnectorItems {
  const catalogBySlug = new Map(catalog.map((entry) => [entry.slug, entry]));
  const connectedSlugs = new Set(
    keys.flatMap((key) => key.catalog_service_slug ? [key.catalog_service_slug] : []),
  );
  const bySlug = new Map<string, KeyInfo[]>();
  const custom: KeyInfo[] = [];
  for (const key of keys) {
    if (key.auto_connected || key.credential_binding === "platform") continue;
    if (key.catalog_service_slug) {
      const group = bySlug.get(key.catalog_service_slug) ?? [];
      group.push(key);
      bySlug.set(key.catalog_service_slug, group);
    } else {
      custom.push(key);
    }
  }
  return {
    added: [
      ...[...bySlug.entries()].map(([slug, group]) =>
        addedServiceItem(slug, group, catalogBySlug),
      ),
      ...custom.map(addedCustomItem),
    ],
    available: catalog
      .filter((entry) => !connectedSlugs.has(entry.slug) && !entry.inference && entry.slug !== "chrono-llm" && !entry.platform_key?.available)
      .map(availableItem),
    models: catalog.filter((entry) => entry.inference || entry.slug === "chrono-llm").map(availableItem),
  };
}

/** Case-insensitive marketplace search over the card's visible text. */
export function matchesPluginQuery(
  item: Pick<ConnectorCardItem, "name" | "category" | "description">,
  query: string,
): boolean {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return true;
  return `${item.name} ${item.category} ${item.description}`
    .toLowerCase()
    .includes(normalized);
}
