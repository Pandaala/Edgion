# HTTP 路径规范化

在 GatewayClass 引用的 [EdgionGatewayConfig](ops-guide/configuration/edgion-gateway-config.md) 中配置 `spec.pathNormalization`。所有字段都可选，只填写需要调整的项即可。下面列出完整默认值。更新后新请求使用新策略，处理中及重试中的请求保留原策略和路由快照。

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
    rejectEncodedCharacters: []
    rejectInvalidPercentEncoding: false
```

共享同一 HTTP 或 HTTPS 监听地址、端口和协议的 Gateway 必须绑定同一个 EGC，即使主机名不同。修改已绑定 EGC 的字段可热更新。把 GatewayClass 的 `parametersRef` 改指另一个 EGC 需要重启网关。若同一监听器发布的路径策略冲突，HTTP 请求返回 503，策略一致后恢复。如需不同策略，请使用不同的监听地址或端口。

## 配置项

| 字段 | 行为 |
| --- | --- |
| `mergeSlashes` | 合并连续斜杠。关闭后保留空路径段。 |
| `removeDotSegments` | 合并斜杠后消除 `.`、`..`，最多回退到根目录。 |
| `removeTrailingSlash` | 删除末尾连续的斜杠，根路径保留 `/`。中间的斜杠由 `mergeSlashes` 控制。 |
| `encodedSlash` | 对 `%2F` 可选 `Preserve`、`Separator`、`Reject`、`Redirect`。 |
| `encodedBackslash` | 对 `%5C` 除上述四种操作外还可选 `Literal`。 |
| `backslash` | 原始反斜杠可选 `Literal`、`Separator`、`Reject`。 |
| `pathParameters` | `StripDotAndEmpty` 只清理空段、点段和父目录段的分号参数。`Preserve` 全部保留。`StripAll` 在解码前移除每个字面斜杠分隔段内的分号及后续内容。`Servlet` 匹配时忽略各段的参数，规范化转发时保留参数。 |
| `matchPath` | `Normalized` 对非保留字符做一次解码，并按分隔符策略处理。`Decoded` 额外解码空格和有效的 UTF-8 字符用于匹配。其余保留字符仍保留编码。`FullyDecoded` 对其余保留字符也解码一次，分隔符仍由独立策略控制。`Raw` 按当前路径的原始写法匹配。 |
| `forwardPath` | `Normalized` 转发经过 URI 转义的规范化路径，`Raw` 默认转发入口原始路径。两者都不改查询串。 |
| `rejectEncodedCharacters` | 在规范化前拒绝入口路径中的指定编码字符。默认为空集合。 |
| `rejectInvalidPercentEncoding` | 拒绝格式错误的转义和无效的百分号编码 UTF-8。`Decoded`、`FullyDecoded` 和重定向会独立校验编码并拒绝控制字符。 |

`Preserve` 保留分隔符转义并将十六进制字母大写。`Literal` 把反斜杠当作普通字符，规范化转发时使用 `%5C`。`Separator` 在消除点段前将对应字符转换成斜杠。`Reject` 返回 HTTP 400。`Redirect` 仅在命中对应编码时转换成斜杠并返回 HTTP 307，保留查询串。拒绝优先于重定向。不安全的重定向目标会被拒绝。普通 HTTP 请求命中拒绝规则时返回 400。gRPC 请求命中拒绝或重定向规则时返回 HTTP 200 和 `grpc-status: 3`（INVALID_ARGUMENT）。

规范化路径中保留的有效转义统一使用大写十六进制。例如，配置为 `/files/a%3Ab` 的 Exact 规则现在也会命中 `/files/a%3ab`。在 `Normalized` 和 `Decoded` 下，它仍与 `/files/a:b` 不同。升级前请检查包含小写转义的正则表达式和 gRPC HTTP 模板。它们匹配逻辑路径，模式本身不会自动转成大写。原始路径和查询串保持原样。

## 原始路径匹配与按需拒绝编码字符

```yaml
spec:
  pathNormalization:
    matchPath: Raw
    forwardPath: Raw
    rejectEncodedCharacters: ["Null", Semicolon, Percent, QuestionMark, Hash]
```

只需列出要拒绝的字符。上面五项依次对应 `%00`、`%3B`、`%25`、`%3F`、`%23`。YAML 中请给 `"Null"` 加引号。名称不可重复。检查不区分十六进制大小写，仅在入口检查原始路径及路径参数，优先于重定向，不检查字面字符和查询串。例如只选择 `Semicolon` 时，`%3b` 被拒绝，`%253B` 放行。再选择 `Percent` 后，后者也会被拒绝。斜杠和反斜杠继续使用独立配置。

启用 `matchPath: Raw` 后，路由和 ACL 按 `/items//%41` 原样匹配，保留重复斜杠和编码。重写后按新路径的原始写法匹配。入口拒绝、重定向、Servlet 校验和 PathPrefix 的路径段边界规则仍然生效。Raw 匹配时，URLRewrite 和 RequestRedirect 替换前缀会保留原始后缀中的空路径段和编码。如果使用 `forwardPath: Normalized` 且其他设置保持默认，上游收到 `/items/A`。如需匹配和转发都保留原样，将两项都设为 `Raw`。如果后端将多种写法视为同一资源，请同步核对路由和 ACL。

