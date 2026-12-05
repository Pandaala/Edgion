# ResponseCache

> **Edgion extension**
> ResponseCache reuses selected finite public origin responses through the
> EdgionPlugins CRD. It is not a standard Gateway API filter.

## Quick start

The origin must return an explicitly public response with valid freshness
metadata. Attach the plugin to the HTTPRoute rule for the intended endpoint,
with one Service backend. Global and Gateway attachments do not enable caching.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: public-cache
  namespace: default
spec:
  requestPlugins:
    - type: ResponseCache
      config:
        maxTtl: 60s
---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: public-cache
  namespace: default
spec:
  parentRefs:
    - name: public-gateway
  hostnames: ["public.example.com"]
  rules:
    - matches:
        - method: GET
          path:
            type: PathPrefix
            value: /public
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: public-cache
      backendRefs:
        - name: public-origin
          port: 80
```

Use an existing Gateway `public-gateway` and Service `public-origin` in this
namespace. Authentication and quotas still run for every request before lookup.
Hits run current response-header processing and receive a current Age value.

Requests containing `Range`, `If-Range`, `If-Match`, `If-None-Match`,
`If-Modified-Since`, or `If-Unmodified-Since` bypass cache lookup and capture.
The origin handles range and conditional request semantics.

## Configuration parameters

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `maxTtl` | Duration | `60s` | Upper freshness limit; positive and at most 24 hours. Origin freshness may shorten it. |
| `graphqlQueries` | Boolean | `false` | Permit validated finite POST GraphQL queries using the final raw body identity. |
| `sharePublicGet` | Boolean | `false` | Allow anonymous clients on this rule to share an explicitly public GET representation across client addresses. |
| `vary` | Header KeyGet list | `[]` | Up to 16 explicit, non-sensitive header names. Missing header values are supported. A wildcard is invalid. |

### Gateway process memory budget

On a cold or expired key, eligible requests in the same Gateway process can
wait for one origin response to finish. Each follower waits once, for up to
250 ms or its remaining request deadline, whichever comes first. Up to 32
followers can wait per fill. A successful fill becomes an ordinary cache hit.
If the response cannot be stored, the wait expires, or coordination capacity
is exhausted, requests with time remaining can reach the origin independently.

Set one byte budget in the local Gateway configuration and restart the process.
For example, a Pod with a 10 GiB memory limit can give its cache 2 GiB:

```yaml
response_cache:
  total_bytes: 2147483648
```

The default is 128 MiB and the minimum is 16 MiB. Each replica allocates on
demand. All enabled routes in the process share this pool. The number of
responses it can hold depends on their retained size. Completed responses are
limited to 1 MiB of body and 16 KiB of metadata each. The budget includes
in-flight writes, index overhead and objects still being sent to clients.
Under pressure each insertion considers up to 32 least-recently-used entries.
If those entries free too little space, the cache skips the insertion. A large
response can therefore continue going to origin when small objects fill the
cache. Size this budget alongside the Pod's
other memory needs. In pre-release configs using the old count, shard or
per-buffer settings, remove those fields and set only `total_bytes`.

## Common configuration scenarios

### Short-lived public documents

Attach this plugin as in the quick-start route. Responses without explicit public
freshness, including no-store/private responses, continue directly from origin.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: public-cache
  namespace: default
spec:
  requestPlugins:
    - type: ResponseCache
      config:
        maxTtl: 10s
```

### Header variation

The following policy supports an origin `Vary: x-public-language`, including the
absence of that header. Effective end-to-end headers already distinguish values;
the selector explicitly represents absence. With `sharePublicGet: true`, only
declared header dimensions participate in variation. Unsupported Vary values
bypass cache.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: public-cache
  namespace: default
spec:
  requestPlugins:
    - type: ResponseCache
      config:
        maxTtl: 60s
        vary:
          - type: header
            name: x-public-language
```

### Share a public catalog across clients

Attach this entry only to the catalog rule. The business must guarantee that
every anonymous caller for the same target and declared header values receives
the same origin representation. Include every header used for negotiation. If
prices depend on client IP, an undeclared experiment or a proprietary session
token, keep address-sensitive caching or attach the plugin to a narrower rule.

```yaml
requestPlugins:
  - type: ResponseCache
    config:
      sharePublicGet: true
      maxTtl: 60s
      vary:
        - type: header
          name: Accept-Language
