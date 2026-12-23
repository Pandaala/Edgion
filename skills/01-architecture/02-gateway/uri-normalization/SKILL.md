---
name: uri-normalization
description: Authoritative document for URI normalization architecture — full-stack naming table, dual-view concept, iron rules, security guarantee scope, set_upstream_uri integration point.
---

# URI normalization (Path Normalization)

> Policy reference: [EGC path settings](../../../02-features/02-config/02-edgion-gateway-config.md#specpathnormalization)
> Related review rules: [../../04-review/uri-normalization/mandatory-design/normalization-contract.md](../../../04-review/uri-normalization/mandatory-design/normalization-contract.md)

The listener publication supplies one EGC policy for path matching and forwarding. Current logical and escaped paths can differ. Entry identity stays frozen.

---

## Concept: dual-view architecture

| View | Reflects | Affected by rewrite plugins | Typical use |
|------|----------|------------------------------|-------------|
| **current view** (default name) | current match key and normalized URI after rewrites | Yes (the adapter automatically refreshes inside `set_upstream_uri`) | Route matching, ACL decisions, default access_log |
| **entry view** (`request_` prefix) | raw form at the client entry, **frozen** | No | Audit, logging, special raw-deny scenarios |

Method identity follows the same entry/current distinction without changing URI
ownership: `session.get_method()` borrows the current rewritten method, while
`session.get_request_method()` borrows `Option<&str>` from the canonical entry
Method in `RequestInfo`. Missing entry metadata is explicit and never falls back
to the current method. `${method}` and `KeyGet::Method` remain current; omitted
outbound method uses the entry view. Method capture follows early RequestId-only
handling and Pingora request modules, before routing and ordinary rewrite plugins.
The [plugin identity contract](../12-edgion-plugin-dev.md#entry-and-current-request-identity)
describes HEAD/CONNECT admission and caller-specific missing policies.

**Conceptual layering**:

```
operator perspective: $path / $uri / $query           (current view)
                      $request_path / $request_uri    (entry view)
                      req.path / req.uri / ...        (DSL distinguishes likewise)
                       ↑ template/DSL surfaces all delegate to the session trait

session trait:        get_path() -> &str              get_request_path() -> &str
                      get_uri() -> String             get_request_uri() -> String
                      get_query() -> Option<String>   get_query_param(name) -> Option<String>
                       ↑ plugin interface              (single-key, decoded, current)

EdgionHttpContext canonical API:
                      ctx.path()                     (current view, read from cache)
                      ctx.request_path()             (entry view, frozen)
                      ctx.query()                    (current view, whole-string passthrough)
                      ctx.query_param(name)          (current view, single-key decoded, lazy)
                      ctx.entry_query_param(name)    (explicit frozen entry view)
                      ctx.uri()                      (current path + current query)
                      ctx.request_uri()              (entry path + entry query)
                      ctx.refresh_normalized_path(req)(refresh current cache;
                                                       called internally by session_adapter::set_upstream_uri)
                       ↑ single source of truth

pingora field:        req_header().uri
                       ↑ business code MUST NOT read directly (allowlist below "iron rules and allowlist")
```

---

## Full-stack naming table (§4 authoritative copy)

| Layer | current view | entry view (frozen) |
|-------|--------------|----------------------|
| **EdgionHttpContext methods** (canonical) | `ctx.path() -> &str` | `ctx.request_path() -> &str` |
| | `ctx.uri() -> String` | `ctx.request_uri() -> String` |
| | `ctx.query()` (whole, raw), `ctx.query_param(name)` (single-key, decoded) | `ctx.entry_query()`, `ctx.entry_query_param(name)` |
| **EdgionHttpContext write methods** (only used by the adapter) | `ctx.refresh_normalized_path(req)` | — |
| **pingora raw fields** (business code MUST NOT read directly; allowlist below) | — | `req_header().uri` |
| **session trait** | `get_path() -> &str` | `get_request_path() -> &str` |
| | `get_uri() -> String` | `get_request_uri() -> String` |
| | `get_query()` (whole, raw), `get_query_param(name)` (single-key, decoded) | — |
| **DSL builtin** | `req.path` | `req.request_path` |
| | `req.uri` | `req.request_uri` |
| | `req.query_string` (whole, raw), `req.query("name")` (single-key, decoded) | — |
| **ctx_set template variable** | `$path` | `$request_path` |
| | `$uri` | `$request_uri` |
| | `TemplateVarType::Query` with `var_name` (single-key, decoded) | — |
| **`request_restriction` condition** | `keyMatch` + `key: { type: path }` | `keyMatch` + `key: { type: requestPath }` |
| | `keyMatch` + `key: { type: query, name }` (single-key, decoded) | — |

### Naming rules

- `path` tracks the current match key, including Raw spelling. `uri` uses the normalized wire view. Both follow rewrites.
- `request_` prefix = entry raw view (frozen, unaffected by rewrite).
- query is not normalized; whole-query access uses a single name (`query`).

### Query ownership and views

`EdgionHttpContext::request_query` owns the frozen entry raw query and the logical
current query. `ctx.entry_query()` borrows entry bytes; `ctx.entry_query_param(name)`
returns the last decoded-name match and decoded value for explicit entry consumers
such as access-log query projections. Ordinary single-key reads use `ctx.query_param`,
including routing predicates, authentication, conditions, DSL, templates and outbound
origin fields. Before edits this reuses the original document; after edits it reads
the current selection or replacement and never falls back to a removed entry value.
Initial routing still precedes ordinary request plugins; editing Query does not
automatically rerun route selection.
`ctx.query()` returns the current raw query; `ctx.uri()` combines it with the
current normalized wire path, even with raw matching. Current readers never fall back to Pingora's possibly
stale query after entry capture.

Capture moves the existing raw String into the owner without parsing. Tokens,
decoded names/values and the optional lookup index initialize only on demand;
plain components borrow raw spans. Encoded components use the canonical resource
URI decoder. Reads before capture return missing without poisoning later capture.
Raw syntax, duplicates, bare flags and absent versus empty query stay represented.
Canonical full-URI composition preserves a trailing `?` for an explicitly empty
Query; absence has no delimiter. This applies to forwarding, signatures and mirror
views as well as raw accessors. The empty-string setter still means removal.
Structured removal preserves surviving raw bytes and order; no-match removal
preserves every original byte. A changed selection renders once when raw bytes
are demanded. Replacements create a new backing; successive deletions reuse the
existing backing and decoded cells without retaining a history of edits.

LB has its own policy over the same owner: first pair containing `=`, raw-name OR
decoded-name equality, and borrowed raw value. The first empty matching value
terminates lookup. Auth removes all decoded-name matches, including bare flags.
These policies must not be replaced by frozen last-wins entry lookup.

Query-only edits remain logical and do not finalize the path or update Pingora
immediately. Concrete target consumers project the current query when needed.
The common upstream-peer callback synchronizes after backend/provider/authority
writes and before concrete transcoder validation, before Pingora clones and
sanitizes the outgoing header. Request-stage transcoder validation has its own
conditional barrier. `uri_finalized` controls the path policy, not query sync.
Cache keys, mirror snapshots, signatures and plugin reads consume the owner.
A failed final projection fails locally without retry or sending a stale target.

AI keeps its concrete header baseline paired with a private baseline inside the
same Query owner. Restore advances the checked projection epoch; no transferable
entry-alias snapshot exists. Detached exchanges export an owned target. Error
summaries omit the request target, so a stale concrete query cannot expose removed
credentials on a failure before synchronization.

This representation trades first-use token storage and lookup overhead for shared
parsing and deferred assembly. It does not promise a universal CPU/allocation win;
see the implementation verification record for measured limits.

### query view asymmetry (whole-string only — partially closed)

`$request_query` / `req.request_query_string` (a whole-string entry view) still does not exist. The entry whole query is only available indirectly via `$request_uri` — split it from there. ROI of adding such a variable is low (most audits care about the full URI). YAGNI.

Explicit entry access remains available through `ctx.entry_query_param(name)`.
Ordinary `get_query_param(name)` and `req.query("name")` now read the current
Query; the former entry-frozen behavior is superseded by read-after-edit semantics.

---

## Iron rules and allowlist

**Iron rule**: business code MUST NOT read `req_header().uri.path()` directly; it MUST use `ctx.path()` or `session.get_path()`.

Allowlist (direct reads at the following sites are legitimate):

- The ctx path/uri method implementations themselves in `edgion-gateway/src/ctx.rs`.
- The entry-snapshot block in `pg_request_filter.rs::build_request_metadata` (the `raw_path` / `raw_query` capture feeding the path-normalization entry layer).
- ACME / well-known protocol handling code.
- Pingora default forwarding logic paths.
- The session trait implementations in `session_adapter.rs`.

---

## Canonical target writers

Rewrite plugins use `session.set_upstream_uri()`. The adapter validates the native
target and normalized path before publishing the header, Query owner and path
state together. An explicit whole-target rewrite replaces current Query but never
entry Query. `set_upstream_host()` preserves the logical query and dirty state.
Query-only setters validate input but defer header publication; structured auth
removal does not render a replacement. Both retain sealed-transcoder protection.

Native target projection uses the canonical target-form helper: HTTP/1
absolute-form authority lives in Pingora raw bytes, while HTTP/2 scheme/authority
live in the typed URI. Preserve both forms. Path finalization retains the selected
raw/normalized policy and uses the owner query. Snapshot projection does not mark
the main header synchronized. The common pre-send barrier remains necessary even
when the path is already finalized.

---

## Security guarantee scope

Route and ACL paths use the same captured matching policy. The default preserves
encoded slash, treats both backslash forms as data, keeps ordinary parameters,
and merges slashes and resolves dots. A backend that interprets more separators
or decodes again can see a different target. Choose Separator or Reject where
required. Raw forwarding and terminal rewrites are explicit boundaries.

## Normalization algorithm

1. The early hook pins HttpListenerPublication. Follow the shared socket
   [binding contract](../egc-consumer-scope.md). Only updates of the bound
   EGC apply live. A published path policy conflict returns 503. Freeze
   entry path and query before any rejection.
2. Check encoding, separator actions and rejectEncodedCharacters before
   transformations. The latter is a bit mask decoded from the EGC list.
   Check only the original path and prioritize rejection over redirects.
   StripAll removes literal parameters first. Decode unreserved bytes once and
   handle each separator according to its own action. Decoded matching also
   exposes spaces and UTF-8. Uppercase both hex digits of all retained
   escapes. Never decode percent recursively.
3. StripDotAndEmpty cleans parameters on special segments only. Apply optional
   slash merging before optional dot resolution. Only a matched Redirect action
   requests a same-origin 307. Reject unsafe destinations and gRPC redirects.
4. FullyDecoded projects remaining reserved data only into the match key.
   Preserved separator escapes remain encoded. A decoded percent cannot start
   a second escape. Servlet processes literal semicolons and %3B per segment,
   retains parameters in the wire view and removes them from the key. At
   entry reject ambiguous dot and interior empty parameter bases with 400.
   Optional removeTrailingSlash trims both normalized views while preserving root.
   Raw matching instead uses the current untransformed path and authored
   literals. Keep the normalized wire view for URI consumers, redirects and
   forwarding overrides. Prefix replacement counts elements on the raw path
   in this mode and escapes it for URI construction.
5. Bind exact and prefix literals, OIDC and policy conditions from authored
   values on publication. Keep regex text unchanged. Forward the escaped
   projection of the normalized path unless overridden. RequestInfo can share
   current and frozen storage until the first rewrite. Use ctx.request_path()
   for the frozen value, ctx.path() for matching, and ctx.wire_path() or
   session.get_wire_path() when projecting the current path into a URI.

## When to use which view (decision guide for plugin authors)

| Scenario | Recommended view | Method |
|----------|------------------|--------|
| Route matching, ACL access control | current | `session.get_path()` / `req.path` |
| access_log default request-path field | current | `$path` / `$uri` |
| Audit: what the client actually sent | entry | `session.get_request_uri()` / `$request_uri` |
| Deny rules that must defend against encoded bypass | current | `keyMatch` + `key: { type: path }` (literals follow the match policy, including Raw) |
| Deny rules that must reject the literal raw form | entry | `keyMatch` + `key: { type: requestPath }` |
| Record the new path after rewrite | current (already refreshed) | `$uri` |
| Need the original path even after rewrite | entry | `$request_uri` |
| Modify the request path | — | `session.set_upstream_uri(&new_uri)` |
| Default upstream forwarding path view | current normalized | Automatic (v4 spec §14) |
| Per-route force-raw forwarding | entry view | annotation `edgion.io/forward-raw-path: "true"` |
| Per-route force-normalized forwarding (override region_route) | current normalized | annotation `edgion.io/forward-raw-path: "false"` |

**Performance tip**: on the hot path, prefer `path` / `request_path` (`&str`, no extra allocations) over `uri` / `request_uri` (format allocates).

---

## Upstream Path Forwarding decision (v4)

Single-point decision at the entry of `pg_upstream_peer::upstream_peer_http`, with 5 channels by priority:

| Channel | Trigger | Effect |
|---------|---------|--------|
| 0 (implicit, highest) | `ctx.uri_finalized` is already true | Skip the decision (rewrite final state / decision already made) |
| 1 | annotation `edgion.io/forward-raw-path: "true"` | Force raw |
| 1 | annotation `edgion.io/forward-raw-path: "false"` | Force normalized (override region_route) |
| 2 | `external_jump.preserve_raw_path = true` (region_route class) | raw |
| 3 | EGC `forwardPath: Raw` | raw |
| Default | None of the above triggers | normalized |

`uri_finalized` records the selected path policy across rewrites and retries.
Query consistency comes from the owner and its projection barrier; a finalized
path does not imply the concrete Query is synchronized.

Path-changing writes set `uri_finalized`; authority-only writes and Query-only
projection do not select a path policy. Native header writes are confined to the
canonical adapter/target helpers and forwarding barrier. AI baseline restoration
must restore its paired owner state and invalidate the destination projection.

For details, see spec `docs/superpowers/specs/2026-04-26-uri-normalization-design.md` §14.
