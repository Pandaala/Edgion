# ProxyRewrite 插件

> **🔌 Edgion 扩展**
> 
> ProxyRewrite 是 `EdgionPlugins` CRD 提供的请求重写插件，不属于标准 Gateway API。

## 什么是 ProxyRewrite？

ProxyRewrite 在将请求转发给上游服务之前，对请求进行重写，包括：

- **URI 重写**：修改请求路径
- **Host 重写**：修改 Host 请求头
- **Method 重写**：修改 HTTP 方法
- **Headers 修改**：添加、设置或删除请求头

## 快速开始

### 最简单的配置

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: my-proxy-rewrite
spec:
  requestPlugins:
    - type: ProxyRewrite
      config:
        uri: "/internal/api/v2"
```

---

## 配置参数

| 参数 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `uri` | String | 否 | 上游路径模板，优先于 `regexUri.replacement` |
| `regexUri` | Object | 否 | 匹配当前规范化路径，为模板提供捕获值 |
| `regexUri.pattern` | String | 配置 `regexUri` 时必填 | 正则表达式，即使配置了 `uri` 也会执行匹配 |
| `regexUri.replacement` | String | 配置 `regexUri` 时必填 | 仅在正则匹配且未配置 `uri` 时使用的路径模板 |
| `host` | String | 否 | 新的 Host 请求头值，可带 1–65535 的端口。方括号只能包围不带区域标识的 IPv6 地址，例如 `[2001:db8::1]:443`。不支持 IPvFuture。 |
| `hostFromHeader` | Object | 否 | 从唯一的请求头值读取 Host，与 `host` 互斥 |
| `hostFromHeader.name` | String | 是（配置 `hostFromHeader` 时） | 来源请求头名称，不区分大小写 |
| `hostFromHeader.allowRegex` | String | 是（配置 `hostFromHeader` 时） | 匹配完整值（含端口）的 Rust 正则白名单，1–4096 字节 |
| `method` | String | 否 | 新的 HTTP 方法：GET/POST/PUT/DELETE/PATCH/HEAD/OPTIONS 等 |
| `headers` | Object | 否 | 请求头修改操作 |
| `headers.add` | Array | 否 | 添加请求头（追加到已有值） |
| `headers.set` | Array | 否 | 设置请求头（覆盖已有值） |
| `headers.remove` | Array | 否 | 删除请求头 |
| `jsonBody` | Object | 否 | 结构化重写已缓冲的 JSON 请求 Body |
| `jsonBody.operations` | Array | 是（配置 `jsonBody` 时） | 按顺序执行的 RFC 6902 操作：`add`、`remove`、`replace`、`move`、`copy`、`test` |

### 配置校验

Edgion 在加载或更新配置时检查已启用的规则。

- `host` 填写主机名或 IP 地址，例如 `backend.internal` 或 `[::1]:8080`。可选端口的范围为 1–65535。请省略协议、用户信息和路径。
- 静态 `uri` 必须以 `/` 开头，可以包含查询串，例如 `/search?scope=all`。Edgion 也会检查模板固定部分中的空格、片段（如 `#section`）等错误。单独的 `$arg_` 没有参数名，会保留原文。
- 在 `uri` 模板中，只有 `$uri` 能提供开头的斜杠。查询参数、路径参数和正则捕获组中的 `/` 都会编码为 `%2F`，因此 Edgion 会拒绝 `$arg_prefix-v1/users`。可写成 `/v1/$arg_prefix/users`，保证路径始终以斜杠开头。变量为空时，后面的斜杠可以成为首字符，因此 `$arg_prefix/users` 能通过校验，但只有 `prefix` 缺失或为空时才会生成合法路径。
- `headers.add`、`headers.set` 和 `headers.remove` 中的名称必须是 1–256 字节的合法 HTTP 字段名。`add` 和 `set` 的值必须符合 HTTP 请求头值的语法，即使包含变量也不能带换行符。

如果校验失败，Controller 会将对应的 `EdgionPlugins` 资源标记为 `Accepted=False`。在默认策略下，Gateway 会在执行该资源配置的任何插件之前，拒绝所有进入其请求链的请求，即使请求按条件本应跳过 `ProxyRewrite`。普通 HTTP 请求会收到 HTTP 500。修正配置后，请求链即可恢复。

