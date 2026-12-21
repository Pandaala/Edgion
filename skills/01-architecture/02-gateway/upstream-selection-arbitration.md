---
name: upstream-selection-arbitration
description: Ordered HTTP jump selection, priority, and deferred Host and dye effects.
---

# Ordered upstream selection

This is the specification for gw-plugin-06. A late setter check alone lets
a losing DirectEndpoint reject a missing key before learning that Canary
already selected a backend. Keep the five independent resolvers and their
distinct policies. Canary remains a full profile switch. Use backendRef
weights for percentage-based distribution.

## Configuration and execution

Use an optional `config.upstreamPriority` (unsigned 16-bit integer). Omission
means 100 for RegionRoute and 0 for Canary, DynamicInternalUpstream,
DynamicExternalUpstream and DirectEndpoint. Explicit zero always means zero.
Preserve these defaults through validation, conf_sync and hot reload.

Do not sort entries. Preserve entry policy, request dye anti-spoof stripping,
condition errors and protocol gates. Before ordinary selection logic, skip
an equal or lower priority contender. Skip avoids key extraction, regex,
target validation, failure policy and new dye. Log it in the existing access
log PluginLog. A higher priority permits an attempt. Only successful publication
replaces the current choice. Fallback or no match leaves the winner in place.
Reject terminates the request. Do not log target data to describe arbitration.

RegionRoute always evaluates eligible rules including failover, hash write-back
and configuration failure policy. Local pass-through records independent region
success, never clears or locks a target. Only remote forwarding competes, after
resolving the region. A default remote selection beats an earlier default Canary.
With an explicit regional zero the earlier Canary wins. An earlier priority 101
keeps its target even when the regional rules match a remote destination.

Carry `config.maxHops` with the remote RegionRoute candidate. Consume the
reserved `X-Edgion-Region-Hop` once before request plugins. Only the final
regional winner can exhaust the limit (default 1). Reject before committing
success effects, binding the cache or dialing. Zero disables this check at
the current gateway. Publish one incremented count on each upstream attempt
from the same entry snapshot, saturating at 255. Other winners and ordinary
local backends receive no marker. See the
[forwarding guard](../../04-review/routing/regression-guards/region-route-forwarding-limit.md).

Use the same comparison at publication as at eligibility. A strict GraphQL
selection bypasses ordinary priority shortcuts so real conflicts in either
order retain their fatal behavior. Reuse the request's selected target on retry.

## Effects

Render selection success dye under the producing entry's plan and conditions.
Store only the current choice's request and response writes. Replacement drops
both even when the winner has no dye. Intermediate plugins cannot read these
pending values. Nonselection dye, including local region success, Fallback
and Reject, retains normal timing. Preserve the once-per-name anti-spoof strip.

Attach dynamic external overrideHost to its choice. Never leak it into a later
choice. Later explicit Host edits take precedence. Keep Host and URI authority
coherent. After all route request plugins and terminal guards, before cache
binding, commit the final request effects once and enqueue response dye through
the existing response mutation path. An earlier local termination never commits
selection success. An upstream failure after commit retains selection evidence.
Do not add a second response pipeline or an allocation to ordinary HTTP requests.

The boxed `UpstreamSelection` owns the target, priority, optional Host and
pending writes. Reuse the allocation on replacement. A later explicit edit
of a request header supersedes pending dye of the same name, including
credential deferral. Match names case-insensitively. Remember the response
queue position at selection and place the winning Set operations there at
commit. Later Append, Set and Remove retain their normal order. Preserve deferred
credentials and other header writes on unrelated fields. Check sealed RPC
headers before emitting either direction. GRPCRoute and typed AI dispatch
do not consume ordinary HTTP jumps and must not publish their effects.

## Regression coverage

Test defaults and boundaries, ties, global competition, fallback versus rejection,
local and remote region behavior, strict conflicts, and replacement with and
without dye. Check request and response headers, client spoofing, Host rewrites,
early replies and skip evidence. Exercise actual plugin chains including
ExtensionRef and configuration changes on the shared integration topology.
See [entry dye](entry-level-dye.md) for policy and rendering rules.
