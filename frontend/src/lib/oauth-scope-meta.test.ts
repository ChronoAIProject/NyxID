import { expect, it } from "vitest";
import { OAUTH_SCOPE_META } from "./constants";

// The scopes that NyxID's discovery document offers. Consent pages show a raw scope name for one without a text.
it.each(["openid", "profile", "email", "roles", "groups", "offline_access", "machine", "org_memberships:read"])(
  "explains %s on the consent page",
  (scope) => {
    expect(OAUTH_SCOPE_META[scope]?.title).toBeTruthy();
    expect(OAUTH_SCOPE_META[scope]?.description).toBeTruthy();
  },
);
