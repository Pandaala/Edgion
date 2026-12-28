---
name: renewal-scheduling-scope
description: Distinguish local EdgionAcme renewal from CA-directed renewal by external issuers.
knowledge_type: intentional-design
---

# Certificate renewal scheduling scope

## Conclusion and scope

The built-in HTTP-01 service schedules renewal locally. The project accepted
the absence of [ACME Renewal Information (ARI)](https://www.rfc-editor.org/rfc/rfc9773.html)
for Controller-issued certificates. For CA-directed renewal, use an external
issuer with ARI enabled and reference its TLS Secret through Gateway or
EdgionTls. The [operator guide](../../../../docs/en/ops-guide/gateway/tls/acme.md)
describes this path. No EdgionAcme resource manages that Secret.

## Rationale and evidence

In `edgion-controller/src/services/acme/service.rs`, `publish_certificate` and
`check_resource` use `renewal_time` with the leaf validity, publication time
and optional `spec.renewal.renewBefore` minimum. `spec.renewal.checkInterval`
controls local checks. The Controller does not poll `renewalInfo`.
`AcmeClient::prepare_http01_order` creates a DNS identifier order without
`replaces`. For external certificates, `SecretHandler` requeues dependent
resources on Secret updates so Edgion can reload the certificate.

## Alternatives and limits

Keeping the local schedule avoids extra CA polling and the need to recover
per-certificate windows and retry hints across leader changes. A CA may
request replacement before the local deadline. Built-in issuance can miss
that window and clients that enforce revocation may reject the old certificate.
External renewal depends on the issuer's capabilities and configuration.

## Verification and re-evaluation

Source inspection confirmed both local scheduling paths and the order payload.
No live CA or cluster test was run for this decision. Revisit if a supported CA
requires ARI or deployments need automatic early replacement without an external
issuer. Preserve the [scheduler recovery guarantees](../regression-guards/acme-scheduler-fencing-recovery.md)
and bind any future window to the [owned leaf](../regression-guards/certificate-secret-ownership.md).

## Resolution references

- `ctrl-svc-04` ARI follow-up (`acme-renewal-information`), 2026-12-28.
  The user declined the enhancement after reviewing the tradeoff. The original
  short-lifetime renewal fix remains in effect.
