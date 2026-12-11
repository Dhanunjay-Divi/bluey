# REVIEW: Phase 678 — Rust Jobs gateway route capacity

> **Codex preflight:** Load `bluey-ops` and `bluey-jobs-ops` and verify current
> worktree and build evidence before continuing.

**Base:** `9a2a27f59` · **Reviewer:** independent `review_request_handoff`

## Findings

- Auth, route validation, and readiness are evaluated before admission. The
  permit covers body read and executor completion, and drops on cancellation.
- Command/reconciliation overload returns conservative HTTP 503
  `delivery_unknown`. The current API treats 5xx as unknown before schema
  parsing; the new adapter cannot terminalize a prior command using a shed
  request. Cleanup keeps its existing protocol-three unavailable response.
- P2 test request closed in source: the managed `reconcileOnly` request still
  uses `/workflow-commands`. The new regression holds the execution lane and
  checks that the managed request is shed without executing, while the separate
  reconciliation route still succeeds.

**Verdict: Accept the unmounted adapter for the feature branch.** The exact
code passed 16 tests on both Mac ARM64 and Dell Linux x86-64, strict Mac
Clippy, and 49 synthetic Node comparisons. This does not approve a listener,
Temporal registration, production traffic, or Node retirement. See
the [implementation verification](IMPL-PHASE-678-JOBS-RUST-GATEWAY-CAPACITY.md#verification)
for execution status, and the [rollout plan](PLAN-JOBS-RUST-SCALE-ROLLOUT.md) for
the remaining capacity and compatibility gates.
