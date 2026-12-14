---
name: certificate-secret-ownership
description: Review EdgionAcme certificate destinations, creation races and renewal conflicts.
knowledge_type: regression-guards
---

# ACME certificate Secret ownership

## Conclusion and scope

Fixed res3-01. The [ACME service](../../../01-architecture/01-controller/08-acme-service.md)
publishes the certificate only in the issuer namespace. A missing source namespace
defaults to `default`. The operator selects only `storage.secretName`. Automatic
EdgionTls references that same target. Account and EAB references are independent.

## Rationale and evidence

Previously a configurable namespace and unconditional forced apply allowed the
Controller to replace another tenant's certificate. Target identity and version
checks alone could not prove the issuer owned that Secret.

- `AcmeOutputRefs::certificate` takes the namespace from the actual EdgionAcme.
- `create_or_update_cert_secret` uses POST after absence. A concurrent creation
  causes publication to retry from a fresh read without repeating CA issuance.
- Renewal checks API identity, TLS type, ACME management and issuer name labels,
  and the exact issuer UID in `edgion.io/acme-resource-uid`. Forced SSA carries
  the target Secret UID and resourceVersion. Missing ownership or version
  evidence blocks mutation. A conflict reports Failed with CertificateSecretConflict
  and stops the current attempt before EdgionTls or Ready publication.
- `finish_issued_attempt` retains the private key only while publication can
  still use it. Drop it before retrying conflict status or clearing the scheduler
  checkpoint. Warn once per attempt on conflict status failure without logging
  the API message or body. A retry must only persist Failed.
- A previous Ready phase can survive a destination rename outside the renewal
  window. Verify the new status.secretName and actual Secret before switching.

## Limits and verification

The annotation preserves the certificate on issuer deletion. A new issuer with
the same name has a different UID. Manual and unmarked Secrets require another
destination. Protect Secret mutation with RBAC since a Secret writer can alter
metadata. Re-evaluate if adoption, cross-namespace publication, owner references,
or scheduler retry semantics change. Keep the [attempt fences](acme-scheduler-fencing-recovery.md).

Passed `cargo test -p edgion-resources --lib acme_fields`, the CRD coverage
script and `cargo test -p edgion-controller --lib acme`. The in-memory Kubernetes
transport covers versioned renewal and between-write authority checks.
`certificate_create_race_rechecks_ownership_then_retries_only_failed_status`
starts with one issued certificate. It checks GET 404, POST 409, a fresh GET
with a different issuer UID, then two Failed status writes (503 followed by
success) and no other output. It does not exercise a live CA or API server.
