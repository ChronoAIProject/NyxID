# Nyx Programs proofs

[Nyx Programs](NYX_PROGRAMS.md) schedules calls from each run’s journal snapshot.
Cargo compiles the [rules module](../crates/nyxid-programs/src/rules/mod.rs) into
`nyxid-programs`. Verus checks the same Rust bodies. The rules take facts as
arguments and do no I/O.

## What Verus checks

| Rule | Guarantee |
| --- | --- |
| [Changes and recovery](../crates/nyxid-programs/src/rules/transition.rs) | For any two acknowledged markers at a position, the first attempt has a durable **unsent** wait and an approval intervenes. A possibly sent change cannot be retried. Rust consumes the permit at handler entry. Recovery of an open marker gives `Unknown`, even before handler entry. A lost read becomes a recorded rejection. |
| [Scheduling](../crates/nyxid-programs/src/rules/schedule.rs) | Only a fresh acknowledgment yields a permit for that position. The first unknown outcome or recovered marker blocks the whole run. A change runs alone after every earlier answer. At most eight consecutive reads can overlap. A valid snapshot returns `Stop` while reads drain, after a stop, when all answers have been fed or when a buffered wait prevents admission. An invalid cursor or prefix gives `Mismatch` unless an unknown outcome takes precedence. |
| Decisions | A later wait stays buffered behind an earlier answer or approved read retry in the same group. Only the first unfed position may resume. Equality at the deadline expires the wait. Two approvals require separate waits. A negative decision stops work. Approval for a background owner permits receipt lookup only. Ending with an outstanding background change gives `Unknown`. |
| Committed progress | Each feed takes the next settled position, even when replies arrive out of order. An end, unknown outcome or replay mismatch closes the run once. A closed run schedules nothing. Recovery preserves committed progress. |
| [Bounds](../crates/nyxid-programs/src/rules/budget.rs) | Scheduling stops above 50 positions. Accepted charges equal the mathematical sum, with per-item and cumulative bounds for answer bytes and replay fuel. A passing fit check respects the wire and value limits and requires a mark on a cut. |

## What the host supplies

The journal serializes transitions under a live lease, compares the original
attempt or decision, and retains committed state across restarts. A marker
acknowledgment means this writer won the conditional commit. A failed or
ambiguous commit supplies no permit. The coordinator consumes a permit once
at handler entry, records the whole read group before dispatch and drains
it before asking for more work. Only a typed pre-send wait and a committed
approval can return that position to `Prepared`. An asynchronous owner
retains the original operation.

The host supplies the complete ordered journal, fixed effects, accurate
comparisons of input, requests and replay checkpoints, live authority,
deadlines, dispositions, costs and the size of the fully escaped result.
It commits the selected action, including the terminal outcome, before
advancing. The proofs cover these decisions and their sequences. Database
atomicity, adapter behavior, interpreter determinism and production of the
serialized answer are outside the proof. Integration tests must check them.

## Run the checks

Run [`scripts/prove`](../scripts/prove) and [`scripts/rules`](../scripts/rules)
without arguments from any directory. Both use Rust 1.100.1 through rustup,
Git, curl and Python 3.9+. Each downloads OpenChrono v0.5.7 into a temporary
directory under `target/`, checks its SHA-256 and removes it on exit.

`prove` copies the crate sources and the [control list](../crates/nyxid-programs/proof-controls.json)
once into a private directory. It runs [Verus](../scripts/verify-programs.sh) with `--no-cheating` and
`--no-external-by-default`. The [coverage check](../scripts/check_programs_proofs.py)
compares the source inventory with the whole-module report. Each control
changes executable code inside one function. Both sides of the edit exclude
attributes, contracts, comments, specification functions and proof blocks.
The new text adds no import, attribute, item, further `let`, early exit or
macro other than `matches!`. A repeated key in the control file is refused.
OpenChrono runs one named control at a time on the snapshot. The check
compares the verified IDs with the private list before printing the summary.
Verus must report the expected
proof failure inside the named function. A compile error, an error elsewhere
or a successful proof of the altered code fails the check.

Every executable rule needs a control. The check lists verified lemmas without
one. The current charging and scheduling controls break the executable rules
while `cumulative_bound`, `progress`, `end_once`, `feed_in_order`, `active_source`,
`isolation_preserved` and `isolation` still follow from their specifications.
Allowing a change to retry breaks `retry_requires_wait`. Its caller
`change_at_most_once` can still use that lemma's contract.

`rules` fetches locked dependencies and checks the [crate boundaries](../scripts/crate-boundaries.json).
These cover workspace dependencies and the direct external dependencies of
`nyxid-programs`. Unresolved Cargo metadata fails the check. The
[RCI boundary check](../scripts/check-rci-backend-boundary.sh) then checks
backend sources and dependency trees. Ripgrep ignores personal configuration.
Only search exit status 1 means no matches. Errors stop the check with the
search diagnostic. Neither check proves Rust behavior.

Both commands clear inherited `GIT_*` variables for themselves and their
subprocesses and check that the scripts' parent project is the Git worktree
root before and after the run. They ignore `CHECK_WITH_*`. If you set `CHECK_COMMIT` to a full commit
ID, HEAD must match it and the tree must be clean before and after the run.
Pull request checks leave it unset because HEAD is the merge commit. A
successful run exits 0 and ends with five lines. The first identifies the
check, HEAD and tree state. For `prove`, the rest give the verified module,
rule and lemma counts, rejected control IDs, unchallenged counts and other
workspace crates. The proof covers only the rules module of `nyxid-programs`.
The `rules` summary names the checks that passed and reports all code as
unproved.

Failures have no summary. Exit 1 means a check failed, 2 means unexpected
arguments and 3 means no pinned OpenChrono for the platform. The pins cover
Linux x86-64 and macOS Arm64. For verification without controls, run
`scripts/verify-programs.sh` on Linux or macOS (x86-64 or Arm64). Both Verus
commands also require shasum and unzip. `rules` requires Bash and ripgrep.

## Add a rule

1. Put a pure function in `src/rules`. Add a `verus_spec` attribute with a
   meaningful `ensures` clause. Give loops invariants and a decreasing measure.
   Use `dual_spec` to reference executable transitions in history proofs.
2. Add a [boundary test](../crates/nyxid-programs/tests/rules.rs) and exercise
   the host call site. Run `cargo test --locked -p nyxid-programs`.
3. Copy a control in `crates/nyxid-programs/proof-controls.json`. Give it a
   unique `id`, the crate-relative `source` and the rule's name as `function`.
   Keep the same `root` and `extra_args`. Choose a `find` that matches once in
   the executable body. Use `replace` to introduce a mistake such as rejecting
   an exact fit. Leave the contract intact. Set `expect_output` to the Verus
   diagnostic, for example `postcondition not satisfied`.
   These text rules cannot tell a harmless rewrite from a mistake. The
   reviewer of a new or changed control confirms that the edited code gives a
   wrong result for at least one input.
4. For a lemma, change executable code in the same file and name the unchanged
   lemma as `function`. Run `scripts/prove` and check the rejected IDs and
   unchallenged names. Run `scripts/rules` to check the dependency boundaries.
