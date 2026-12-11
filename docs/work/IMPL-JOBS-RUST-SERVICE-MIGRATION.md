# IMPL: Bluey Jobs backend service migration to Rust

## Scope

Convert the remaining Bluey Jobs backend processes to Rust. The Jobs API is
already Rust (`server/Dockerfile.jobs`), including the Jobs router and database
interface. Keep PostgreSQL, external contracts, and existing candidate data
in place. The React portal is a static browser client; the Pinky product and
desktop overlay are outside this migration.

This phase adds an unmounted Rust workflow gateway adapter and a synthetic
comparison with the current TypeScript handler. No existing service,
feature flag, release image, workflow, or release candidate uses it.

Track the migration in [Bluey Jobs Asana](https://app.asana.com/1/1205769749443087/project/1219992838857989/task/1221432782908900).
See the [scale and rollout plan](PLAN-JOBS-RUST-SCALE-ROLLOUT.md) for sizing,
segmented load gates, staged promotion, and Node retirement criteria.

## Service sequence and acceptance gates

| Order | Process | Acceptance before replacing the current process |
|---|---|---|
| 1 | Workflow gateway | First port the request policy, then mount it in an isolated Rust HTTP adapter against injected mock executors. Compare exact status, headers, response bodies, authentication, raw targets, normalization, timeouts, and streaming limits. Then test real Temporal execution, cleanup isolation, and managed readiness in staging. |
| 2 | Discovery, global discovery, original-source verifier | Run Rust against the same approved non-production sources and fixtures. Require equivalent normalization, canonical IDs, source trust, budgets, deduplication, and failure handling before moving a queue. |
| 3 | Temporal worker | Prove replay and data/failure converter parity with authorized histories. Use a separate task queue or supported worker versioning for a canary. Do not dual-execute effectful work or strand queued and in-flight actions on rollback. |
| 4 | Browser runner | Move lifecycle, leases, custody, reconciliation, and metering to Rust. Keep the browser isolated. Retire the Node browser adapter only after Rust browser control proves equivalent sandboxing, form readback, no-double-submit behavior, and recovery from an unknown result in synthetic ATS fixtures. |

Keep the prior image and compatible state during each staged cutover. Disable
new effectful claims and drain or reconcile outstanding leases before rollback.
Measure p50/p95 latency, peak memory, compute time, and all-in unit cost per
completed action (including failed attempts and model/browser time). A language
change alone does not establish lower latency or cost.

## Workflow gateway

- `jobs/workflows/rust-gateway/` contains the independent crate and its tests.
- `classify` takes a verified auth decision and actual executor registrations.
  It handles exact route selection and matches the current error precedence.
- `Route` selects the streaming byte cap and the v2/v3 error shape. Executor
  exceptions on command paths preserve `delivery_unknown`, not a retry signal.
- The Rust HTTP adapter validates bearer tokens, bounds body bytes and read time,
  decodes JSON, emits the existing application response headers, and accepts only
  injected executors. It does not bind a socket, own managed-runtime heartbeats,
  load secrets, or call Temporal.
- It requires the original request target from a trusted transport. The pinned
  HTTP URI parser can discard a fragment before application routing. Do not
  pass a normalized `Uri` or an untrusted header as that target. Qualification
  of the actual HTTP parser, header and connection deadlines, and outer limits
  is a required precondition to a listener, not covered by the adapter tests.
- Intentional stricter edges: repeated Authorization or Content-Type headers,
  invalid UTF-8, unsupported JSON (including unpaired surrogate escapes), and a
  body that does not finish within 20 seconds fail closed without dispatch.
  Audit real caller compatibility before using the adapter for traffic.

## Verification

Use the canonical isolated test launcher for locked offline Cargo checks and the
synthetic parity fixture. The comparison evaluates the actual TypeScript
handler with injected mock executors, not a hand-copied implementation. The
Rust side receives the same request data and a streamed synthetic body. These
checks compare application status, headers, and parsed responses; they do not
exercise a socket, Temporal, the product browser, or release runtime. Keep the
current Node service until those separate gates pass.

Observed on Mac ARM64 with Rust 1.95 and Node 24.1.0, network denied:

- Formatting, all-target Clippy with warnings denied, and 12 Rust tests passed.
- 26 comparisons passed against the current working Node handler, including its
  cleanup-only mode (`gateway.ts` blob `d588f2d917311d50bf3614b60a8e125ba01650f5`).
- 23 comparisons passed against the older Node handler on published base
  `ceecdeb20fd9267e3baabf4dcd7137894bc7d466`. That handler does not support
  absent command executors, so those three cases are excluded only for that base.
- All 34 registry package versions and checksums matched the working Jobs
  server lock and the locally cached archives. No dependencies were downloaded.

To reproduce, build `--example parity-fixture` with the crate's locked manifest
under the test launcher. Run `node --experimental-vm-modules
jobs/workflows/rust-gateway/tests/node-parity.mjs
"$CARGO_TARGET_DIR/debug/examples/parity-fixture"` in the same run root. An
optional second argument selects another `gateway.ts` alongside its two
gateway service source files.

The next discovery slice is offline category normalization against the existing
mixed/negated C2C and employment fixtures. Do not wire it into discovery or
change the original-source verifier until its output matches those fixtures.