### 从请求头读取 Host

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: host-from-header
  namespace: default
spec:
  requestPlugins:
    - type: ProxyRewrite
      config:
        hostFromHeader:
          name: X-Backend-Host
          allowRegex: '(?:api|admin)\.internal\.example\.com(?::8080)?'
```

在同 namespace 的 HTTPRoute 中通过 `ExtensionRef` 引用 `host-from-header`。
请求携带 `X-Backend-Host: api.internal.example.com:8080` 时，后端收到
`Host: api.internal.example.com:8080`。固定 `host` 仍按字面量处理，动态取值使用 `hostFromHeader`。

- `name` 和 `allowRegex` 都是必填。正则在配置加载时预编译，编译内存有上限，强制匹配**完整值**，无需手写 `^`/`$`。默认区分大小写，可用 `(?i:...)` 忽略大小写。
- 来源缺失、为空、重复、多值、非文本、格式非法或不匹配时，在 URI、Body 和请求头改写前返回 `400`。逗号分隔的多个值也会被拒绝。非法正则作为配置错误处理。
- 独立于正则校验 Host 格式：允许 DNS 名称、IPv4、方括号 IPv6，以及可选的 `1..=65535` 端口；即使正则宽松，也拒绝 URL、路径、用户信息、空白和控制字符。值不做裁剪或规范化，包含端口的原始值必须匹配，总长度最多 260 字节。
- 与固定 `host` 互斥，也不能在同一插件中添加、设置或删除 `Host`。其他请求头仍可改写或删除，包括读取后的来源请求头。
- 读取的是插件执行时的值，可受前序插件影响。建议由可信前置代理写入，或使用精确的白名单，因为该值能选择后端虚拟主机。后续插件和后端 authority 策略仍可能覆盖 Host；这里限制的是本次改写，不是请求全链路的最终 Host 策略。
- 同步更新 HTTP/2 URI authority。后端选择、连接端口、TLS SNI 和证书校验保持现有职责；Host 中的端口不会改变实际连接端口。

### 变量说明

模板中可使用以下变量：

| 变量 | 说明 | 示例 |
|------|------|------|
| `$uri` | 本条规则重写前的当前规范化路径 | `/api/users` |
| `$arg_xxx` | 查询参数值 | `$arg_id` → 获取 `?id=123` 中的 `123` |
| `$1-$9` | `regexUri.pattern` 匹配成功后的捕获组，也可用于 `uri` 和请求头值 | `/users/$1` |
| `$xxx` | 路径参数（从 HTTPRoute 定义的 `/:xxx` 提取） | `$uid` |

当 `matchPath: FullyDecoded` 时，`regexUri.replacement` 将捕获值中的百分号视为数据。捕获值 `a%2Fb` 会输出 `a%252Fb`，包括分隔符策略保留的转义。需要保留原有转义和 Servlet 参数时，请使用表示规范化转发路径的 `$uri`。

在最后的命名路径参数替换步骤中，路径参数按完整名称替换：`$id` 和 `$id2` 相互独立，重复出现的变量都会替换。未定义的参数保持原样；值为空的参数替换为空字符串。参数值会进行 URL 编码，适用于 URI 和请求头。`$uri` 和 `$arg_` 变量由前面的步骤处理，此处的命名路径参数行为不改变它们的替换规则。

**注意**：查询参数（Query String）会自动保留，无需手动处理。

---

## 配置场景

### 1. 简单 URI 重写

将所有请求重定向到固定路径：

```yaml
config:
  uri: "/internal/api/v2"
```

**效果**：`/api/users` → `/internal/api/v2`

### 2. 使用 $uri 变量

给当前路径添加前缀和后缀。

```yaml
config:
  uri: "/prefix$uri/suffix"
```

**效果**：`/api/users` → `/prefix/api/users/suffix`

### 3. 使用查询参数变量

从查询参数中提取值构建新路径：

```yaml
config:
  uri: "/search/$arg_keyword/$arg_lang"