## 编码字符与 Servlet 路径参数

```yaml
spec:
  pathNormalization:
    removeTrailingSlash: true
    matchPath: FullyDecoded
    pathParameters: Servlet
```

三项均可单独开启，修改已绑定的 EGC 即可热更新。例如请求 `/orders/a%3Fb;sid=7/?page=1`，路由和 ACL 使用 `/orders/a?b`，上游收到 `/orders/a%3Fb;sid=7?page=1`。第一个问号作为路径数据保留编码，查询串只有 `page=1`。匹配时 `%252F` 只解码成文本 `%2F`。若要让请求中的 `%2F` 表示分隔符，另设 `encodedSlash: Separator`。

`Servlet` 同时识别字面分号与 `%3B`。完成分隔符和点段处理后，如果剩余路径中有带参数的点段或带参数的非末尾空段，则返回 HTTP 400。启用前请确认后端选择资源时同样忽略路径参数。显式选择原始转发时，上游会收到入口路径，包括末尾斜杠。

## 匹配、鉴权与转发

例如请求 `/files//a%20b%5Cc;v=1?x=%2f`，仅将 `matchPath` 设为 `Decoded` 后，路由和 ACL 使用 `/files/a b\c;v=1`，上游收到 `/files/a%20b%5Cc;v=1?x=%2f`。Exact 和 PathPrefix 配置使用相同的策略，正则表达式本身保持不变。Gateway API 仍限制含 `//` 或 `%2F` 的字面匹配规则。

- `path` 和 `req.path` 表示当前逻辑路径，随重写更新，适合做访问控制。即使按原样匹配，当前 URI 仍使用转义后的规范化路径。
- `requestPath` 和 `req.request_path` 始终保留入口原始路径。`req.request_uri` 还包含入口原始查询串。
- 已完成的重写优先。其余情况依次采用 HTTPRoute 注解 `edgion.io/forward-raw-path`（包括显式 `"false"`）、外部跳转的原始路径保留设置、EGC 的 `forwardPath`。

**请核对上游如何解析路径。** 默认保留 `%2F`，反斜杠按普通字符处理。如果后端会把它们当作路径分隔符，应将对应选项设为 `Separator` 或 `Reject`。请结合应用实际的分号参数、原始路径转发及重复解码行为验证权限规则。

转发配置作用于主代理请求。即使关闭 `removeDotSegments`，AllEndpointStatus 等独立构造 URL 的插件仍可能通过其 HTTP 客户端消除点段。

## 升级说明

OIDC 状态 Cookie 使用浏览器收到的回调路径。配置校验会拒绝路径中含有字面分号或任意位置含有控制字符的 `redirectUri`。

先更新 EGC CRD，再应用新配置。启动新版 Gateway 前需要删除进程 YAML 中的旧 `path_normalization`，保留旧配置会导致启动失败。`reject_escaped_slashes: true` 对应两个编码字符选项均设为 `Reject`，`reject_invalid_percent_encoding` 对应 `rejectInvalidPercentEncoding`，`preserve_path_parameters` 对应 `Preserve` 或 `StripAll`，`forward_normalized_path` 对应 `Normalized` 或 `Raw`。

如需保留旧版对分隔符和路径参数的默认处理方式，请配置以下四项。

```yaml
spec:
  pathNormalization:
    encodedSlash: Separator
    encodedBackslash: Separator
    backslash: Separator
    pathParameters: StripAll
```

### Access Log 中的原始 URI 输出

访问日志的 `path` 使用当前匹配视图，不含查询串。Raw 模式保留当前路径的写法，重写后记录新路径。选择 Raw 不会自动开启入口字段 `request_uri`，两者都遵循日志脱敏配置。
若需要审计客户端原始完整 URI，开启 Gateway 侧 YAML 选项：

```yaml
access_log_options:
  includeRawUri: true
```

启用后 access log JSON 多一个字段 `request_uri`，值为客户端入口完整 raw URI（raw path + raw query）。详见 [Access Log](ops-guide/observability/access-log.md)。

**注意**：`access_log_sensitive.mode` 默认值为 `replace`，因此 `request_uri` 与 `path` 一样，在未修改该模式的情况下会渲染为 `***`。仅开启 `includeRawUri` 不再能得到可读的原始入口视图；详见 [access_log_sensitive](ops-guide/configuration/gateway-config.md#access_log_sensitive)。
