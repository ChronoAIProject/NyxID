const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { resolve } = require("node:path");
const { test } = require("node:test");

const endpoint = new URL(process.env.NYXID_TEST_DATABASE_URL);
assert.equal(endpoint.protocol, "mongodb:");
assert.equal(endpoint.hostname, "127.0.0.1");
assert.ok(endpoint.port && endpoint.searchParams.get("replicaSet"));
assert.ok(!endpoint.username && !endpoint.password);
endpoint.pathname = `/sandbox_rollback_${randomUUID().replaceAll("-", "")}`;

const script = resolve(__dirname, "../check-sandbox-usage-rollback.js");

function run(...args) {
  const result = spawnSync("mongosh", [endpoint.href, "--quiet", ...args], {
    encoding: "utf8", timeout: 20000,
  });
  assert.ifError(result.error);
  return result;
}

function writeFixture(expression) {
  const result = run("--eval", expression);
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

function preflight(status, expected) {
  const hash = () => writeFixture("print(db.runCommand({dbHash:1}).md5)");
  const before = hash();
  const result = run("--file", script);
  assert.equal(result.status, status, result.stderr);
  assert.doesNotMatch(result.stdout, /owner_id|private-owner/);
  const metadata = JSON.parse(result.stdout);
  for (const [field, value] of Object.entries(expected)) {
    assert.equal(metadata[field], value);
  }
  assert.equal(hash(), before);
}

test("rollback preflight on a local replica set", async (suite) => {
  suite.after(() => writeFixture("db.dropDatabase()"));

  await suite.test("unknown database refuses", () => {
    preflight(2, { compatibility: "unknown" });
  });

  writeFixture('db.createCollection("usage_meter"); db.createCollection("billing_wallet")');
  await suite.test("clean database permits preflight", () => {
    preflight(0, { compatibility: "compatible" });
  });

  await suite.test("shadow history and a Requests operation collision permit preflight", () => {
    writeFixture(`
      db.sandbox_usage_applications_v1.insertOne({status:"shadow",deliveries:[]});
      db.usage_meter.insertOne({operation:"raw_usage_v2",metric:"requests"});
    `);
    preflight(0, { financialApplicationsPresent: false, rawMetersPresent: false });
  });

  await suite.test("financial application alone refuses", () => {
    writeFixture('db.sandbox_usage_applications_v1.insertOne({_id:"financial",status:"applied"})');
    preflight(2, { financialApplicationsPresent: true });
    writeFixture('db.sandbox_usage_applications_v1.deleteOne({_id:"financial"})');
  });

  const meterStates = [
    ["outstanding", { lago_acked: false }],
    ["dead-lettered", { lago_acked: false, status: "dead_letter", last_error: "fixture" }],
    ["accepted without acknowledgement", { lago_acked: false, attempt: 1 }],
    ["partially delivered", { lago_acked: true }],
    ["fully delivered before refresh", { lago_acked: true }],
  ];
  for (const [state, fields] of meterStates) {
    await suite.test(`${state} meter state refuses`, () => {
      const row = { _id: "raw", operation: "raw_usage_v2", metric: "sandbox_cpu_millis_seconds", ...fields };
      writeFixture(`db.usage_meter.insertOne(${JSON.stringify(row)})`);
      if (state === "partially delivered") {
        const sibling = { ...row, _id: "raw-peer", metric: "sandbox_disk_gib_seconds", lago_acked: false };
        writeFixture(`db.usage_meter.insertOne(${JSON.stringify(sibling)})`);
      }
      preflight(2, { rawMetersPresent: true });
      writeFixture('db.usage_meter.deleteMany({_id:{$in:["raw","raw-peer"]}})');
    });
  }

  for (const [field, indicator] of [
    ["cma_crossing", "crossingPresent"],
    ["cma_wallet_pair", "walletPairPresent"],
  ]) {
    await suite.test(`${field} alone refuses a downgrade`, () => {
      writeFixture(`db.billing_wallet.insertOne({_id:"crossing",${field}:{}})`);
      preflight(2, { [indicator]: true, walletRevisionPresent: false });
      writeFixture('db.billing_wallet.deleteOne({_id:"crossing"})');
    });
  }

  await suite.test("restricted standing alone permits a v3 downgrade", () => {
    writeFixture(`
      db.billing_wallet.insertOne({_id:"standing",cma_standing:{
        reason:"credits_exhausted",revision:1,restricted_since_revision:1,watch:true
      }});
    `);
    preflight(0, { compatibility: "compatible", restrictionPeriodCount: 0 });
    writeFixture('db.billing_wallet.deleteOne({_id:"standing"})');
  });

  await suite.test("count all periods still available to late disk facts", () => {
    writeFixture('db.billing_wallet.insertOne({_id:"old",owner_id:"private-owner",cma_restrictions:[]})');
    preflight(0, { restrictionPeriodCount: 0 });
    writeFixture('db.billing_wallet.updateOne({_id:"old"},{$push:{cma_restrictions:{start_ms:1,end_ms:2}}})');
    preflight(2, { compatibility: "refused", restrictionPeriodCount: 1 });
    writeFixture('db.billing_wallet.insertOne({_id:"new",cma_restrictions:[{start_ms:3,end_ms:4},{start_ms:5,end_ms:null}]})');
    preflight(2, { compatibility: "refused", restrictionPeriodCount: 3 });
    writeFixture('db.billing_wallet.updateOne({_id:"old"},{$set:{cma_restrictions:null}})');
    preflight(2, { compatibility: "unknown" });
    writeFixture('db.billing_wallet.deleteMany({_id:{$in:["old","new"]}})');
  });

  await suite.test("crossing floor alone refuses a v3 candidate", () => {
    writeFixture('db.schema_migrations.insertOne({_id:"sandbox_raw_financial_protocol_v3"})');
    preflight(2, { financialFloorPresent: true });
    writeFixture('db.schema_migrations.deleteOne({_id:"sandbox_raw_financial_protocol_v3"})');
  });

  await suite.test("wallet revision marker alone refuses", () => {
    writeFixture('db.billing_wallet.insertOne({_id:"wallet",sandbox_financial_revision:1})');
    preflight(2, { walletRevisionPresent: true });
    writeFixture('db.billing_wallet.deleteOne({_id:"wallet"})');
  });

  await suite.test("split and waiver floor alone refuses a wallet-only candidate", () => {
    writeFixture('db.schema_migrations.insertOne({_id:"sandbox_raw_financial_protocol_v2"})');
    preflight(2, { financialFloorPresent: true });
    writeFixture('db.schema_migrations.deleteOne({_id:"sandbox_raw_financial_protocol_v2"})');
  });

  await suite.test("permanent floor refuses after all deliveries and revisions are gone", () => {
    writeFixture('db.schema_migrations.insertOne({_id:"sandbox_raw_financial_protocol_v1"})');
    preflight(2, { financialFloorPresent: true, rawMetersPresent: false, walletRevisionPresent: false });
  });
});
