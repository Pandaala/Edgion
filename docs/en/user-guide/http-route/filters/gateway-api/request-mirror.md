# RequestMirror

## Overview

`RequestMirror` is a standard Gateway API filter that copies a fraction of traffic to a second backend for shadow testing. Edgion discards the mirror response. The mirror backend still processes the request, so isolate writes to protect production data.

## Dispatch timing and request contents

Edgion samples traffic at the filter's declared position. On the first forwarding attempt,
Edgion sends the copy asynchronously only after the applicable request plugins
and peer selection checks allow forwarding. Ordinary `backendRef` routing
includes the selected backend's plugins. `DirectEndpoint` and `ExternalJump`
bypass that plugin chain. A rejection, redirect, or other local response during the
request stage prevents delivery even if Edgion already sampled the request.

The copy uses the filtered method, path, query string, and headers, including
changes by request plugins listed after the mirror. Edgion sets `X-Mirror: true`
and replaces `Host` with the mirror endpoint's `IP:port`. If the mirror service
routes by hostname, make sure it accepts this `Host`.

For AI routes, the copy uses the buffered request after rule plugins finish and
before the Gateway applies provider-specific backend headers, credentials, URL
changes or body conversion. Edgion skips the copy if the snapshot is unavailable.

The copy may contain remaining credentials and client-supplied identity headers. Send copies only to trusted services and review [how authentication affects mirroring](../edgion-plugins/request-mirror.md#authentication-and-mirroring).

## Request bodies and backend filters

You can configure the filter under `rules[].filters` or
`rules[].backendRefs[].filters`. A backend-level mirror runs only for the selected
backend. Both locations support request bodies without requiring
`RequestBodyBuffer`: bytes are copied as the primary request streams upstream,
within the mirror's queue and byte budgets. If a request-stage plugin buffered
or modified the body, the mirror reads the latest snapshot committed by those plugins.

Mirroring alone does not disable primary-request retries or change primary body
framing. Retries do not resend the mirror. The primary request continues if
mirroring fails. Edgion sends the copy without waiting for a primary response.
A later primary failure or interrupted upload cannot recall bytes already sent.

## Cross-namespace authorization

Mirror targets support only core Services (`group: ""`, `kind: Service`).
An omitted `backendRef.namespace` means the namespace of the HTTPRoute that
declares the filter, including filters inherited through delegation.

With the Controller's ReferenceGrant validation enabled (the default), a target
in another namespace requires a ReferenceGrant in that target namespace. For
example, allow HTTPRoutes in `production` to mirror to `testing/mirror-service`:

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-production-mirror
  namespace: testing
spec:
  from:
    - group: gateway.networking.k8s.io
      kind: HTTPRoute
      namespace: production
  to:
    - group: ""
      kind: Service
      name: mirror-service
```

Without a matching grant, the route reports `ResolvedRefs=False` with reason
`RefNotPermitted`. Edgion skips the denied mirror, records `mirror ref denied`
in the request's plugin log, and continues the primary request. The same rule
applies to rule-level and backend-level mirror filters. Unsupported target
groups or kinds are rejected as invalid standard RequestMirror configuration;
the owning rule follows the normal `PartiallyInvalid` behavior.

Grant creation, modification and deletion trigger revalidation. The new decision
applies to new requests after the updated configuration reaches the Gateway;
already-started mirror tasks are not cancelled by grant revocation.

A missing target Service sets `ResolvedRefs=False/BackendNotFound`. Creating the
Service triggers revalidation of the declaring route. When Pod readiness changes,
the Gateway updates its available mirror endpoints from the EndpointSlice.

## Configuration

```yaml
filters:
  - type: RequestMirror
    requestMirror:
      backendRef:
        name: mirror-service
        port: 8080
      fraction:
        numerator: 10
        denominator: 100
```

The filter accepts only the standard Gateway API fields:

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `backendRef` | Object | **Required** | The backend to mirror traffic to: `{name, port}` |
| `fraction` | Object | mirror all | Portion of requests to mirror: `{numerator, denominator}` |
| `percent` | Integer | none | Percentage of requests to mirror (0-100); alternative to `fraction` |

### `fraction` sub-fields

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `fraction.numerator` | Integer | none | Numerator of the mirrored fraction |
| `fraction.denominator` | Integer | `100` | Denominator of the mirrored fraction |

`fraction` and `percent` are mutually exclusive. A fraction denominator must be
at least `1`, and its numerator must be between `0` and the denominator. The
Service name must be non-empty and its port is required in `1..=65535`. These
rules are enforced for file and etcd inputs as well as by Kubernetes admission.
An invalid mirror drops its owning rule through the route's normal
`PartiallyInvalid` behavior when another rule remains available.

### Tuning annotations

Mirror tuning knobs are set as `edgion.io/mirror-*` annotations on the
HTTPRoute's `metadata.annotations`, not as filter fields. The Gateway API CRD
is a structural schema, so any non-standard field inside `requestMirror`
would be silently pruned by the Kubernetes API server; annotations survive.
Each annotation applies to every `RequestMirror` filter under the route.

| Annotation | Type | Default | Description |
|------------|------|---------|-------------|
| `edgion.io/mirror-connect-timeout-ms` | Integer | `1000` | Connect timeout for the mirror request, in milliseconds |
| `edgion.io/mirror-write-timeout-ms` | Integer | `1000` | Write timeout for the mirror request, in milliseconds |
| `edgion.io/mirror-max-buffered-chunks` | Integer | `5` | Maximum buffered body chunks per mirror, `1..=1024` |
| `edgion.io/mirror-max-buffered-bytes` | String | `1MiB` | Maximum retained body bytes per mirror, `1B..=1GiB` |
| `edgion.io/mirror-log` | Boolean | `true` | Whether the mirror produces its own access log entry |
| `edgion.io/mirror-max-concurrent` | Integer | `1024` | Maximum concurrent tasks per plugin instance, `1..=65536`, subject to the shared process limit |
| `edgion.io/mirror-channel-full-timeout-ms` | Integer | `0` | How long to wait for queue space when the mirror channel is full, in milliseconds; `0` abandons the mirror immediately (values above `1000` are clamped) |

An invalid annotation value is logged and the field falls back to its default.

The Gateway process also enforces shared `request_mirror.max_concurrent` (default
`1024`) and `request_mirror.max_buffered_bytes` (default `64MiB`) budgets across all
mirror instances, including old and new instances during route reload. Set these in
the [Gateway configuration file](../../../../ops-guide/configuration/gateway-config.md#request_mirror)
and restart the process to apply them. Annotation changes apply to new requests after
route reload. If a budget is exhausted, Edgion skips or cancels the mirror copy and
continues the primary request. Byte limits bound retained mirror body data, not
cumulative upload size or total process RSS.

For previously buffered bodies, the committed snapshot uses the process byte budget;
the per-mirror byte limit bounds outstanding streamed chunks, not snapshot length.
Disk-backed snapshots remain streamed. Operators may raise or lower the process
budgets; raising the byte limit deliberately permits more retained memory.

## Examples

### Example 1: Mirror all traffic to a shadow service

Sample all requests admitted for forwarding and send copies to a new version of the service for comparison.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: shadow-route
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/
      filters:
        - type: RequestMirror
          requestMirror:
            backendRef:
              name: api-service-v2
              port: 8080
      backendRefs:
        - name: api-service
          port: 8080
```

### Example 2: Mirror 10% with bounded resource usage

Mirror only a tenth of traffic and cap the concurrency and buffering so the mirror cannot back-pressure the primary path.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: sampled-shadow-route
  namespace: production
  annotations:
    edgion.io/mirror-connect-timeout-ms: "1000"
    edgion.io/mirror-write-timeout-ms: "1000"
    edgion.io/mirror-max-buffered-chunks: "5"
    edgion.io/mirror-max-buffered-bytes: "1MiB"
    edgion.io/mirror-max-concurrent: "1024"
spec:
  parentRefs:
    - name: main-gateway
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/
      filters:
        - type: RequestMirror
          requestMirror:
            backendRef:
              name: api-service-v2
              port: 8080
            # Mirror 10% of requests
            fraction:
              numerator: 10
              denominator: 100
      backendRefs:
        - name: api-service
          port: 8080
```

## Notes

- If the mirror queue is full and `edgion.io/mirror-channel-full-timeout-ms` elapses, the mirror for that request is dropped rather than delaying the original request.
- If the downstream transport does not reach its real end-of-stream before mirroring stops, Edgion cancels the mirror request rather than letting the mirror target accept a partial upload as complete; the mirror outcome is `body_abandoned`. Only a transport-level end-of-stream on the request headers proves that an empty body is already complete; a `Content-Length: 0` declaration alone does not provide that guarantee on HTTP/2.
- This is the standard Gateway API mirror, which targets a `backendRef`. For richer mirroring options — such as inline tuning fields or finer control beyond a `backendRef` — see the [Edgion RequestMirror plugin](../edgion-plugins/request-mirror.md), whose config embeds the tuning knobs directly (its CRD is not subject to structural-schema pruning).

## Related documents

- [Edgion RequestMirror plugin](../edgion-plugins/request-mirror.md)
- [RequestHeaderModifier](./request-header-modifier.md)
- [Plugin Composition and Execution Order](../plugin-composition.md)
