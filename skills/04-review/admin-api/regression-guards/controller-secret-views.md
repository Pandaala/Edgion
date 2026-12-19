---
name: controller-secret-views
description: Review Controller HTTP Secret reads and redacted view write protection.
knowledge_type: regression-guards
---

# Controller Secret diagnostic views

## Conclusion and scope

Controller HTTP Secret reads preserve object identity and source resourceVersion
for diagnostics across filesystem, etcd and Kubernetes. A change in version alone
does not prove a credential rotation or successful data-plane reload.

## Rationale and evidence

The source handlers used generic JSON from source_query::document. Serde adapters
for resolved credentials cannot protect raw documents. AdminState in
`edgion-controller/src/api/types.rs` now projects Secret get, list and cache
responses through `api/secret_view.rs`. Only diagnostic fields and masked key maps
survive. Metadata lists also omit annotations and labels. This includes copies of
manifests in last-applied annotations. Original source and sync data stay intact.

The separate certificate routes classify named reads as get Secret and collections
as list Secret. Preserve these explicit rules before the diagnostics fallback.
The ready Controller projects observed TLS Secrets through certificate_page.
Test bare default namespace aliases, conflicting identities, paging bounds,
and the absence of PEM and unrelated Secret fields. The Gateway projects
compiled candidates independently. A retained identity must report its own version
and the latest fixed rejection category. Check the serving generation on both
sides of Controller reads. Validate the page role even on empty CLI results.
Gateway cert queries accept only an explicit token or EDGION_GATEWAY_ADMIN_TOKEN.

## Alternatives and limits

Blocking reads would remove useful version diagnostics. Validate, create and update reject
the redacted flag or literal mask values before persistence. The flag prevents
accidental replay even for empty Secrets. This is not write authorization.
See the separate [Kubernetes write delegation decision](../intentional-design/controller-secret-write-delegation.md).
See [watch grant warnings](../../security/regression-guards/rbac-lint-watch-dangerous-grant.md).

## Verification and re-evaluation

Review the following consumers together when changing the projection.

- The Kubernetes cleanup gate needs evidence lost when labels and values are
  hidden. The [test-mode projection](../../../01-architecture/01-controller/02-admin-api.md#secret-diagnostic-views)
  computes ownership and nonempty data before masking. Both staged cleanup and
  polling require that evidence along with identity, type and exact masked keys.
  Neither a name nor mask values alone qualify a retained Secret.
- [CLI diff](cli-controller-diagnostics.md) fails closed with exit 2 on a redacted
  Secret. Wide list output distinguishes hidden labels from an empty label set.
- Controller validation shares the original-document check with both writers,
  including empty views and stringData-only placeholders in YAML and JSON.

The follow-up runs passed 42 cache_residue tests, 12 CLI config_diff process
tests, 25 CLI output/get tests and 52 Controller validation, namespaced handler
and Secret projection tests.

Controller library tests filtered to namespaced handlers, cache redaction and
authorization lint passed (41 tests). The secret_views cases exercise two source
versions on filesystem storage, both list scopes, keys, malformed input, original
storage and rejected replays. No live Kubernetes or etcd verification. Recheck new
HTTP readers, metadata fields and alternate writers. Federation watch has its own
transport and is outside this projection.

## Resolution references

- ctrl-svc-01 (P2), HTTP read protection implemented. The linked decision covers write authority.
