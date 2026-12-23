# HTTP path normalization

Configure `spec.pathNormalization` on the [EdgionGatewayConfig](ops-guide/configuration/edgion-gateway-config.md) referenced by your GatewayClass. Omit the block for the defaults below. All fields are optional. Updates apply to new requests. In-flight requests retain their policy and route generation, including retries.

```yaml
apiVersion: edgion.io/v1alpha1
kind: EdgionGatewayConfig
metadata:
  name: public-config
spec:
  pathNormalization:
    mergeSlashes: true
    removeDotSegments: true
    removeTrailingSlash: false
    encodedSlash: Preserve
    encodedBackslash: Literal
    backslash: Literal
    pathParameters: StripDotAndEmpty
    matchPath: Normalized
    forwardPath: Normalized
    rejectInvalidPercentEncoding: false
```

All Gateways sharing an HTTP or HTTPS socket must bind the same EGC, even across hostnames. Editing fields on the bound EGC works live. Changing the GatewayClass `parametersRef` to another EGC requires a Gateway restart. If published path policies conflict on one listener, HTTP requests receive 503 until the policies agree. Use different bind addresses or ports for independent behavior.

## Settings

| Field | Behavior |
| --- | --- |
| `mergeSlashes` | Merge adjacent slash characters. Disable to retain empty segments. |
| `removeDotSegments` | Resolve `.` and `..` after merging. Parent traversal stops at root. |
| `removeTrailingSlash` | Remove all trailing slashes except the root slash. Interior slashes follow `mergeSlashes`. |
| `encodedSlash` | For `%2F`, choose `Preserve`, `Separator`, `Reject` or `Redirect`. |
| `encodedBackslash` | For `%5C`, choose the same actions or `Literal`. |
| `backslash` | For literal backslashes, choose `Literal`, `Separator` or `Reject`. |
| `pathParameters` | `StripDotAndEmpty` strips literal parameters from empty, dot and parent segments only. `Preserve` keeps all. `StripAll` removes all literal parameters up to the next literal slash before decoding. `Servlet` ignores segment parameters for matching and retains them for normalized forwarding. |
| `matchPath` | `Normalized` decodes unreserved escapes once and follows separator settings. `Decoded` additionally decodes escaped spaces and valid UTF-8 for matching. Reserved escapes remain encoded unless a separator action applies. `FullyDecoded` also decodes reserved data once. Separator actions still take priority. |
| `forwardPath` | `Normalized` forwards the URI-safe normalized path. `Raw` keeps the original request path by default. Neither changes the query. |
| `rejectInvalidPercentEncoding` | Reject malformed escapes and invalid percent-encoded UTF-8. Decoded matching and redirects require valid encoding and reject control characters independently. |

`Preserve` keeps the separator escape with uppercase hex. `Literal` treats a backslash as data and forwards it as `%5C` under normalized forwarding. `Separator` maps to slash before dot handling. `Reject` returns HTTP 400. `Redirect` maps to slash and returns HTTP 307 only for an actual encoded occurrence, preserving the query. Rejection takes precedence. gRPC and unsafe redirect destinations receive errors.

## Matching paths with encoded data and servlet parameters

```yaml
spec:
  pathNormalization:
    removeTrailingSlash: true
    matchPath: FullyDecoded
    pathParameters: Servlet
```

These independent options work on the bound EGC without a restart. For `/orders/a%3Fb;sid=7/?page=1`, routing and ACLs see `/orders/a?b`. The upstream receives `/orders/a%3Fb;sid=7?page=1`. The encoded question mark remains data. Only `page=1` is a query. `%252F` becomes the text `%2F` in the match key. Set `encodedSlash: Separator` separately to treat an incoming `%2F` as a slash.

`Servlet` recognizes literal semicolons and `%3B`. After structural normalization, it rejects any remaining parameterized dot segments and non-final empty segments with parameters (HTTP 400). Use it when the backend ignores parameters for resource selection. Check the backend's parser before enabling this option. An explicit raw forward retains the entry path, including trailing slashes.

## Which path is used?

For `/files//a%20b%5Cc;v=1?x=%2f` with decoded matching, the routing and ACL key is `/files/a b\c;v=1` and the normalized upstream target is `/files/a%20b%5Cc;v=1?x=%2f`. Exact and PathPrefix route literals use the same policy. Regex patterns remain unchanged. Gateway API admission still restricts literal matchers such as paths containing `//` or `%2F`.

- `path` and `req.path` observe the current logical path after rewrites. URI consumers use its escaped representation. Use this logical path for access decisions.
- `requestPath` and `req.request_path` always show the original input. `req.request_uri` includes the frozen entry query.
- A completed rewrite wins over forwarding options. Otherwise the HTTPRoute annotation `edgion.io/forward-raw-path` takes priority (including explicit `"false"`), followed by external jump raw preservation and then `forwardPath`.

**Check the upstream's interpretation.** The default preserves `%2F` and treats backslashes as data. For servers that interpret either as separators, set the corresponding actions to `Separator` or `Reject`. Verify ACLs with the actual application, including its handling of semicolon parameters. Raw forwarding and repeated decoding by an upstream can produce different routing semantics.

The forwarding choice governs the main proxy request. Plugins that build a separate URL, such as AllEndpointStatus, may still resolve dot segments in their HTTP client when `removeDotSegments` is disabled.

## Upgrading

For OIDC, the state cookie uses the callback path as sent to the browser. Avoid literal semicolons in the path and control characters anywhere in `redirectUri`. Configuration validation rejects them.

Install the new EGC CRD before applying this block. Remove the old `path_normalization` block from Gateway process YAML before starting the new binary. Leaving it in place stops startup. Migrate `reject_escaped_slashes: true` to `Reject` on both encoded fields, `reject_invalid_percent_encoding` to `rejectInvalidPercentEncoding`, `preserve_path_parameters` to `Preserve` or `StripAll` and `forward_normalized_path` to `Normalized` or `Raw`.

To retain the previous default handling of both separators and all literal parameters, set these overrides.

```yaml
spec:
  pathNormalization:
    encodedSlash: Separator
    encodedBackslash: Separator
    backslash: Separator
    pathParameters: StripAll
```

### Raw URI Output in Access Log

By default the access log emits only the normalized `path` field — no raw form, no query.
To audit the client's original full URI, enable the gateway-side YAML option:

```yaml
access_log_options:
  includeRawUri: true
```

This adds a `request_uri` field to access log JSON, containing the client entry full raw URI (raw path + raw query). See [Access Log](ops-guide/observability/access-log.md).

**Note**: `access_log_sensitive.mode` defaults to `replace`, so `request_uri` (like `path`) renders as `***` unless the mode is changed. Enabling `includeRawUri` alone no longer yields a readable raw-entry view; see [access_log_sensitive](ops-guide/configuration/gateway-config.md#access_log_sensitive).
