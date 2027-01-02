# Backend test execution and fixture cost

Backend integration tests use real MongoDB 8.0 replica sets for transactions,
CAS, unique/partial/TTL indexes, leases, revocation, recovery and query plans.
Docker is the default local entry point; installing MongoDB or mongosh on the
host is not required. Each fixture still receives a fresh database and its own
runtime-safe client. A fast selection is evidence only for that selection, not
a substitute for the complete CI gate.

## Docker entry points

Install the repository's Rust toolchain and `cargo-nextest` (CI pins 0.9.146),
start Docker, and run from the repository root:

```sh
# Service-pool HTTP, billing, inspection, assistant-policy and AI routes.
python3 scripts/backend-tests.py --tier pool

# Startup signals/migration restarts, index upgrades/races and scoped index checks.
python3 scripts/backend-tests.py --tier schema

# Representative export volume and indexed query-plan assertions.
python3 scripts/backend-tests.py --tier capacity

# Complete ordinary backend suite. CI remains the preferred isolated full run.
python3 scripts/backend-tests.py --tier full

# Explicit domain selection; output records the exact expression and identities.
python3 scripts/backend-tests.py --filter 'test(services::job_health::tests::)'
```

The helper compiles before starting MongoDB, then creates an owned, disk-backed
Docker container using the CI-pinned MongoDB image. `--image` supports another
explicit MongoDB 8.0 image; the actual server version/configuration is recorded.
The container listens on and advertises its published host port, including for
tests exercising replica discovery. Journaling and transactions remain enabled.
`--test-threads` defaults to two; this bounds concurrent local fixture churn
without changing test identities. The helper removes only its own container and
anonymous volumes after preserving diagnostics. It never stops another project
container. Disk-backed storage avoids assuming an 8 GiB tmpfs fits Docker Desktop;
check both the Docker VM's backing disk and the host's disk.

An existing **disposable test** container can be selected with
`--container NAME --port PORT`, provided mongod listens on and the replica set
advertises that same published port. It remains running afterwards. Tests can
also be invoked directly with `NYXID_TEST_DATABASE_URL` for an independently
managed replica set, including optional native MongoDB. That direct invocation
does not get the helper's Docker health monitor. Do not point either entry at
production or a shared application database.

The ordinary suite still runs the same nonignored tests. No test has been moved
to the capacity tier or newly ignored. Pure validation/serialization/path tests
continue using the existing lightweight fixtures. Domain selection does not
change the test implementations or remove their database assertions.

## Differential replay

Run `python3 scripts/backend-tests.py --filter 'test(differential_replay)'`
for a repeatability check. Each case compares two recordings. To compare
revisions, use the same test code in two clean checkouts and a disposable
MongoDB 8 replica set as above. The following example starts at the commit
introducing the recorder (set `recorder` to that commit when testing a later
candidate). Keep both test runs on the same Rust and MongoDB versions.

```sh
recorder=$(git rev-parse HEAD)
first=$(git log -1 --format=%H --diff-filter=A "$recorder" -- backend/src/differential_replay.rs)
older=$(mktemp -d)
records=$(mktemp -d)
git worktree add --detach "$older" dbda4e328
git diff -U1 "$first^" "$recorder" -- backend/src/differential_replay.rs backend/src/main.rs backend/src/handlers/llm_gateway.rs | git -C "$older" apply
export NYXID_TEST_DATABASE_URL='mongodb://127.0.0.1:27831/?replicaSet=rs0&directConnection=true'
NYXID_REPLAY_OUTPUT="$records" cargo test --manifest-path "$older/Cargo.toml" --locked -p nyxid --bin nyxid-server differential_replay -- --test-threads=1
NYXID_REPLAY_BASELINE="$records" cargo test --locked -p nyxid --bin nyxid-server differential_replay -- --test-threads=1
```

Use the actual disposable replica set address in the example. Apply only
test changes to the old tree. Check `git -C "$older" diff` before running
the reference, especially if porting fixtures between later revisions.
Use an empty output directory for each successful reference run. Missing
records, attempts to overwrite a record and differences fail the test.
The first mismatch reports its path. Inspect differences before accepting
a change. The tests never record live traffic.

Fixtures live in `backend/src/differential_replay.rs` and the LLM gateway
tests. Each database run creates its own database, seeds fixed IDs and
timestamps, and snapshots documents in ID order outside the measured interval.
Discovery uses a loopback Axum listener with a fixture principal and the
real conversation handler for active and inactive keys. The LLM example
compares prepared OpenAI streaming bytes at the rewrite boundary. OAuth
starts at provider-token refresh with synthetic credentials and a loopback
WireMock rejection. The test compares the outbound form and the persisted
failure, including preservation of the original credential. For these serial
operations the MongoDB command-start and mock receipt events share one timeline.
No production path gains a recording switch or a second dispatch.

