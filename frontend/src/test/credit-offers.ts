const offer = {
  id: crypto.randomUUID(),
  version: 1,
  title: "Welcome credits",
  amount: "1.000000000001",
  starts_at: "2026-01-01T00:00:00.000Z",
  ends_at: "2099-01-01T00:00:00.000Z",
  expiry: { days: 1 },
};
export const view = {
  ...offer,
  restricted: false,
  state: "claimable",
  receipt: null,
};
export const receipt = {
  id: crypto.randomUUID(),
  expires_at: "2099-01-02T00:00:00.000Z",
  pending: false,
};
export const draft = {
  ...offer,
  state: "draft",
  count: 0,
  created_at: offer.starts_at,
  audience: "both",
  join_at: offer.starts_at,
  max_claims: 2,
  all_services: true,
  service_refs: [],
  service_limits: [],
};
export const claim = {
  id: receipt.id,
  user_id: crypto.randomUUID(),
  user_name: null,
  user_email: null,
  claimed_at: offer.starts_at,
};
