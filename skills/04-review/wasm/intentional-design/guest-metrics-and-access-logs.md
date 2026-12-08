---
name: guest-metrics-and-access-logs
description: Review Wasm guest metric imports, log-level lookup, and access-log aggregation.
knowledge_type: intentional-design
---

# Guest metrics and access logs

For gw-ext-07 the project chose access-log aggregation for plugin outcomes.
The four standard metric imports retain their exact signatures so SDK modules
can declare them. The analyzer warns and the Gateway traps on invocation.
This saves the cost of per-runtime metric storage and keeps guest-defined names
out of the Gateway metrics inventory. The accepted compatibility cost includes
failed VM initialization or an interrupted request even for purely diagnostic
increments. Returning success with a fabricated value would mislead guests.
Revisit this decision when a required third-party plugin uses these imports.

The independent log-level query in the same finding is implemented.
`host::FUNCTIONS` and `add_to_linker` expose the four-byte Proxy-Wasm Trace
value because writable hooks accept all severities. The query also works in
read-only hooks. The host ABI test exercises valid, missing and out-of-range
output memory. Revisit Trace if severity filtering changes.

Aggregate local-response status from the canonical plugin access log.
Operator-configured response-header projection can additionally surface an
explicitly public rule identifier. Raw guest message text stays private.
See the [Wasm guide](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/wasm.md)
and the [request-path logging guard](../../observability/regression-guards/wasm-request-path-tracing-removed.md).
