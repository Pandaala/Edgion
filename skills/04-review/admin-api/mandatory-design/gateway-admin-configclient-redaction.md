---
knowledge_type: mandatory-design
---

# Gateway admin `/configclient` secret redaction

**Decision:** The gateway admin API `/configclient/{kind}` endpoints stay always-mounted
(loopback by default), but every resolved/inline secret they serialize is mandatorily
redacted to `"[redacted]"`.

`edgion-resources/src/redact.rs` provides the thread-local `AdminRedactGuard` and
the `redact_opt` and `redact_required` serde adapters. Both binaries hold the guard
during synchronous admin serialization. Gateway `/configclient` uses
`list_client_resources` in `edgion-gateway/src/api/mod.rs`. Controller `/configserver`
uses `AdminState::cache_list_resources` in `edgion-controller/src/api/types.rs`.
Both paths reuse the guarded list for named reads.

Controller admin reads use the uncached `ConfigSyncServer::list`. Normal conf_sync
serialization runs outside the guard and carries real values. If a guard is active,
`list_sync_cached` bypasses the transport cache so admin reads cannot return cached
credentials or replace the transport payload with masked values.

**Why independent from access-log masking:** access-log masking (`edgion-resources/src/sensitive.rs`,
`SENSITIVE_MODE`) is operator-configurable (Off/Replace/Wrap). Admin redaction is a
mandatory security invariant with no config knob; reusing `SENSITIVE_MODE` would let an
operator disable security redaction by turning off log masking. They share the serde-adapter
idiom but use separate ambient state.

**Plan B (keep `/configclient` mounted):** gating `/configclient` behind integration-testing
mode would 404 the shipped `edgion-cli get <kind> --target client` debug path. Since redaction
makes the endpoint leak-free, it stays mounted; only the test-only `/api/v1/server-info` moved
into the testing-gated router.

**Invariants (silent-failure guardrails):** keep the `/configclient` serialization path
single-threaded (the guard is a thread-local — no rayon/spawn_blocking), and never add an
overriding `impl Serialize` / `#[serde(into)]` on a type above a secret field.

Current authority: `AGENTS.md` (CRD schema and resolved-secret transport invariant),
`skills/00-design-rules.md` (sensitive-data rule A), and the
`list_client_resources` implementation and regression test in
`edgion-gateway/src/api/mod.rs`. D0004 removed a reference to a deleted
historical design file; it did not change this redaction requirement.
Sibling note: `gateway-admin-loopback-default.md`.
