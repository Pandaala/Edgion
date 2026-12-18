# Migrate response plugin keys

Before upgrading, change these three direct fields under `EdgionPlugins.spec` in each manifest. Keep the entries and their order intact. Leave `requestPlugins`, `waf`, `accessLogExtern`, nested configuration and scripts unchanged.

| Previous key | New key |
|---|---|
| `upstreamResponseFilterPlugins` | `responseHeaderPlugins` |
| `upstreamResponseBodyFilterPlugins` | `responseBodyPlugins` |
| `upstreamResponsePlugins` | `asyncResponsePlugins` |

**Old names have no aliases.** The Admin API can warn and then drop unknown fields when saving. Kubernetes can prune them before the Controller sees them. A successful write or `Accepted=True` alone cannot confirm that the plugins are active.

## Prepare and switch

1. Before replacing the CRD, export the original manifests and live objects to protected storage. Include filesystem or etcd sources where applicable. Keep configuration payloads out of logs.
2. Convert a copy offline. If both names for a field exist, resolve the conflict manually before applying. Check for leftover old keys. Reverse the three renames on a scratch copy and compare each array's length, order and complete entries with the original.
3. Prefer an isolated deployment with matching CRDs, Controller, Gateway and CLI. Avoid mixed-version rolling updates. For an in-place upgrade, drain traffic, pause reconcilers and writers, repeat the export and conversion against the frozen state, and stop old readers. Install the matching schema and components and apply the converted manifests.
4. Before resuming traffic and writers, read back the persisted objects and the Gateway's effective configuration. Compare all three arrays and test an uncached upstream response for the expected header changes, script effects and bandwidth limits where configured. See [Plugin composition and execution order](../user-guide/http-route/filters/plugin-composition.md).

## Roll back

Keep traffic and writers paused. Stop the new readers, restore the previous schema and matching components, and reapply the saved original manifests. Repeat the readback and response checks before resuming. Reading through the replacement CRD may no longer recover the old fields.
