// Node stands in for the issuer. The private key stays here for this test run.
const { generateKeyPairSync, sign } = require("node:crypto");
const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const header = { alg: "RS256", typ: "JWT", kid: "test" };
const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");

exports.jwks = () => JSON.stringify({
  keys: [{ ...publicKey.export({ format: "jwk" }), kid: header.kid }],
});

exports.token = claims => {
  const iat = Math.floor(Date.now() / 1000);
  const body = { iat, exp: iat + 60, sub: "person", iss: "https://nyxid.test", ...JSON.parse(claims) };
  const input = encode(header) + "." + encode(body);
  return input + "." + sign("sha256", Buffer.from(input), privateKey).toString("base64url");
};
