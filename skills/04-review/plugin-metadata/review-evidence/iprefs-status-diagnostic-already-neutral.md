---
name: iprefs-status-diagnostic-already-neutral
description: Use when reviewing claims that non-RequestAccessPolicy Condition ipRefs failures expose RequestAccessPolicy-specific ResolvedRefs messages. Runtime list availability and authored reference errors have distinct owners.
knowledge_type: review-evidence
---

# Non-RAP `ipRefs` status diagnostics are already neutral — FALSE POSITIVE (cl-06)

## Current contract

Plugin `ResolvedRefs` reports authored IP reference errors. A valid slot may
refer to a missing, disabled, wrong-type or currently inaccessible IpList.
The Gateway evaluates that dependency against the snapshot for the decision.
ReferenceGrant events refresh the owner's read scope. List-only changes publish
the target and leave the ordinary plugin queue alone. RAP skips unavailable
optional IP inputs and keeps URL import and WAF diagnostics at their existing
owners. Invalid CIDRs are reported on the source IpList.

The 2026-08-24 cl-06 review found that RAP-specific warning text did not leak
into ordinary condition status. Its historical evidence used separate Controller
target lookup and status passes. The live-reference migration retired both.
The deployment-owned GatewayClass still reports global RealIp trust availability.