```

The origin must send one valid `Date` field and one `Cache-Control` field
containing `public` and either or both of `max-age` and `s-maxage`. Each
directive may appear once. Additional directives or an `Expires` field bypass storage.

For example, an origin responding with `Cache-Control: public, max-age=10,
s-maxage=30` and `Vary: Accept-Language` can supply the same English catalog
to different anonymous clients for up to 30 seconds, subject to its current age.
The shared lifetime takes precedence over max-age, including when it is zero.
Another language, a different query, or a sibling rule cannot use that entry.
Missing, empty and repeated header values remain distinct. A wildcard or an
undeclared Vary bypasses storage. X-Forwarded-For and the configured RemoteIp
header cannot be used for public variation because the proxy writes them later.

Requests with credentials and routes running authentication or opaque DSL
plugins bypass public GET sharing. TLS connections configured for required or
optional client certificates also bypass sharing. Each eligible
request still passes current access and quota checks. Only completed finite
200 responses with supported public freshness enter the cache. Omitting
`sharePublicGet` keeps address-sensitive GET behavior. The option does not
change the identity of validated GraphQL POSTs.

### Validated GraphQL queries

Put GraphqlGuard before ResponseCache and attach this policy to a POST GraphQL
route. The selected operation must be a successfully inspected query, the final
body must be captured and physically complete, and its size must not exceed
64 KiB. Mutations, subscriptions and invalid queries do not become cache entries.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: public-cache
  namespace: default
spec:
  requestPlugins:
    - type: GraphqlGuard
      config:
        maxDepth: 8
        maxFields: 64
    - type: ResponseCache
      config:
        maxTtl: 30s
        graphqlQueries: true
```

Identity uses the final raw body bytes and selected operation; numeric values
are not rounded through a JSON number representation. Final rewrites and header
changes participate in identity before lookup.

## Supported combinations and security

Authorization and Cookie requests bypass. The initial supported KeyAuth profile
uses only header credentials, removes them, has no anonymous principal and emits
no upstream consumer fields. The origin response must be public for every allowed
identity in that profile. Other authentication profiles conservatively bypass.

Response-body processors, WAF, protocol conversions, gRPC, WebSocket, SSE,
streaming or trailer responses, multiple backends, backend filters and unsupported
runtime companions bypass. Configured dynamic upstream-authority templates also
bypass: their required variables are outside the initial cache profile.
Sensitive, hop-by-hop, framing and managed tracing headers cannot be added through
`vary`. Keys and response payloads are absent from cache diagnostics.

## Reloads and failures

Each process keeps its cache across a Gateway resync or requeue with unchanged
traffic configuration, including an update to a listener's attached route count,
an operational annotation, or metadata on the same certificate Secret.
Existing entries keep their original expiry and in-flight fills can finish.
An observed deletion or a changed Gateway UID starts a new cache lifetime even under the same name.
Adding or removing a Gateway or changing its traffic configuration (including its
resolved upstream client certificate) retires the process cache and fences pending fills.

Changing one HTTPRoute can leave another route's cached responses available in the
same process. For example, moving a catalog route to a new backend makes that route
fetch from its new origin. A separate weather route with unchanged request, policy
and origin can still serve its cached response until its original expiry or eviction.
A late response from the old catalog backend cannot satisfy a request to the new one.
Redelivering an identical EdgionPlugins configuration also preserves cached responses.
A changed plugin source, a removal delivered to the plugin publisher, or an
explicit fresh add under the same name still retires the process cache.
Publishing GRPCRoute or stream route updates also retires it.

A response exceeding its bound still forwards normally and is discarded
from cache. Cancellation, origin body error or trailers discard pending fills.
Corrupt stored metadata evicts the matching entry before ordinary origin fallback.
After response headers commit, transport errors follow the selected response;
there is no second origin request.

Publication follows a successful native response finish: HTTP/1 proves local
flush and HTTP/2 proves accepted EOS, neither proves receipt by the remote peer.
Empty cache statistics can retain process infrastructure bytes. Leak checks use
allocated minus infrastructure together with pending bytes, entries and reader pins.

## Related links

- [Plugin overview](README.md)
- [GraphQL guard](graphql-guard.md)
- [Key authentication](key-auth.md)
- [HTTP caching semantics](https://www.rfc-editor.org/rfc/rfc9111)
