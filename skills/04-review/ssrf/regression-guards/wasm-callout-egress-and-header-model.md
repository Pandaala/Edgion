---
name: wasm-callout-egress-and-header-model
description: Use when reviewing SSRF / header-hygiene findings on the Wasm plugin's proxy_dispatch_http_call callout path (edgion-gateway/src/plugins/http/wasm/callout.rs, host_abi.rs). Covers what IS guarded (DNS-rebinding via EgressResolver, redirect-Deny, allowlist), and the accepted tradeoffs (IP-literal-origin operator self-harm, guest-controlled callout headers, no aggregate wall-clock budget).
knowledge_type: regression-guards
---

# Wasm callout SSRF + header model — GUARDED + accepted tradeoffs

## What the callout path guards (do NOT re-flag as missing)

`execute_callout` (`callout.rs`) uses a dedicated `callout_client()` built via
`build_outbound_client` with:

- **`EgressResolver`** (`dns_resolver`) → classifies the exact IPs reqwest is
  about to connect to, closing the DNS-rebinding / TOCTOU window on an
  allowlisted **hostname** origin. The resolver drops loopback, link-local,
  unspecified, non-dialable and operator-blocked addresses. Private-address
  blocking also drops RFC1918, shared IPv4 space and ULA.
  This is the same guard the webhook / forward_auth path uses.
- **`OutboundRedirect::Deny`** → no redirect-based escape, and no
  same-host `https`→`http` downgrade that would forward a header.
- **`calloutAllowlist`** exact-origin match. The single normalizer
  `normalize_callout_origin` (edgion-resources `wasm.rs`) is used at admission,
  plugin build, and dispatch, so admission and runtime cannot disagree. The
  connection target is built from the **normalized origin**, never raw guest
  bytes; `:path` is forced to begin with `/`, so authority injection via `:path`
  is impossible. Empty allowlist = deny all callouts.

The bytecode-fetch path (`vm_manager.rs::fetch_url_bytes`) uses the same
egress-guarded + redirect-Deny client, and `sha256` is still enforced on the
final bytes.

## Rejected-origin diagnostic boundary (ARCH-066)

`normalize_callout_origin` reports fixed rejection categories without the authored
origin or parser error text. Rejected userinfo, path, query, fragment, and invalid
URL bytes may contain secrets. The owning field/stage/index context remains in
validation errors; Controller preparse logging and serialized `Accepted=False`
status, Gateway validation, and the existing cold-builder WARN all consume the
same safe diagnostic. The configured value and accepted normalization stay
unchanged; the quiet runtime wrapper still returns no diagnostic.

Focused resource tests cover exact categories and precedence, configuration
preservation, and shared plugin validation. Controller status and Gateway compile
tests cover the actual diagnostic consumers and fail-closed publication. Recheck
this boundary when adding error categories or another allowlist diagnostic sink.
The separate module-fetch URL identity policy remains owned by the Wasm URL-source
redaction guard.

## Accepted tradeoffs (fix suggestions here should be CLOSED unless a new scenario is shown)

**1. Allowlisted literals are checked for non-dialable addresses and configured CIDRs.**
The callout rejects `NonDialable` and `BlockedCidr` on the final request URL
before sending. The following trust exception applies to the remaining classes.
reqwest skips the custom DNS resolver for IP literals, so an operator who
allowlists `http://169.254.169.254:80` or an RFC1918 literal reaches it. This is
**operator self-harm**: the operator explicitly put that exact IP in
`calloutAllowlist`. The DNS-rebinding threat (an allowlisted *hostname*
resolving to an internal IP) — the real untrusted-guest vector — IS closed by
`EgressResolver`. Replicating the webhook `dial_url` literal guard for callouts
was judged disproportionate to operator-self-harm-only residual.

**2. Guest fully controls callout request headers (no hop-by-hop filtering).**
By proxy-wasm design the guest builds the callout request; non-pseudo headers
are forwarded verbatim (CRLF injection is still blocked — `HeaderValue::from_str`
rejects it). No `is_hop_by_hop` stripping is applied. Rationale: the guest is the
plugin author's own code and the target is operator-allowlisted, so header
control is intended, not untrusted. A guest-set `Host` does not move the
connection (reqwest connects by URL), so it is not an allowlist bypass.

**3. No aggregate paused-request wall-clock budget.**
Callouts share the applicable route/gRPC deadline. Without a request deadline,
network waits remain bounded by the per-call timeout (`calloutTimeoutMs`
defaults to 5s) and four successive rounds. A phase can dispatch eight calls
in total, including follow-ups. Calls within a round can overlap. Process VM
admission bounds the number of simultaneous guest executions.

## Related

- Fixed this session (not tradeoffs — real bugs corrected): the fetch no-TLS
  branch previously followed redirects with no egress guard; the callout used the
  plain shared client with no `EgressResolver`. Both now route through the
  hardened builder. `read_guest` now bounds-checks `len` against guest memory
  before allocating (was an unbounded pre-alloc). The [DSL per-hop guard](dsl-http-call-redirect-per-hop.md)
  describes the corresponding checks on literals and DNS answers for DSL clients.
