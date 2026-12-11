# IMPL: Phase 678 — Rust Jobs gateway route capacity

> **Codex preflight:** Load `bluey-jobs-ops` and the repository-required
> `bluey-ops` before continuing this phase.

## Scope and acceptance

Build on the independent gateway crate at Phase 677 tip `9a2a27f59`. Each
gateway instance requires explicit, nonzero in-flight limits for execution,
reconciliation, and cleanup. Authenticate and classify the route before taking
a slot; shed a saturated route without the adapter polling the body, queuing
in memory, or dispatching to an executor. Hold slots through body processing
and the local executor future; release them on normal completion, parsing
failure, body timeout, and cancellation. One saturated route must not use
another route's slots or make the adapter's health handler queue.

The adapter uses the existing unavailable response envelope on overload. A
command response remains `delivery_unknown`: refusing one request does not
reconcile any prior attempt. Cleanup keeps its V3 unavailable/rejected shape.
Neither a released slot nor an HTTP 503 proves that downstream work stopped
or authorizes a caller to send an ambiguous command again.

No service listens on a port or uses this crate in production. No existing
Node worker, Jobs API, database schema, workflow, or release setting changed.

## Changes

| Location | Purpose |
|---|---|
| `jobs/workflows/rust-gateway/src/http.rs` | Separate Tokio semaphores; verify overload, lane isolation, cancellation, and timeout using mock executors. |
| `jobs/workflows/rust-gateway/src/lib.rs` | Keep conservative route-specific unavailable envelopes. |
| `jobs/workflows/rust-gateway/Cargo.toml` | Enable sync in the existing pinned Tokio; no new locked package. |
| `jobs/workflows/rust-gateway/examples/parity-fixture.rs` | Supply explicit capacities to the same offline parity harness. |
| `PLAN-JOBS-RUST-SCALE-ROLLOUT.md` | Define independently deployable boundaries, load criteria, and safe retirement and rollback. |

## Verification

Use the canonical launcher with its private target/SQLite paths. Run locked
offline formatting, all-target tests, Clippy with warnings denied, and build the
fixture. Run the unchanged Node adapter comparison against both the published
baseline and the current Jobs handler. No Temporal, socket, or real effect
path should be used by these checks.

- Mac ARM64: launcher self-test passed. Before the final review-added test,
  15 Rust tests passed, strict all-target Clippy and the fixture build passed,
  and the unchanged comparator passed 23 published-baseline and 26 current
  Node cases. The first compilation attempt failed only because the new tests
  referenced a disabled optional poll macro; the standard-library replacement
  required no dependency changes. The final Rust files passed formatting.
- Dell Linux x86-64/WSL2: exact final Rust source projection
  `f99b1d614ef4970a14278f46e843a2324f3802a228651375c5ac1181665f2a00`,
  local run `3301`, passed all 16 tests, including the managed-v3 case, with
  zero failed, ignored, or filtered. The run used the existing compiler and
  checksum-verified public crate inputs, a non-root unit with no external
  network, and the canonical temporary test launcher. Unit, staged files and
  isolated target were observed closed. A prior combined Dell attempt refused
  its tool preflight before staging; it did not execute a test.
- Strict Clippy and Node comparisons were not rerun after the final test-only
  addition. No hosted workflow, production build, or deployment ran.

## Next gates

- Prove real, bounded listener settings, trusted request-target identity, and
  the same edge corpus at the socket boundary before mounting the adapter.
  Establish connection and transport limits separately from request slots.
- Current managed-v3 lookup-only reconciliation still rides the execution URL.
  Prove a versioned, lookup-only admission route and distinct downstream
  capacity before claiming v3 recovery traffic is decoupled under load.
- Add per-lane redacted metrics, then measure CPU, memory, queue age, case
  outcomes, failure costs, and downstream isolation under the phased load plan.
  Do not derive production defaults from single-process fixture limits.
- Keep the current Node executor and rollback artifact until Temporal replay,
  full runtime/CI, canary, and rollback prove parity. Discovery should start
  from the exact current Node category fixtures, not the older committed
  classifier or the server's simpler direct-import helper.
