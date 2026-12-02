---
name: cipher-fail-closed
description: Effective downstream cipher policy rejects in the early select callback; historical cert-callback ordering evidence remains documented.
knowledge_type: regression-guards
---

# tls-F002 — cipher config failure is now fail-closed (no silent default-suite fallback)

**Status:** ✅ fixed · 2026-05-27 (re-fixed by reordering, same date)
**Severity:** High (BadLogic) — silent bypass of an operator-set security boundary

## Current boundary

**new-01 (EGC cipher update).** The Controller checks transport-safe syntax.
The Gateway tests each explicit EGC cipher expression on a scratch BoringSSL
context before publishing it. The context and connection strict setters use
the same backend parser. A failed update logs a configuration error and keeps
only the previous effective cipher setting, including inheritance or explicit
backend defaults. Minimum version, curves and other fields advance normally.
Full snapshots and incremental updates can use the predecessor at the same key
and UID (including UID-less resources). Explicit adds, delivered removal, a different
UID and process startup begin without cipher history. The compressed Watch path
dispatches delete followed by update as an add. A full relist without a delivered
removal cannot distinguish a UID-less recreation from an update at the same key.
A bad first setting seals
rejection for identities that inherit it. A later valid update replaces it.
Local EdgionTls cipher expressions retain their existing strict handshake check.

The EGC publication tests cover predecessor identity, repeated rejection and
the absent/empty distinction. In the new-01 verification run, the
`DownstreamEcdhCurves` dynamic scenario failed at the invalid update on the
previous Gateway binary and passed on the fixed binary. After the invalid update,
both identities negotiated the previous TLS 1.2 suite. The lower minimum enabled
TLS 1.2 for the native identity. A valid correction changed the native suite, and the
established connection continued serving. Revisit the publication check if
the two BoringSSL setters acquire different semantics.

Cipher policy is now resolved and applied once in `select_certificate_callback`,
after selecting the serving identity and before protocol negotiation. EGC defaults
and EdgionTls overrides share `CipherPolicy` preparation and the strict backend setter.
A rejected effective policy logs once and returns `SelectCertError::ERROR`, so no
certificate callback or fallback identity can serve the connection. Empty lists
explicitly choose backend defaults; absence inherits. Invalid inherited cipher
configuration can be masked by a valid local override, because only effective
policy is applied. Curves remain independent and cannot be overridden locally.

The following describes the historical cert-callback correction. Its security
invariant remains current; its former setter location is superseded by the early
policy owner. The in-memory selected-policy matrix covers native/Edgion/overlay,
actual negotiation, invalid effective/masked policy and exactly-once auditing.

## Why the first fix attempt was insufficient

The original "fix" kept the cipher branch in its historical position after
`ssl_use_certificate` / `ssl_use_private_key`, and relied on the same
`err_log + return` pattern the cert/key branches use. That pattern only fails-closed when
cert/key are not yet bound: by the time the cipher branch ran, BoringSSL already had a
valid cert and key on the SSL, so returning from cert_cb (with `err_log` set) only skipped
`finalize_ssl_ctx` — it did not prevent BoringSSL from completing the handshake on its
inherited default suite. The `EdgionTls_cipher::cipher_bad_name_failclosed` integration
test caught exactly this: handshake completed with `Cipher=ECDHE-RSA-CHACHA20-POLY1305`
even though `ssl.log` recorded `err_log="cipher config: rejected ciphers: …"`.

The reorder above is what actually closes the gap — pingora's
`TlsAccept::certificate_callback` is a `()`-returning async fn and always reports success
to BoringSSL, so the only fail-close lever from inside cert_cb is "do not bind a cert/key".

## What was wrong (before the fix)

The cipher branch was the only TLS-config branch in `apply_edgion_tls_cert` that did not
fail-closed:

```rust
if let Some(ref ciphers) = edgion_tls.spec.ciphers {
    if let Err(_e) = self.configure_ciphers(ssl, ciphers) {
        let _ = ssl_ctx.meta.log
            .get_or_insert_with(LogBuffer::new)
            .push_err("cipher config fail");
    }
}
```

Three things compounded into a silent security regression:

1. The `Err(_e)` was discarded — `configure_ciphers` had carried
   `format!("rejected ciphers: {cipher_list}")` for diagnostics; it never reached anything
   that gets persisted.
2. The fallback wrote to the per-connection `meta.log` buffer, not `err_log`. Only
   `err_log` is checked by `certificate_callback` to decide fail-closed, so the function
   fell through to `finalize_ssl_ctx` and the handshake completed normally.
