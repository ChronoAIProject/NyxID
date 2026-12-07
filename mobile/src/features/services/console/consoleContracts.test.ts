import assert from "node:assert/strict";
import test from "node:test";
import {
  checksFromDraft,
  displayedMonitoringStatus,
  draftFromConfiguration,
  safeMonitoringPath,
  type MonitoringCheckResult,
} from "./monitoringContracts";

const now = Date.parse("2026-11-03T12:00:00Z");
export const check: MonitoringCheckResult = {
  status: "healthy",
  source: "owner",
  path: "healthz",
  reason: "",
  checked_at: new Date(now - 10_000).toISOString(),
  stale_at: new Date(now + 20_000).toISOString(),
  duration_ms: 3,
  status_code: 200,
  freshness: "fresh",
};

test("status expires locally; stale, invalid, missing and future evidence stay unknown", () => {
  assert.equal(displayedMonitoringStatus(check, now), "healthy");
  assert.equal(displayedMonitoringStatus(check, now + 20_000), "unknown");
  for (const patch of [
    { freshness: "stale" },
    { checked_at: null },
    { checked_at: "invalid" },
    { stale_at: null },
    { checked_at: new Date(now + 1).toISOString() },
    { reason: "no_health_path" },
    { stale_at: check.checked_at },
  ]) {
    assert.equal(
      displayedMonitoringStatus(
        { ...check, ...patch } as MonitoringCheckResult,
        now,
      ),
      "unknown",
    );
  }
});

test("missing readiness stays unknown; only explicit server evidence means not configured", () => {
  assert.equal(displayedMonitoringStatus(null, now), "unknown");
  assert.equal(
    displayedMonitoringStatus(
      {
        ...check,
        status: "unknown",
        checked_at: null,
        stale_at: null,
        freshness: "unknown",
      },
      now,
    ),
    "unknown",
  );
  assert.equal(
    displayedMonitoringStatus(
      {
        ...check,
        status: "not_configured",
        checked_at: null,
        stale_at: null,
        freshness: "unknown",
      },
      now,
    ),
    "not_configured",
  );
});

test("monitoring paths cannot become URLs, traversals or operations through encoding", () => {
  for (const path of [
    "/healthz",
    "https://service/health",
    "health?secret=x",
    "health#fragment",
    "../health",
    "v1/RUN",
    "v1/%65xecute",
    "%252e%252e/health",
    "%2Fhealth",
    "health%3Ftoken",
    "health%20x",
    "health%5Cx",
    "x%",
    "a".repeat(513),
  ])
    assert.equal(safeMonitoringPath(path), false, path);
  for (const path of ["healthz", "api/v1/ready", "ping-status"])
    assert.equal(safeMonitoringPath(path), true, path);
});

test("configuration enforces status cardinality and UTF-8 body limits; disabling clears overrides", () => {
  const draft = draftFromConfiguration({
    user_service_id: "s",
    revision: 5,
    owner_config: {
      health: { path: "healthz", expect_status: [200, 204] },
      readiness: null,
    },
  });
  assert.deepEqual(checksFromDraft(draft), {
    health: { path: "healthz", expect_status: [200, 204] },
    readiness: null,
  });
  for (const statuses of [
    "200,200",
    "99",
    "600",
    "200,",
    "200,201,202,203,204,205,206,207,208",
  ])
    assert.throws(() =>
      checksFromDraft({ ...draft, health: { ...draft.health, statuses } }),
    );
  assert.throws(() =>
    checksFromDraft({
      ...draft,
      health: { ...draft.health, body: "测".repeat(342) },
    }),
  );
  assert.equal(
    checksFromDraft({
      ...draft,
      health: { ...draft.health, body: "测".repeat(341) },
    }).health?.body_contains?.length,
    341,
  );
  assert.equal(
    checksFromDraft({
      ...draft,
      health: { ...draft.health, enabled: false, path: "bad?path" },
    }).health,
    null,
  );
});
