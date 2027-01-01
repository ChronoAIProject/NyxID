// Run for any candidate that lacks billing:sandbox-raw-finance-v5, including v4.
// The release controller serializes preflight with raw financial activation
// and keeps raw debit disabled throughout a clean downgrade.
function present(collection, filter) {
  return db.getCollection(collection).aggregate([
    { $match: filter },
    { $limit: 1 },
    { $project: { _id: 0, found: { $literal: true } } },
  ], { readConcern: { level: "majority" }, maxTimeMS: 10000 }).hasNext();
}

// There is no final cutoff for late facts or corrections. A closed period
// can still waive a whole interval, even when today's queue is empty.
function restrictionPeriodCount() {
  const totals = db.getCollection("billing_wallet").aggregate([
    { $match: { cma_restrictions: { $exists: true } } },
    { $group: { _id: null, periods: { $sum: { $size: "$cma_restrictions" } } } },
  ], { readConcern: { level: "majority" }, maxTimeMS: 10000 }).toArray();
  if (totals.length === 0) return 0;
  const count = Number(totals[0].periods);
  if (!Number.isSafeInteger(count) || count < 0) throw new Error("Unknown period count");
  return count;
}

let result;
try {
  db.getMongo().setReadPref("primary");
  const required = ["billing_wallet", "usage_meter"];
  const names = [...required, "schema_migrations", "sandbox_usage_applications_v1"];
  const hello = db.hello();
  const collections = db.getCollectionInfos({ name: { $in: names } });
  if (!hello.isWritablePrimary || (!hello.setName && hello.msg !== "isdbgrid") ||
      !required.every((name) => collections.some((item) => item.name === name)) ||
      collections.some((item) => item.type !== "collection")) {
    throw new Error("Unverified NyxID database");
  }

  result = {
    financialFloorPresent: present("schema_migrations", { _id: { $in: [
      "sandbox_raw_financial_protocol_v1", "sandbox_raw_financial_protocol_v2",
      "sandbox_raw_financial_protocol_v3",
    ] } }),
    financialApplicationsPresent: present("sandbox_usage_applications_v1", {
      $or: [{ status: { $ne: "shadow" } }, { "deliveries.0": { $exists: true } }],
    }),
    rawMetersPresent: present("usage_meter", {
      operation: "raw_usage_v2",
      metric: { $in: ["sandbox_cpu_millis_seconds", "sandbox_memory_mib_seconds", "sandbox_disk_gib_seconds"] },
    }),
    restrictionPeriodCount: restrictionPeriodCount(),
    crossingPresent: present("billing_wallet", { cma_crossing: { $exists: true } }),
    walletPairPresent: present("billing_wallet", { cma_wallet_pair: { $exists: true } }),
    walletRevisionPresent: present("billing_wallet", { sandbox_financial_revision: { $exists: true } }),
  };
} catch {
  print(JSON.stringify({ compatibility: "unknown" }));
  quit(2);
}

const refused = Object.values(result).some(Boolean);
print(JSON.stringify({ compatibility: refused ? "refused" : "compatible", ...result }));
quit(refused ? 2 : 0);
