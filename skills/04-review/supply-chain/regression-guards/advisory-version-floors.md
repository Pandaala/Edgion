---
name: advisory-version-floors
description: Review dependency downgrades, Wasmtime release branches and decoder limits against the resolved workspace graph.
knowledge_type: regression-guards
---

# Advisory version floors for shared and Gateway dependencies

## Conclusion and scope

Check both the workspace requirements and every locked copy when changing these
dependencies. The floors below describe the selected release lines. Consult
[RustSec](https://rustsec.org/advisories/) for the fixed ranges on other lines.
The December 2026 review covered 32 vulnerability records discovered while
rechecking the October supply-chain task. These are separate from its YAML
maintenance warning.

| Dependency | Previous lock | Selected floor | RustSec records |
|---|---|---|---|
| wasmtime | 49.0.5 | 50.0.5 | RUSTSEC-2026-0566, RUSTSEC-2026-0567, RUSTSEC-2026-0568, RUSTSEC-2026-0569, RUSTSEC-2026-0570, RUSTSEC-2026-0571, RUSTSEC-2026-0572, RUSTSEC-2026-0573, RUSTSEC-2026-0633, RUSTSEC-2026-0634, RUSTSEC-2026-0635, RUSTSEC-2026-0636, RUSTSEC-2026-0637, RUSTSEC-2026-0638, RUSTSEC-2026-0639, RUSTSEC-2026-0640, RUSTSEC-2026-0641, RUSTSEC-2026-0642, RUSTSEC-2026-0643, RUSTSEC-2026-0646, RUSTSEC-2026-0647, RUSTSEC-2026-0648, RUSTSEC-2026-0691, RUSTSEC-2026-0692, RUSTSEC-2026-0693 |
| maxminddb | 0.30.3 | 0.31.0 | RUSTSEC-2026-0712 |
| serde_json | 1.0.154 | 1.0.157 | RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659 |
| url | 2.5.8 | 2.5.9 | RUSTSEC-2026-0592 |
| cookie | 0.18.2 | 0.18.3 | RUSTSEC-2026-0594 |
| kube-client via kube | 4.2.0 | 4.2.1 | RUSTSEC-2026-0600 |

## Rationale and evidence

- Wasmtime 49.x lacks fixes for the complete set, including
  [RUSTSEC-2026-0693](https://rustsec.org/advisories/RUSTSEC-2026-0693.html).
  The Gateway uses Cranelift and synchronous core module callbacks. Keep
  `vm_manager.rs` epoch deadlines, pooling, pre-instantiation limits and
  `HostState` growth accounting under test when changing engine versions.
  The separate `edgion-wasm` analyzer retains its own wasmparser version.
- `GeoIpProvider::lookup_loaded` decodes the City schema even for country
  lookups. The reader bounds expansion and rejects more than 32 subdivisions.
  Decoder errors follow `GeoLookup::Failed` and the existing rule policy.
  The City schema boundary test uses JSON. Binary fixture readback separately
  checks normal MMDB records.
- OpenAI request metadata borrows JSON `RawValue` fields. OCI remote target
  checks compare URL origins. Keep both parsers on patched versions.
  The CSRF plugin uses `CookieBuilder` without private jars and the Kubernetes
  client uses rustls without OpenSSL. Package matches alone do not establish
  reachability of every advisory through an Edgion request.

## YAML dependency and decoding checks

For `resolve-october-2026-supply-chain-advisories`, check the complete reverse
tree for [RUSTSEC-2024-0449](https://rustsec.org/advisories/RUSTSEC-2024-0449.html).
Kube 4.2.1 already used serde-saphyr 0.0.29. The coordinated move to Kube 5.3
and k8s-openapi 0.29 retains the v1_34 target and resolves serde-saphyr 2.2
with Edgion. No Kube major upgrade was required to remove unsafe-libyaml.
Check kubeconfig context selection, trust roots, retry settings and redaction
of YAML errors, including their source chains. Kube emits a trace of parse
errors before in-cluster fallback. Keep TRACE from `kube_client::config` out
of the system log even if inference ultimately succeeds.

The shared Edgion decoder preserves literal merge keys, strict boolean and
numeric fields, and recursive string-key checks for resource documents.
Compare shipped configuration and multi-document manifests after parser
upgrades. Check the CLI diff and Controller on distinct numeric-looking keys
and reject duplicate projected keys. The December 29 comparison of 3,781
repository YAML files found matching generic values and successful round trips.
This does not establish equivalence for arbitrary inputs or typed loaders.

At fork revision `9eb88ed1`, `pingora-core` still pulls in `serde_yaml` and
`unsafe-libyaml`. The published fork revision `9fb6ca2d` uses serde-saphyr
2.2 in `pingora-core`. When Edgion adopts that change, recheck the canonical
Git lock and rerun raw audit, strict audit and deny. A passing standalone
fork test cannot close the consumer advisory.

## Verification and re-evaluation

On 2026-12-28, `cargo audit --json` against RustSec database `a2b2d223`
went from 32 vulnerabilities to zero. The nine pre-existing warnings still
failed strict audit. `cargo deny check` retained two maintenance errors and
four yanked versions. No ignore changed. Recheck both tools after dependency,
feature or advisory changes, including when changing Wasmtime release lines.