```

**效果**：`/search?keyword=hello&lang=en` → `/search/hello/en`

### 4. 正则表达式重写

使用正则匹配和捕获组：

```yaml
config:
  regexUri:
    pattern: "^/api/v1/users/(\\d+)/profile"
    replacement: "/user-service/$1"
```

**效果**：`/api/v1/users/123/profile` → `/user-service/123`

### 5. 多捕获组

```yaml
config:
  regexUri:
    pattern: "^/api/(\\w+)/(\\d+)"
    replacement: "/internal/$1/id/$2"
```

**效果**：`/api/users/456` → `/internal/users/id/456`

### 关于 `ProxyRewriteRegex` 模式的说明

> **说明**：**不存在独立的 `ProxyRewriteRegex` 插件类型**。正则 URI 重写是单一 `ProxyRewrite` 插件（`type: ProxyRewrite`）的 `regexUri` 模式。上面场景 4 和场景 5 展示的捕获组重写，即为所谓的"ProxyRewriteRegex"行为。静态路径请使用 `uri` 字段，需要捕获当前路径片段时请使用 `regexUri` 字段（含 `pattern` + `replacement`）。

如果只想在正则匹配时重写路径，请省略 `uri`。匹配失败时路径保持不变。两个字段同时配置的示例见下文“URI 与 regexUri 优先级”。

```yaml
# 捕获并重塑路径，同时注入标记头
config:
  regexUri:
    pattern: "^/api/v[0-9]+/users/([0-9]+)/profile$"
    replacement: "/internal/profile/$1"
  headers:
    set:
      - name: X-Rewritten-By
        value: "edgion"
```

**效果**：`/api/v2/users/42/profile` → `/internal/profile/42`（原始查询字符串自动保留）。

### 6. Host 重写

修改请求的 Host 头：

```yaml
config:
  host: "backend.internal.svc"
```

### 7. Method 重写

将 GET 请求转换为 POST：

```yaml
config:
  method: "POST"
```

### 8. Headers 添加

追加新的请求头（不覆盖已有值）：

```yaml
config:
  headers:
    add:
      - name: X-Gateway
        value: "edgion"
      - name: X-Request-Source
        value: "external"
```

### 9. Headers 设置

设置请求头（覆盖已有值）：

```yaml
config:
  headers:
    set:
      - name: X-Api-Version
        value: "v2"
      - name: X-Original-Path
        value: "$uri"
```

### 10. Headers 删除

移除指定的请求头：

```yaml
config:
  headers:
    remove:
      - X-Debug
      - X-Internal-Token
```

### 11. 路径参数提取

当 HTTPRoute 使用路径参数模式时：

**HTTPRoute 配置**：
```yaml
rules:
  - matches:
      - path:
          type: PathPrefix
          value: /api/:uid/profile
```

**ProxyRewrite 配置**：
```yaml
config:
  uri: "/user-service/$uid/data"
  headers:
    set:
      - name: X-User-Id
        value: "$uid"
```

**效果**：`/api/123/profile` → `/user-service/123/data`，同时设置 `X-User-Id: 123`

### 12. 综合配置

结合多种重写功能：

```yaml
config:
  uri: "/internal$uri"
  host: "backend.internal.svc"
  method: "POST"
  headers:
    add:
      - name: X-Gateway
        value: "edgion"
    set:
      - name: X-Original-Path
        value: "$uri"
      - name: X-Request-Id
        value: "req-12345"
    remove:
      - X-Debug
```

---

## 执行顺序

当同时配置多个重写操作时，执行顺序为：

1. **JSON Body 操作**（严格按列表顺序）
2. **URI 重写**（`uri` 或 `regexUri`）
3. **Host 重写**
4. **Method 重写**
5. **Headers 修改**（add → set → remove）

---

## 注意事项

### JSON Body 重写

`jsonBody` 会启用请求 Body 缓冲，并以一个原子事务按顺序执行 RFC 6902
JSON Patch。`path` 和 `from` 使用 RFC 6901 JSON Pointer；空字符串 `""`
表示文档根。只有全部操作成功后，新 Body 才会发布，后续操作失败不会暴露前面
已经执行的局部修改。
操作配置采用严格模式：未知字段会在配置校验时被拒绝，而不是像通用 JSON Patch
文档那样被忽略。

```yaml
config:
  jsonBody:
    operations:
      - op: test
        path: /version
        value: 1
      - op: remove
        path: /credentials/password
      - op: replace
        path: /profile/tier
        value: premium
      - op: add
        path: /enabled
        value: true
      - op: copy
        from: /profile
        path: /profileSnapshot
      - op: move
        from: /legacyName
        path: /name
