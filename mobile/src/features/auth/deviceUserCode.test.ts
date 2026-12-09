import assert from "node:assert/strict";
import test from "node:test";

import {
  extractAuthDeviceUserCodeFromQr,
  normalizeAuthDeviceUserCode,
  formatAuthDeviceUserCode,
  type AuthDeviceQrTrustPolicy,
} from "./deviceUserCode";

const productionTrust: AuthDeviceQrTrustPolicy = {
  appScheme: "nyxid",
  webOrigins: ["https://app.nyxid.test", "https://nyxid.onelink.test"],
  allowHttp: false,
};

const developmentTrust: AuthDeviceQrTrustPolicy = {
  ...productionTrust,
  webOrigins: [...productionTrust.webOrigins, "http://localhost:3000"],
  allowHttp: true,
};

test("eight-character QR codes retain the installed public format", () => {
  const code = extractAuthDeviceUserCodeFromQr("https://app.nyxid.test/login/device?user_code=ABCD-EFGH", productionTrust);
  assert.equal(code, "ABCDEFGH");
  assert.equal(formatAuthDeviceUserCode(code!), "ABCD-EFGH");
});

test("extracts a code from the trusted HTTPS device-login URL", () => {
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test/login/device?user_code=ABCD-EFGH",
      productionTrust
    ),
    "ABCDEFGH"
  );
});

test("accepts HTTP only for an explicitly trusted development origin", () => {
  const url = "http://localhost:3000/login/device?user_code=ABCD-EFGH";
  assert.equal(extractAuthDeviceUserCodeFromQr(url, developmentTrust), "ABCDEFGH");
  assert.equal(extractAuthDeviceUserCodeFromQr(url, productionTrust), null);
});

test("extracts codes from both NyxID custom-scheme deep-link shapes", () => {
  for (const url of [
    "nyxid://login/device?user_code=ABCD-EFGH",
    "nyxid:///login/device?user_code=ABCD-EFGH",
  ]) {
    assert.equal(extractAuthDeviceUserCodeFromQr(url, productionTrust), "ABCDEFGH");
  }
});

test("rejects a web URL from an untrusted or authority-confused host", () => {
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://evil.test/login/device?user_code=ABCD-EFGH",
      productionTrust
    ),
    null
  );
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test@evil.test/login/device?user_code=ABCD-EFGH",
      productionTrust
    ),
    null
  );
});

test("rejects the wrong login path", () => {
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test/login/other?user_code=ABCD-EFGH",
      productionTrust
    ),
    null
  );
});

test("rejects a URL without user_code", () => {
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test/login/device?code=ABCD-EFGH",
      productionTrust
    ),
    null
  );
});

test("rejects duplicate user_code parameters, including encoded keys", () => {
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test/login/device?user_code=ABCD-EFGH&user%5Fcode=JKLM-NPQR",
      productionTrust
    ),
    null
  );
});

test("rejects malformed and non-URL input", () => {
  assert.equal(extractAuthDeviceUserCodeFromQr("not a URL", productionTrust), null);
  assert.equal(
    extractAuthDeviceUserCodeFromQr(
      "https://app.nyxid.test/login/device?user_code=%ZZ",
      productionTrust
    ),
    null
  );
});

test("normalizes ambiguous characters I/L to 1, O to 0, and U to V", () => {
  assert.equal(normalizeAuthDeviceUserCode("iLou-aubc"), "110VAVBC");
});

test("camera routes only exact staging HTTPS device QR origins", async () => {
  const { extractCameraLoginRequest } = await import("./deviceUserCode");
  const path = "/login/device?user_code=ABCD-EFGH";
  for (const host of ["staging.nyxid.ai", "staging-api.nyxid.ai:443"]) {
    assert.deepEqual(extractCameraLoginRequest(`https://${host}${path}`), {
      kind: "staging-device", environment: "staging", userCode: "ABCDEFGH",
    });
  }
  for (const url of [
    `http://staging.nyxid.ai${path}`, `https://staging.nyxid.ai.other.test${path}`,
    `https://user@staging.nyxid.ai${path}`, `https://staging.nyxid.ai:8443${path}`,
    `https://staging.nyxid.ai${path}&user_code=ZYXW-VTSR`,
  ]) assert.equal(extractCameraLoginRequest(url), null);
});

test("camera pins both staging kinds, production HTTPS, and leaves custom schemes unpinned", async () => {
  const { extractCameraLoginRequest } = await import("./deviceUserCode");
  for (const kind of ["device", "agent-key"]) {
    for (const host of ["staging.nyxid.ai", "staging-api.nyxid.ai"]) {
      assert.deepEqual(extractCameraLoginRequest(`https://${host}/login/${kind}?user_code=ABCD-EFGH`), {
        kind: `staging-${kind}`, environment: "staging", userCode: "ABCDEFGH",
      });
    }
    assert.equal(extractCameraLoginRequest(`nyxid://login/${kind}?user_code=ABCD-EFGH`)?.environment, "unpinned");
    const { hookHarness } = await import("../assistant/assistantHookTestHarness");
    const { fileURLToPath } = await import("node:url");
    const h = hookHarness({ "../../lib/env": { IS_DEV_BUILD: false, NYXID_APP_SCHEME: "nyxid", NYXID_TRUSTED_API_BASE_URLS: ["https://api.nyxid.ai/api/v1"], NYXID_TRUSTED_FRONTEND_URLS: ["https://nyxid.ai"], NYXID_UNIVERSAL_LINK_HOST: "api.nyxid.ai" } });
    const parser = h.load(fileURLToPath(new URL("./deviceUserCode.ts", import.meta.url))) as typeof import("./deviceUserCode");
    assert.equal(parser.extractCameraLoginRequest(`https://nyxid.ai/login/${kind}?user_code=ABCD-EFGH`)?.environment, "production");
  }
});
