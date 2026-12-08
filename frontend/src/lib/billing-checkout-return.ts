import { z } from "zod";

const KEY = "nyxid:billing-checkout-return:v1";
const MAX_AGE_MS = 2 * 60 * 60 * 1000;
const recordSchema = z.object({
  actorId: z.string().uuid(),
  ownerId: z.string().uuid().optional(),
  presentation: z.enum(["page", "panel"]),
  expiresAt: z.number().finite(),
});

function navigationUuid(value: string) {
  // Called only after UUID validation. Reconstruct from a fixed alphabet so
  // caller data can contribute only navigation IDs, never arbitrary billing
  // data. Preserve case for the existing v1 storage and identity comparisons.
  const alphabet = "0123456789abcdefABCDEF-";
  return Array.from(value, (character) => alphabet[alphabet.indexOf(character)]).join("");
}

/** Lago's configured return is /billing. Keep only navigation metadata in this
 * tab, bound to the signed-in person; never a payment or authorization decision. */
export function rememberBillingCheckout(actorId: string | undefined, ownerId: string | undefined, presentation: "page" | "panel") {
  if (!actorId) {
    if (ownerId) throw new Error("Sign in again before adding organization credits.");
    return;
  }
  try {
    const parsed = recordSchema.parse({ actorId, ownerId, presentation, expiresAt: Date.now() + MAX_AGE_MS });
    sessionStorage.setItem(KEY, JSON.stringify({
      actorId: navigationUuid(parsed.actorId),
      ownerId: parsed.ownerId === undefined ? undefined : navigationUuid(parsed.ownerId),
      presentation: parsed.presentation === "panel" ? "panel" : "page",
      expiresAt: parsed.expiresAt,
    }));
  } catch {
    if (ownerId) throw new Error("Allow session storage before continuing so payment returns to this organization's Billing view.");
  }
}

export function billingCheckoutReturn(actorId: string | undefined, search: Record<string, unknown>) {
  try {
    const raw = sessionStorage.getItem(KEY);
    if (!raw || !actorId) return undefined;
    const parsed = recordSchema.safeParse(JSON.parse(raw));
    if (!parsed.success || parsed.data.actorId !== actorId || parsed.data.expiresAt <= Date.now() || parsed.data.expiresAt > Date.now() + MAX_AGE_MS) return undefined;
    const { ownerId, presentation } = parsed.data;
    // Lago returns to /billing. Stripe also names the payer in its return URL.
    const params = Object.entries(search).filter(([, value]) => value !== undefined);
    const stripeReturn = params.length === 1 && search.ownerId === (ownerId ?? actorId);
    if (params.length && !stripeReturn) return undefined;
    if (presentation === "panel") return { to: "/assistant" as const, search: { panel: "billing" as const, panelOwnerId: ownerId } };
    if (ownerId && !stripeReturn) return { to: "/billing" as const, search: { ownerId } };
  } catch { /* Storage denial or stale data must never change authority. */ }
  return undefined;
}

export function consumeBillingCheckoutReturn(actorId: string | undefined, search: Record<string, unknown>) {
  const destination = billingCheckoutReturn(actorId, search);
  if (actorId) {
    try { sessionStorage.removeItem(KEY); } catch { /* Navigation metadata only. */ }
  }
  return destination;
}