The command log omits driver session IDs, transaction numbers, database
names, cluster times and read preference metadata. It retains transaction
boundaries. Snapshots cover keys, conversations, providers, tokens, erasure
effects and owner write fences. The OAuth case replaces its ephemeral
loopback URL, issuance UUID and generated BSON timestamps with placeholders.
Fixture dates stay fixed. The encrypted fields use stable labels tied to
their original ciphertext. The mock request must carry the exact synthetic
client credentials and refresh grant, and rejection must preserve both
stored token fields byte for byte. No signature is generated by these cases.
For signed fixtures verify the signature and its binding to the sent bytes
before normalizing randomness. Never use real credentials in replay fixtures.

## Comparable full/scoped measurements

```sh
python3 scripts/backend-tests.py --benchmark --tier pool \
  --test-threads 2 --output /tmp/nyxid-pool-cost-new

# Reuse exactly the executables from a CI build, without recompiling:
python3 scripts/backend-tests.py --benchmark --archive-file backend-tests.tar.zst \
  --output /tmp/nyxid-pool-archive-cost-new
```

The output directory must be new. Both modes use the same compiled code, filter,
nextest profile and identity manifest. `NYXID_TEST_POOL_SCHEMA=full` selects the
previous full-site fixture initialization; `scoped` is the normal default. Only
test builds have this switch. Each measurement mode gets a fresh owned MongoDB
container and data volume so the scoped RSS/FD peak cannot inherit the full-site
run's files/cache. Repeat the comparison on the same otherwise idle machine to
assess variance. Compilation is outside the measured test wall time.

On a constrained Docker VM, use a bounded explicit selection with a fresh
container for each comparison. For example, this pilot includes retry/body
replay, exhaustion, and billing across both attempts:

```sh
python3 scripts/backend-tests.py --benchmark --filter \
  'test(=handlers::service_pool_proxy_tests::pool_proxy_retries_429_replays_body_and_respects_cooldown) | test(=handlers::service_pool_proxy_tests::pool_proxy_exhaustion_preserves_the_last_upstream_response) | test(=handlers::service_pool_proxy_tests::billing::pool_proxy_billing_preserves_reported_consumption_from_both_attempts)'
```

The result applies to those three identities. Run the remaining regression
identities in separate fresh-container batches and check their union against
the full selected inventory. Preserve an interrupted batch as failed even if
its unfinished identities pass later. This bounds accumulated physical files
without sharing mutable databases or changing the complete CI inventory.

Evidence includes:

- `inventory.json`, `identities.json` and an identity SHA-256. Fresh JUnit must
  contain every selected ordinary identity exactly once, with no missing,
  duplicate, skipped or failing result. Existing default-ignored tests remain
  visible in the raw inventory. Every retry is counted, including flaky errors.
- `full.xml` / `scoped.xml`, untruncated nextest logs and `results.json`. Fixture
  records are parsed after removing ANSI color codes from nextest output;
  malformed JSON and non-color trailing data still fail the measurement. These
  records separate connection, schema initialization, combined database setup and diagnostic
  inventory time; diagnostic listIndexes calls are outside measured setup.
  The residual test time includes the rest of fixture seeding/application-state
  preparation, upstream preparation, business assertions and teardown. It is not
  a pure assertion CPU measurement or a timing of the entire fixture function.
  These phase timers instrument pool fixtures; selections without those records
  report null setup times rather than claiming zero preparation cost.
- Per-mode preflight and resource JSONL: host RAM/swap/disk/FD limits, separately
  identified Docker VM RAM and container limits, actual MongoDB version,
  WiredTiger cache and snapshot-history configuration; sampled mongod RSS,
  high-water RSS, swap and open FDs. Five-second health checks and 30-second
  resource samples have bounded subprocess timeouts. Very short peaks can be
  missed; resource samples are observations, not allocator/leak attribution.
- Per-mode raw MongoDB logs and terminal container state (including OOM/exit
  status) saved before cleanup. Collection creation and completed index-build event
  counts include only `nyxid_test_*` namespaces. These event counts differ from
  the index definitions inventoried immediately after fixture initialization.

The issue #3342 targets are at least 70% fewer index-build events and at least
40% less fixture setup time. The schema parity test also requires 70% fewer
installed index definitions. Index inventories count physical collections only;
MongoDB views have no indexes of their own. The parity test separately verifies
the full initializer's `usage_api_key_lineage` view remains present and readable.
Record actual results rather than treating either
source counts or passing behavior as a performance measurement.

## Service-pool schema dependencies

Production startup retains the complete initializer, including migrations. The
scoped helper composes the same production functions in `backend/src/db/schema.rs`:

| Domain | Execution dependency |
| --- | --- |
| Users, Agent Keys, organization authorization | Actor identity, active keys and owner/member scope |
| Catalog, providers, connections and pools | Endpoint resolution, credentials, routing/failover and member health |
| Catalog grants, operation authority, roles/groups | Live grants and per-operation admission |
| Approvals | Pending-request deduplication and expiring grants |
| Audit and security effect intents | Chained request audits and transactional authority mutations |
| Invocation diagnostics | Unique opaque handles and expiry for failed pool-route diagnostics |
| Billing | Metering, exact reservations, wallet/grant/allowance funding, ledger and recovery |
| Nodes | Node bindings and authority checks exercised by pool tests |
| Assistant execution and NyxAgent authority | Conversation-bound credentials, acknowledgements and assistant policy |
| Feature flags, coordination and service concurrency | Live policy, fences and concurrency admission |

