# Route-owned public GET sharing

## Operator contract

A business attaches ResponseCache through the matched HTTPRoute rule's request
ExtensionRef. Only execution at that rule may nominate a cache policy. A global,
Gateway, backend, delegated or gRPC attachment cannot grant admission, including
when the same EdgionPlugins resource is referenced at multiple levels. Conditions
on the entry are evaluated normally. The local process cache configuration sets
physical limits only.

The optional boolean `sharePublicGet` defaults to false. When true, the business
asserts that its anonymous GET representation depends only on the effective target,
the selected route/origin, and the header dimensions it lists in `vary`. The
origin must explicitly authorize a fresh public response on each fill. An
undeclared dependency (for example a price inferred from IP or a proprietary
session token) violates this business contract. Use separate rules for such
endpoints. A validated GraphQL POST continues to use the conservative key even
if both options are set.

## Request and response lifetime

Record an immutable anonymous GET admission fact before request mutations. Reject
recognized credential headers even if removed later, and check the final request
again. Reject authenticated TLS sessions, insufficient TLS identity evidence,
and any effective auth-capable plugin chain (including KeyAuth with stripped
credentials) for this profile. Keep the existing body, protocol, origin proof,
runtime safety and range/conditional bypasses. Cache refusal forwards normally.

Separate public keys from conservative keys. Include physical listener and owning
Gateway, effective scheme/authority, final method, full logical path and query,
route/rule, selected policy maxTtl, plugin and origin identity plus the publication epoch.
Conditional entries with different millisecond TTLs have independent cache entries. For public
GET omit client addresses and unrelated headers. Frame each declared header name
and every raw value in order, including the count to distinguish absence from an
empty value. Only declared names enter the Vary certificate. Reject wildcards,
excluded or unrepresented variations. Enforce the existing header and key work
bounds. Bypass a non-UTF-8 native target. Partition the complete native raw
target and the selected upstream path (including terminal rewrites) as well as the logical query (including
absent versus empty), so path normalization or delayed query projection cannot
merge distinct upstream targets. Reject variations on X-Forwarded-For and the
effective configured RemoteIp header, which are overwritten after binding.
Use a cold capability to skip ingress header inspection when public GET is absent;
capture once before early plugins and module mutation, never overwrite that
observation on reentry. Skip opaque executable DSL and auth-capable companions
in every active scope. On HTTPS require authoritative non-mTLS connection
metadata even when certificate logging is disabled.
Repeat the existing Vary and response policy checks at capture, seal,
and publication. Deliver hits through the existing response policy and native
transport finish.

For shared GET support explicit public freshness with positive max-age or
s-maxage (shared lifetime takes precedence). Reject ambiguous, prohibited or
unsupported directives. Preserve Date/Age, route maxTtl and the conservative
profile's reviewed two-directive admission. Carry the effective GET profile
through stored metadata validation and replay. Zero s-maxage always prevents
reuse even alongside positive max-age. Keep storage, epoch retirement and
owned reader accounting under the existing bounded cache contract.

## Acceptance

Exercise a real rule attachment. Two different anonymous clients requesting
the same language hit a single completed representation. Distinguish languages,
missing, empty and repeated values, query and route. Global/Gateway-only,
unattached sibling rules, credential-bearing requests, removed credentials,
unsafe runtime chains, private/cookie responses and undeclared Vary must not
share. Recheck publication retirement on removal and conservative GET/GraphQL
behavior. Record the operator contract in the ResponseCache guide.
