# Code mode proofs

[Code mode](MCP_CODE_MODE.md) schedules calls from each run’s journal snapshot.
Cargo compiles the [rules module](../crates/nyxid-code-mode/src/rules/mod.rs) into
`nyxid-code-mode`. Verus checks the same Rust bodies. The rules take facts as
arguments and do no I/O.

## What Verus checks

| Rule | Guarantee |
| --- | --- |
| [Changes and recovery](../crates/nyxid-code-mode/src/rules/transition.rs) | For any two acknowledged markers at a position, the first attempt has a durable **unsent** wait and an approval intervenes. A possibly sent change cannot be retried. Rust consumes the permit at handler entry. Recovery of an open marker gives `Unknown`, even before handler entry. A lost read becomes a recorded rejection. |
| [Scheduling](../crates/nyxid-code-mode/src/rules/schedule.rs) | Only a fresh acknowledgment yields a permit for that position. An unknown outcome or recovered marker blocks the whole run. A change runs alone after every earlier answer. At most eight consecutive reads can overlap. No dispatch crosses a failed prefix check or an unmatched request. |
| Decisions | A later wait stays buffered behind an earlier answer or approved read retry in the same group. Only the first unfed position may resume. Equality at the deadline expires the wait. Two approvals require separate waits. A negative decision stops work. Approval for a background owner permits receipt lookup only. Ending with an outstanding background change gives `Unknown`. |
| Committed progress | Each feed takes the next settled position, even when replies arrive out of order. An end, unknown outcome or replay mismatch closes the run once. A closed run schedules nothing. Recovery preserves committed progress. |
| [Bounds](../crates/nyxid-code-mode/src/rules/budget.rs) | Scheduling stops above 50 positions. Accepted charges equal the mathematical sum, with per-item and cumulative bounds for answer bytes and replay fuel. A passing fit check respects the wire and value limits and requires a mark on a cut. |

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

## Add a rule

1. Put a pure function in `src/rules`. Add a `verus_spec` attribute with a
   meaningful `ensures` clause. Give loops invariants and a decreasing measure.
   Use `dual_spec` to reference executable transitions in history proofs.
2. Add a [boundary test](../crates/nyxid-code-mode/tests/rules.rs) and exercise
   the host call site. Run `cargo test --locked -p nyxid-code-mode`.
3. Run [scripts/verify-code-mode.sh](../scripts/verify-code-mode.sh) with
   Rust 1.100.1, rustup, curl, shasum, unzip and Python 3.9+ on Linux or macOS
   (x86-64 or Arm64). The script checks the pinned download and runs Verus with
   `--no-cheating`. The [coverage check](../scripts/check_code_mode_proofs.py)
   compares the source inventory with the whole-module report. In a scratch copy,
   break the body, confirm a proof fails, restore it and verify again.