```

`add`、`replace` 和 `test` 必须且只能配置以下一个字段：

- `value`：JSON 字面量，显式 `null` 也受支持。
- `valueTemplate`：共享 `${type:name}` 模板。渲染结果始终作为一个 JSON
  字符串写入，不会被解析成 JSON 片段，也不会再次展开模板。模板来源缺失时请求
  返回 `400`。无法取得（为空）的 `remoteIp` 按缺失处理；已存在但内容为空的
  命名变量仍可写入空字符串。禁止引用 Secret。

数值型 `value` 遵循 Kubernetes/serde_json 解码后的数值模型。如果业务合同要求
保留原始十进制写法，或需要超出该模型的精度，请将它编码为 JSON 字符串。

```yaml
jsonBody:
  operations:
    - op: add
      path: /tenant
      valueTemplate: "${header:X-Tenant}"
```

操作数量最多 64 个，序列化后的操作计划最多 64 KiB；单个 Pointer 最多
4 KiB、64 个 token。输入和输出 Body 默认限制为 64 KiB，可通过条目级
`body.maxBodySize` 同时提高，但固定上限为 1 MiB。JSON 深度、节点数量和修改
工作量也都有硬限制；单个 JSON 数字的文本表示最多为 4 KiB。

配置 `jsonBody` 时，条目级 `body` 策略必须具备确定性：
不支持 `body.conditions`，`body.onReadFailure` 必须省略或设为
`failClose`。配置校验会拒绝 `failOpen`，因为结构化重写失败后继续转发原始
Body 会使已配置的修改变成可选行为。

只接受唯一的 `application/json` 或具体的 `application/*+json`
Content-Type；charset 如存在必须为 UTF-8，Content-Encoding 必须缺省或为
`identity`。非法 JSON、重复对象键、操作失败、`test` 失败或模板值缺失返回
`400`；不支持的媒体类型返回 `415`；输入或输出超限返回 `413`。

重写保证解析后的 JSON 语义，不保留原始空白、对象键顺序或数字原始文本表示。
数字采用标准 `serde_json` 模型，`test` 会将 `1` 和 `1.0` 等常见的解析后等价值
视为相等。模板读取 URI、Host、Method 和 Header 重写之前的请求状态。

### 1. URI 与 regexUri 优先级

同时配置两个字段时，**路径模板由 `uri` 决定**。Edgion 仍会校验 `regexUri.pattern`，并用它匹配当前规范化路径，其中包含前序插件的改写结果。匹配得到的捕获值可用于 `uri` 和请求头值。此时仍需填写 `regexUri.replacement`，但 Edgion 会跳过该模板。

```yaml
config:
  uri: "/new/$1"
  regexUri:
    pattern: "^/api/([0-9]+)$"
    replacement: "/alt/$1"
  headers:
    set:
      - name: X-Item
        value: "$1"
```

| 请求路径 | 上游路径 | 上游 `X-Item` |
|---|---|---|
| `/api/42` | `/new/42` | `42` |
| `/api/abc` | `/new/$1` | `$1` |

正则未匹配时，两个模板中的 `$1` 都会保留原文。

### 2. Host 字段冲突

不要同时在 `host` 字段和 `headers.set` 中设置 Host 头，会导致配置验证失败：

```yaml
# ❌ 错误配置
config:
  host: "backend.svc"
  headers:
    set:
      - name: Host
        value: "other.svc"

# ✅ 正确配置
config:
  host: "backend.svc"
```

### 3. 查询参数自动保留

URI 重写后，原始请求的查询参数会自动追加：

```yaml
config:
  uri: "/new/path"
```

**效果**：`/old/path?foo=bar&baz=qux` → `/new/path?foo=bar&baz=qux`

### 4. 变量 URL 编码

当 `$arg_xxx` 变量用于 URI 路径时，特殊字符会自动进行 URL 编码（RFC 3986）：

```yaml
config:
  uri: "/search/$arg_keyword"
```

**效果**：`/search?keyword=hello world` → `/search/hello%20world`

### 5. 未匹配的路径参数

如果 `$name` 变量在路由中未定义，变量会保持原样不替换：

```yaml
config:
  uri: "/api/$unknown/data"
```

**效果**：`/test` → `/api/$unknown/data`（变量未替换）

---

## 完整示例

### HTTPRoute + EdgionPlugins 配置

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-route
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  hostnames:
    - "api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/v1
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: api-rewrite
      backendRefs:
        - name: backend-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: api-rewrite
  namespace: production
spec:
  requestPlugins:
    - type: ProxyRewrite
      config:
        # URI 重写：v1 → v2
        regexUri:
          pattern: "^/api/v1/(.*)"
          replacement: "/api/v2/$1"
        
        # 设置内部 Host
        host: "internal-api.default.svc"
        
        # 添加网关标识
        headers:
          add:
            - name: X-Gateway
              value: "edgion"
          set:
            - name: X-Api-Version
              value: "v2"
            - name: X-Original-Uri
              value: "$uri"
          remove:
            - X-Debug
```

### 测试

```bash
# 原始请求
curl -H "X-Debug: true" "https://api.example.com/api/v1/users/123?detail=true"

# 实际转发到上游的请求：
# - URI: /api/v2/users/123?detail=true
# - Host: internal-api.default.svc
# - Headers:
#   - X-Gateway: edgion (新增)
#   - X-Api-Version: v2 (设置)
#   - X-Original-Uri: /api/v1/users/123 (设置)
#   - X-Debug: (已删除)
```

---

## 与其他插件配合

### 与 BasicAuth 配合

先认证，再重写：

```yaml
spec:
  requestPlugins:
    - type: BasicAuth
      config:
        secretGroups:
          - name: default
            secretRefs:
              - name: api-users
    - type: ProxyRewrite
      config:
        uri: "/internal$uri"
        headers:
          set:
            - name: X-Authenticated
              value: "true"
```

### 与 CORS 配合

先处理跨域，再重写：

```yaml
spec:
  requestPlugins:
    - type: Cors
      config:
        allowOrigins: "https://app.example.com"
        allowMethods: "GET,POST,PUT,DELETE"
    - type: ProxyRewrite
      config:
        host: "backend.internal.svc"
```

---

## 故障排除

### 问题 1：URI 重写不生效

**检查**：
1. 确认 `uri` 或 `regexUri` 配置正确
2. 如果使用 `regexUri`，确认正则表达式能匹配请求路径
3. 查看网关日志中的重写记录

### 问题 2：变量未替换

**检查**：
1. `$arg_xxx`：确认查询参数存在（区分大小写）
2. `$name`：确认 HTTPRoute 中定义了对应的路径参数 `/:name`
3. `$1-$9`：确认正则表达式包含对应数量的捕获组

### 问题 3：配置验证失败

**常见原因**：
1. `host` 字段与 `headers.set` 中的 Host 冲突
2. `regexUri.pattern` 正则语法错误
3. 固定 Host、URI 或请求头未通过[配置校验](#配置校验)

查看对应 `EdgionPlugins` 资源的 `Accepted=False` 条件中的错误消息。修正提示的字段后，确认更新后的 `Accepted` 恢复为 `True`。

---

## 性能说明

- **正则预编译**：`regexUri.pattern` 在配置加载时预编译，运行时无额外开销
- **变量解析**：按需解析，未使用的变量不会被处理
- **路径参数提取**：在路由匹配时提取并缓存，后续重写仍使用匹配时的参数值

---

## 相关链接

- [ResponseRewrite](./response-rewrite.md) — 响应重写
- [URL Rewrite](../gateway-api/url-rewrite.md) — Gateway API 标准 URL 重写
