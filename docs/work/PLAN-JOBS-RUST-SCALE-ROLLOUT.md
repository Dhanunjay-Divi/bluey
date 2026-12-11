# Bluey Jobs: Rust scale and rollout plan

## Repository decision

Keep the existing Bluey repository. Keep Jobs changes on Jobs feature branches
with independent build/test targets, dependency locks, and service images. The
API is already Rust. Keep its database schema, endpoints, and authorization
reusable rather than porting them again. React and Pinky are out of scope.
Create a common Jobs Rust workspace only when a second crate actually needs
shared code. Consider a new repository later only if access or release ownership
cannot be isolated in the current one.

## Service contracts and ownership

| Process | Owns | Does not own |
|---|---|---|
| Existing Rust API | Candidate identity/consent, policy, application intent, idempotency and authoritative receipts in PostgreSQL | Browser sessions or provider sockets |
| Rust gateway | Versioned command/receipt exchange, readiness and bounded admission | Candidate DB writes, employer delivery, or a retry decision |
| Discovery and verification | Bounded, freshness-stamped source observations and versioned normalized facts | Candidate policy or submit authority |
| Workflow worker | Scheduling, durable progress and reconciliation using versioned work envelopes | The product's identity, consent, and dedupe rules |
| Browser worker | Isolated, leased attempt and evidence for the owning run | Direct authoritative database writes or retrying an uncertain submit |

Build and deploy each process independently. Publish versioned contracts and
fixtures; prefer additive changes with old-reader/new-writer and
new-reader/old-writer compatibility tests. Keep workers on distinct identities
and queues with explicit secrets, time and concurrency limits. Do not share
mutable caches, browser profiles or credentials between candidate accounts.
Start with existing Postgres and workflow infrastructure; no service mesh,
new repository, or extra database is required to establish these boundaries.

## Scale boundaries to build into each phase

- Keep signup, profile, search, and receipt reads separate from queued work.
  A burst of discovery, tailoring, or browser work must not take the interactive
  API down. Limit DB pools per process so scaling replicas cannot exhaust Postgres.
- Ingest each permitted source once; reuse freshness-bound verification results
  across candidates and look up matches from indexed data. Never crawl the same
  employer separately for every candidate. Do not share candidate facts, résumé
  outputs, or credentials across accounts.
- Use PostgreSQL as the authority for application intent, deduplication, grants,
  leases, and receipts. Admit bounded per-account and per-source work; reserve
  spend before model/browser work. Use the existing workflow queue for scheduling
  and reconciliation. On uncertain submission, stop and reconcile without retry.
- Scale discovery, tailoring, and browsers independently. Route to deterministic
  supported ATS flows where certified, keep browsers isolated and time-limited,
  and use a model only where it improves quality or resolves a supported ambiguity.
  Have work wait or request review instead of silently filling an unknown answer.
- Expose queue age, execution time, result/unknown counts, saturation, and cost
  by phase and source without logging access tokens, résumés, or messages. Track
  cost per receipt-verified application with failed attempts and idle time included.

## First sizing scenario (assumptions, not capacity evidence)

10,000 accounts × 30% daily activity × 10 attempts per active account means
30,000 attempts/day. An 8× peak factor implies about 2.8 attempts/second at peak.
At 20% browser fallback and 60 seconds mean browser duration, that peak needs
about 34 occupied browser slots, or 48 provisioned slots at 70% utilization.
The same assumptions yield about 12 provisioned slots at 5% browser fallback
and 120 at 50%. These are concurrency estimates, not machine counts, a capacity
promise, or a provisioning request. Measure actual browser seconds, fallback
rate, memory per slot, receipt yield, and paid inference per attempt before sizing.

## Test and release ladder (repeat per service)

| Gate | Evidence to advance | If it fails |
|---|---|---|
| Local parity | Unit tests and the same recorded/synthetic cases through old and new. Negative cases cover missing consent, duplicates, invalid input, timeouts, and uncertain outcomes where relevant. | Keep current service; fix the smallest proven difference and rerun on the exact patch. |
| Isolated integrated load | Authenticated synthetic cohorts at 100, 1,000, then 10,000 account shapes; peak and overload scenarios; measure p50/p95/p99, queue age, DB pools, worker saturation, cost, failures, and teardown. Pass the capacity and isolation rules below. | Shed work safely, keep interactive reads up, and bound backlog. Do not advance on latency alone if receipts or safety checks fail. |
| Staging shadow | Same approved inputs, distinct queue/worker identity, outputs compared. Shadow workers have no authority to apply, send mail, or write production state. Rehearse draining and restoring the prior image. | Stop shadow or hold the rollout; no switch of write authority. |
| Limited canary | Approved cohort and action caps, exact artifact, reversible routing, alerts, and verified recovery. Confirm only one executor can claim each mutation, including across restarts or rollout overlap. | Stop new claims; reconcile unknown/in-flight work; return routing to the previous compatible image. |
| Expand and retire | Grow exposure in bounded steps after checks pass. Retain old service, schema compatibility, and rollback artifact for a defined observation window. Retire Node per service only after successful rollback rehearsal, no remaining callers or work tied to the old service, and stable cost, latency, and receipt rates. | Retain the prior service and identify the missing evidence. No calendar-only migration. |

### Capacity and recovery criteria

- Initial healthy-load targets: authenticated reads p95 below 300 ms and durable
  acknowledgment p95 below 500 ms. Measure background completion separately.
  Set the queue-age cap and per-lane worker and connection budgets before each
  load run. Overload must refuse new work within those caps without blocking
  health or reserved recovery traffic. Total pool limits at maximum replicas
  must fit within the configured PostgreSQL budget after the operator reserve.
- Include hot and idle accounts in the 10k shape. Exercise source and tenant
  quotas, measure queue age per cohort, and require zero cross-account reads,
  writes, or receipt associations. A low aggregate p95 cannot hide a starved
  cohort, an excessive queue, or dropped work.
- Rehearse rollback with active, queued, and response-lost synthetic commands.
  Stop new claims, drain or durably classify each lease, then restore the prior
  compatible image. Require zero duplicate dispatches, zero lost queued work,
  and no orphaned unknown outcomes: unresolved effects stay held in the
  reconciler with exact ownership, not released for retry.

The Rust adapter now bounds the existing wire routes separately; see
[Phase 678](IMPL-PHASE-678-JOBS-RUST-GATEWAY-CAPACITY.md). This is per-instance
protection, not tenant fairness or global throttling. Managed v3 lookup-only
reconciliation still uses the shared execution URL in the current Rust API;
separating that path with a compatible versioned contract and reserved
downstream budgets is a prerequisite to claiming live recovery isolation.

The current Rust gateway adapter passed [local parity](IMPL-JOBS-RUST-SERVICE-MIGRATION.md#verification)
only. Its next gate is an
isolated real listener that preserves raw targets and proves connection and
request bounds, then load and Temporal/runtime qualification. The first
discovery change can start in parallel as a pure category-normalization port.
No stage in this plan authorizes production promotion or paid provisioning.
