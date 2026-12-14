---
name: header-cert-auth-base64-leaf-der-ownership
description: Single-leaf DER verification and identity extraction for Base64 and URL PEM inputs.
status: fixed
finding_id: ARCH-034
knowledge_type: regression-guards
---

# Header certificate format and leaf ownership

Base64 Header mode owns its decoded leaf DER through `verify_leaf_der` and
BoringSSL `X509::from_der`, then calls the canonical client certificate identity
extractor. ARCH-034 removed the former DER-to-PEM encoding, PEM text construction
and second leaf DER decode. This is structural evidence of removed work, without
measured allocation, memory, latency or throughput claims. The canonical
extractor's own SAN/OtherName DER work is separate.

The Base64 normalization input borrows the trimmed header when it contains no
ASCII whitespace. Otherwise it retains the existing character filter and owned
String. The byte scan detects exactly the ASCII characters removed by that
filter, preserving decoder input even for non-ASCII text. The no-whitespace path
avoids the temporary full-input copy; the whitespace path adds a scan through
the first whitespace. This is not a measured throughput improvement.

## Single leaf boundary (gw-plugin-02)

Both formats reach the same borrowed-DER validity, issuer-Name and direct
signature verification loop. Require one field value, one complete DER
certificate, and the same DER for BoringSSL identity extraction. Encoded
input is limited to 64 KiB and leaf DER to 16 KiB. URL input must decode
to one standard CERTIFICATE block. Reject multiple blocks, older labels,
mismatched envelopes and trailing DER. Base64 retains ASCII whitespace
normalization. These checks follow the [trusted peer decision](certificate-identity-header-projection.md).

Historically ARCH-034 retained first-eligible PEM selection and accepted
parser remainders. Verification skipped an older X509 CERTIFICATE label
while the identity constructor could select it. That historical acceptance
is superseded. The CA bundle can still contain multiple issuers.

## Verification evidence and limits

Production: `edgion-gateway/src/plugins/http/header_cert_auth/plugin.rs`.
Unit controls: `edgion-gateway/tests/unit/plugins/http/header_cert_auth/plugin_test.rs`.
Tests exercise real Header extraction and compare all canonical identity fields;
cover spaces/tabs representable in HTTP headers, invalid/strict Base64, empty and
malformed DER, no-CA ordering, rejected trailing DER, expired leaf, distinct issuer Names,
same-subject wrong-key rejection and later-valid CA success. URL controls use
certificates with different subjects/fingerprints for ordinary single-leaf success and
rejection of older-label, multiple-block and mismatched END inputs.

Execution results belong to the current implementation record; this page does
not substitute historical results for fresh verification. These controls do not
prove TLS deployment trust, full chain construction or measured performance.
Re-evaluate on constructor/parser dependency changes, URL identity-selection
changes, full-consumption policy changes, or changes to header-mode trust scope.
