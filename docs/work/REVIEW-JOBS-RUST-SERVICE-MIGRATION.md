# REVIEW: Bluey Jobs Rust gateway adapter

**Scope:** Standalone gateway policy, HTTP adapter, synthetic comparator, and migration plan.

**Date:** 2026-12-11

## Findings

An independent read-only review found no material issue in the HTTP adapter
or request policy. Exact route matching, auth precedence, readiness gating,
request limits, and v2/v3 error selection agree at the application boundary.
Reject ambiguous headers and invalid text before dispatch; these are explicit
strict differences from Node rather than claims of equivalent wire parsing.

## Verification and verdict

Formatting, Clippy with warnings denied, and 12 Rust tests passed. The actual
Node handler matched the Rust adapter on 26 current cases and 23 published-base
cases with mock executors. Accept the unmounted slice for a scoped feature
branch only. This is not approval to serve traffic or a claim of release readiness.

## Blocking prerequisites for a runtime cutover

A trusted listener must retain and bind the raw request target and prove
duplicate and normalized header handling and actual connection deadlines over
HTTP. Do not wire a parsed URI into the raw target field. Temporal round trips,
managed readiness, cleanup isolation, and rollback remain separate release gates.