The NyxAgent authority helper excludes recursive channel/media/voice initialization;
the full initializer still includes it. Extracting authority indexes places seven
message/agent authority indexes before the channel/group initializers; their
collection definitions and options are shared, but this internal NyxAgent order
is not preserved. The domain calls in `db.rs` retain their production order.
Billing retains the complete extracted financial domain rather than selecting
only successful test paths. Fresh fixture databases are preserved inside scenario loops; their mutable data is never shared
across concurrent tests or Tokio runtimes.

`db::schema::tests` checks in one direction that each scoped index exists in full
production startup with identical key order and options. It also checks
idempotence and excludes unrelated domains. It does not require every production
index on a scoped collection: other domains add indexes there, such as
`shared_pool_scope` from shared-agent execution or the usage-rollup indexes on
`audit_log` and `assistant_conversations`. A new fixture execution path must
explicitly include and validate those domain dependencies; this check alone does
not establish their coverage. It exercises real E11000 partial uniqueness for
user email, active service slugs and pending approvals, an eight-way pool
unique-key race, transaction abort, TTL definitions and fixture isolation. Existing startup, migration/index upgrade
and concurrent startup tests retain full initialization.

## CI depth and infrastructure failures

The ordinary and coverage lanes in `backend-tests.yml` each compile one archive,
run [isolated shards](CI_PERFORMANCE.md#backend-test-partitions), then verify
complete identities and coverage.
Related Rust changes run schema/constraint/race tests through that ordinary gate;
representative 50,000-message query-plan coverage remains there as well. `dev`
pushes and release/main gates retain the complete suite under the existing path
selection described in [CI_PERFORMANCE.md](CI_PERFORMANCE.md).

`Backend Fixture Cost` is an additional manual/weekly workflow. It first runs
the complete ordinary suite, then reuses the same archive for the full/scoped
measurement and retains evidence for 30 days. Run it before releases that change
fixture initialization, domain index dependencies or database lifecycle behavior.
It does not replace or weaken the regular correctness or coverage gate.

`ci_resources.py --mongodb` checks the dedicated Docker database before launching,
every 15 seconds during billing smoke, ordinary and coverage execution, and once
after the child exits. Each check allows three consecutive probe failures with
one second between attempts; a successful retry clears the incident. This also
applies to preflight and the final check, so a single slow `mongosh` start cannot
turn a green shard into infrastructure exit 125. Each Docker subprocess has a
five-second timeout, bounding one complete check to at most 32 seconds of probe
and retry waits. Periodic and final checks are serialized. A Docker-confirmed
exited or OOM-killed container fails immediately without retries. Persistent
probe/primary failures or a confirmed exit stop the whole test process group and
return infrastructure code 125, even if a TERM handler exits zero. JUnit from
earlier runs is removed before database startup, and jobs that never executed cannot stage it. Raw logs remain diagnostic evidence; absent
or incomplete execution is never reported as a passing suite.

For the first `dev` push that introduces this wrapper, a maintainer observes the
full `CI` run: inspect `Backend Test`, all backend coverage shards and report
staging, then the full identity/coverage summary. Download resource JSONL,
MongoDB logs/terminal state and fresh JUnit before retrying any failed job.
Distinguish dependency exit 125 from an assertion failure and record whether the
probe exhausted its three attempts. If the new wrapper or fixture causes a
repeatable failure, revert its introducing merge through the normal reviewed
`dev` PR path and rerun the full gate. The fast PR checks do not constitute this
first full execution; keep it as an explicit merge/release acceptance step.

An OOMKilled container is evidence about that container. VM/global OOM requires VM
kernel evidence. Disk-full and FD pressure are different conditions; absent errno
or kernel evidence, sampled high RSS/FD values alone do not prove a leak or EMFILE.
Use the preflight, periodic resources and raw server logs together. Logical
dropDatabase completion does not promise immediate WiredTiger physical reclamation.

Ordinary URL metadata tests retain their original domain URLs and use exact,
task-scoped DNS answers instead of live `example.com` DNS. URL validation and
direct destination checks share that test resolver and still apply their normal
per-address policy. Unknown names fail inside a scope; nested/concurrent scopes
are isolated, and spawned tasks enter their own explicit scope. Private, mixed
public/private, reserved and empty answers remain rejected. No resolver override
is compiled into production. PDF tests require `pdftoppm`; the Linux dependency installer supplies
it, and local users can set `--pdf-renderer /absolute/path/to/pdftoppm` (validated
before execution). An unavailable renderer or replica is an environment failure,
not a product regression or a reason to remove business assertions.