3. BoringSSL `SSL_set_strict_cipher_list` is designed to **reject** unrecognized cipher
   strings rather than apply them, and on rejection it leaves the SSL on its inherited
   default cipher list (the SSL_CTX default = BoringSSL's full default suite). Operators
   who set `spec.ciphers` precisely to enforce a restrictive policy (FIPS-only, exclude
   weak/legacy) had that restriction silently dropped on any cipher-name typo, OpenSSL-only
   alias, or BoringSSL version-bump rename — and the listener accepted connections
   negotiating from the unrestricted default suite. The only signal was a per-connection
   "cipher config fail" note in `ssl.log` with no actual reason attached.

No earlier gate caught this: the controller `validate()` for `EdgionTls`
(`edgion-controller/src/conf_mgr/.../handlers/edgion_tls.rs`) checks only `parent_refs` and
cert/key matching — it does no cipher-name validation, and the CRD field is a free-form
`Option<Vec<String>>`.

## Why the fix is correct

Cipher configuration is a security-boundary control on par with cert/key/mTLS. The
sibling branches that fail-closed correctly do so by happening before any usable SSL
state is bound — `cert_pem` / `bad cert` / `set cert` all return before
`ssl_use_certificate` succeeds, and `key_pem` / `bad key` / `set key` leave the SSL
without a matching key (BoringSSL rejects). Aligning cipher with this invariant — by
moving it to the first non-trivial step of the function — restores the rule that every
TLS-config failure in the per-connection cert callback aborts the handshake with an
audited reason, and matches the secure default for operator-enforced policy controls.

The function-level doc comment on `apply_edgion_tls_cert` now states this ordering rule
explicitly: every SSL-level setup without a cert/key dependency must precede cert/key
binding. `configure_ciphers` qualifies (pure `SSL_set_strict_cipher_list`); future
security-boundary branches added to this function MUST be placed before cert/key as well.

If a future "graceful degrade on cipher mismatch" mode is wanted it must be an explicit
opt-in (e.g. an `EdgionTls.spec.cipherPolicy: strict | bestEffort` field), not the default.
Until then, treat the strict semantics as load-bearing.

The same ordering rule has since been applied to the mTLS verify-setup
branches in `apply_edgion_tls_cert` and `apply_gateway_tls_cert`; see
[mtls-config-reorder] for the second application.

## Tests guarding this

- `edgion-tests/src/client/suites/edgion_tls/cipher/cipher.rs::test_bad_cipher_name_failclosed`
  drives a `cipher-badname` EdgionTls (`edgion-tests/integration/conf/EdgionTls/cipher/EdgionTls_cipher_badname.yaml`)
  with an obviously-invalid cipher name and asserts the openssl `s_client` handshake does
  NOT complete. Before the fix this test would have failed (handshake completed with a
  default-suite cipher).
- The historical production correction retained the legacy / modern positive
  cases. That result is not fresh evidence for their current assertion strength
  or for a current live negotiation run.

## Positive negotiation evidence

ARCH-282 tightens all four positive cipher probes in the existing harness suite.
The shared parsed-result predicate requires `handshake_truly_completed`, exact
`TLSv1.2`, and exact membership in the relevant fixture's complete four-cipher
list. The two constrained probes additionally require the negotiated cipher to
equal the requested cipher. `CONNECTED` plus `0000`, an absent protocol, a broad
`SHA`/`GCM` substring or an unrelated completed cipher cannot establish success.

The generic and constrained probes use the same parser. Network-free tests cover
both existing OpenSSL field formats, all eight configured cipher names, empty/
placeholder ciphers, missing/wrong protocol, policy mismatches and requested
cipher mismatches. A parity test checks the complete lists against the committed
local and Kubernetes fixtures, including the modern ECDSA entries. Membership
does not claim that every cipher can negotiate with the current RSA identity.

The seven case identities, OpenSSL invocation/deadline behavior, listener ports,
SNI values and negative/shared-SNI assertions are retained. Pure verdict and
fixture tests do not establish a live OpenSSL or Gateway negotiation run.
Re-evaluate the lists and parser when fixtures or supported OpenSSL output
formats change; production cipher policy remains a separate owner.

## Out-of-scope follow-up (not done in this fix)

Controller-side cipher-name validation in `EdgionTls::validate()` would let admission
reject typos with a clear status condition instead of failing per-connection at handshake
time. It is independent of the fail-closed contract above; if added later, this skill
entry stays valid (the runtime invariant is still required for defense in depth, e.g. a
BoringSSL upgrade dropping a previously-known cipher name after admission already
succeeded).
