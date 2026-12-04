const test = require("node:test");
const assert = require("node:assert/strict");
const { qaApiOrigin, validateQaEndpoints } = require("./check-qa-endpoints");

test("accepts the configured backend path and frontend origin", () => {
  const env = {
    QA_API_URL: "https://qa.internal:8443/nyx/api/v1/",
    QA_FRONTEND_URL: "https://qa.internal:443/",
  };
  validateQaEndpoints(env);
  assert.equal(qaApiOrigin(env.QA_API_URL), "https://qa.internal:8443");
  assert.throws(
    () =>
      validateQaEndpoints({
        ...env,
        QA_FRONTEND_URL: env.QA_FRONTEND_URL + "login",
      }),
    /frontend origin/,
  );
});

test("rejects unusable device destinations without echoing supplied values", () => {
  for (const value of [
    undefined,
    "",
    "http://api.nyxid.ai",
    "https://user:private@api.nyxid.ai/api",
    "https://api.nyxid.ai/?private",
    "https://api.nyxid.ai/#private",
    "https://example.invalid",
    "https://localhost:8443",
    "https://127.1",
    "https://[::1]",
  ]) {
    assert.throws(
      () => qaApiOrigin(value),
      (error) =>
        error.message.startsWith("QA_API_URL") &&
        !error.message.includes("private"),
    );
  }
});
