# OpenID Connect 插件

> **🔌 Edgion 扩展**
> 
> OpenidConnect 是 `EdgionPlugins` CRD 提供的 OIDC/OAuth2 认证插件，不属于标准 Gateway API。

> ⚠️ **升级前请检查身份提供方的地址。** 现在默认要求 HTTPS。请将配置和发现文档中的 HTTP 地址改为 HTTPS。如果发现地址使用非标准路径，或身份提供方声明的签发者与推导值不同，请设置 `discoveryIssuer`。

`OpenidConnect` 是请求阶段认证插件，用于在请求进入 upstream 前完成 OIDC/OAuth2 认证。

## 已实现能力

- Bearer Token 验证（JWKS、本地 JWT 验签、Introspection）
- Authorization Code Flow（含可选 PKCE）
- State/Nonce 校验
- Session Cookie 管理（AES-256-GCM 加密）
- 无状态会话：加密 Cookie 携带 access、refresh 和 ID token，任意 Gateway 副本或插件 generation 都能直接服务会话（无需会话粘滞）
- 大令牌的会话 Cookie 分片
- Token 刷新与 singleflight 并发控制
- 登出（本地清理、可选调用 revoke、可选 end_session 重定向）
- Claims 映射到 Header（dot-notation、注入防护、大小限制）

## 配置参数

### 基础参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `discovery` | String | —（必填） | OIDC 发现文档的绝对 URL，默认要求 HTTPS |
| `discoveryIssuer` | String | 从 `discovery` 推导 | 发现文档中预期的 `issuer`，必须是无查询参数和片段的绝对 URL |
| `allowInsecureHttp` | Boolean | `false` | 设为 `true` 才允许身份提供方使用明文 HTTP。仅建议在隔离测试环境中开启 |
| `clientId` | String | —（必填） | OAuth2 Client ID |
| `clientSecretRef` | Object | 无 | 引用包含 client secret 的 K8s Secret |
| `bearerOnly` | Boolean | `false` | 仅验证 Bearer Token，不启用浏览器登录流程 |
| `unauthAction` | Enum | `Auth` | 未认证时行为。可选值：`Auth`（触发登录流） | `Deny`（返回 401） | `Pass`（放行） |
| `scope` | String | `"openid"` | OIDC 请求的 scope |
| `requiredScopes` | Array\<String\> | 无 | 必需的 scope 列表，token 中缺少则拒绝。**仅在 `bearerOnly: true` 时强制校验**（见下方说明） |
| `realm` | String | `"edgion"` | `WWW-Authenticate` 响应头中的 realm 值; [字符规则](../http-route/filters/edgion-plugins/README.md#authentication-realm) |

> **关于 `requiredScopes` 的说明：** scope 强制校验仅在 bearer-only 模式
> （`bearerOnly: true`）下生效。在默认的 session/登录模式（`bearerOnly: false`，包括
> `unauthAction: Auth`）下，`requiredScopes` 在配置时会被接受，但运行时**不会**强制校验——
> 任何已认证用户都会通过，与 token 携带的 scope 无关。如需按 scope 限制访问，请将
> `bearerOnly` 设为 `true`。

### 发现文档与签发者校验

默认情况下，`discovery`、`discoveryIssuer`、`introspectionEndpoint` 以及发现文档中所有非空的授权、JWKS、令牌、用户信息、内省、撤销和注销端点都必须使用绝对 HTTPS URL。即使当前模式不使用某个端点，Gateway 也会在缓存前检查它。任何一项不合规，Gateway 都会拒绝整份文档。

省略 `discoveryIssuer` 时，Gateway 从 `discovery` 原文中去掉末尾的 `/.well-known/openid-configuration`，得到预期签发者。如果没有该后缀，必须显式设置 `discoveryIssuer`。文档中的 `issuer` 必须与预期值完全一致，包括末尾的斜杠。令牌校验参数 `issuers` 不会改变这项检查。

以下示例通过集群内部的 Service 获取文档，并校验文档声明的外部签发者。

> ⚠️ **仅供隔离测试使用**。HTTP 可能暴露客户端密钥和令牌，也无法防止发现文档或验签公钥在传输中被篡改。开启 `allowInsecureHttp` 后，签发者校验、出站访问限制和 HTTPS 的 TLS 策略仍然生效。

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: oidc-internal
  namespace: edgion-test
spec:
  requestPlugins:
    - type: OpenidConnect
      config:
        discovery: "http://idp.edgion-test.svc.cluster.local/realms/demo/.well-known/openid-configuration"
        discoveryIssuer: "https://idp.example.com/realms/demo"
        allowInsecureHttp: true
        clientId: "my-api"
        bearerOnly: true
        verificationMode: JwksOnly
        unauthAction: Deny
```

### 认证流程参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `usePkce` | Boolean | `false` | 是否启用 PKCE（Proof Key for Code Exchange）。**生产部署强烈推荐 `true`**，详见[安全开关推荐配置](#安全开关推荐配置) |
| `useNonce` | Boolean | `false` | 是否在认证请求中包含 nonce。**生产部署强烈推荐 `true`**，详见[安全开关推荐配置](#安全开关推荐配置) |
| `redirectUri` | String | 无 | 自定义回调 URI，须为绝对路径或绝对 URL。路径形式使用请求的 authority（保留显式端口）和监听器的实际 TLS 状态，支持 HTTP/1.1 `Host` 和 HTTP/2 `:authority`。`X-Forwarded-Host` 和 `X-Forwarded-Proto` 均被忽略。公开 origin 不同时请使用绝对 URL，包括 TLS 在网关前终止的场景 |
| `authorizationParams` | Object | 无 | 附加到授权请求的额外参数（不可包含保留键如 `response_type`、`client_id` 等） |
| `revokeTokensOnLogout` | Boolean | `false` | 登出时是否调用 Token Revocation 端点 |
| `logoutPath` | String | `"/logout"` | 触发登出的路径，须以 `/` 开头 |
| `postLogoutRedirectUri` | String | 无 | 登出后重定向 URI。路径形式与 `redirectUri` 一样使用请求的 authority 和监听器 TLS 状态。公开 origin 不同时请使用绝对 URL，包括 TLS 在网关前终止的场景 |

使用路径形式的重定向地址时，请求 authority 中的方括号只能包围不带区域标识的 IPv6 地址，例如
`[2001:db8::1]:8443`。不支持 IPvFuture。若 authority 无效，插件无法生成登录回调地址，
也会在身份提供商的登出 URL 中省略 `post_logout_redirect_uri`。配置为绝对 URL 的重定向地址不依赖请求 authority。

### Session 参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `sessionSecretRef` | Object | 无 | 引用包含 session 加密密钥的 K8s Secret（`unauthAction=Auth` 时必填） |
| `sessionCookieName` | String | `"edgion_oidc_session"` | Session Cookie 名称。该 Cookie、其分片 Cookie（`<name>_chunks`、`<name>_0` .. `<name>_15`）与 `edgion_oidc_state` 由 Gateway 持有，代理到上游前始终从请求中移除；其他应用 Cookie 保持不变。 |
| `sessionLifetime` | Integer | `3600` | 登录时固定、由 Gateway 强制执行的会话绝对有效期（秒） |
| `sessionCookieSameSite` | String | `"Lax"` | Cookie SameSite 属性。可选值：`Strict` | `Lax` | `None` |
| `sessionCookieHttpOnly` | Boolean | `true` | Cookie HttpOnly 属性 |
| `sessionCookieSecure` | Boolean | `true` | Cookie Secure 属性（`SameSite=None` 时必须为 `true`） |
| `maxSessionCookieBytes` | Integer | `3800` | 单条会话 `Set-Cookie`（单个 Cookie 或每个分片 Cookie）的最大字节数 |
| `maxSessionCookieChunks` | Integer | `8` | 单个会话最多使用的分片 Cookie 数（`1`–`16`；`1` 表示不分片）。`maxSessionCookieBytes` × `maxSessionCookieChunks` 不得超过 `32768` |
| `renewAccessTokenOnExpiry` | Boolean | `true` | Access Token 过期时是否自动刷新 |
| `accessTokenExpiresLeeway` | Integer | `0` | 在 access token 过期前多少秒刷新（不超过有效期的一半）；也是刷新进行中时仍可使用刚过期令牌的时长 |

会话到达经过认证保护的截止时间即失效，即使保留的 Cookie 含有可用的刷新令牌，
或其中的访问令牌仍然有效。刷新令牌不会延长会话截止时间；刷新后的 Cookie
仅以会话剩余时间设置 `Max-Age`。访问令牌过期和会话过期分别判断。
有效期为零或截止时间计算溢出时，不能建立会话。

修改 `sessionLifetime` 仅影响新的登录。已有会话保留原截止时间，因此延长配置
不会让过期 Cookie 恢复有效，缩短配置也不会立即终止已有会话。过期后按照
`unauthAction` 处理：`Deny` 返回 401，`Auth` 重新发起登录，`Pass` 则不以该会话
认证身份并继续处理。若 IdP 仍保有登录状态，重新登录可能无需再次输入密码。

各 Gateway 的时钟必须同步：未来的签发时间会被拒绝，令牌的时钟偏差或宽限配置
不会延长会话截止时间。异步校验或刷新完成后，接受会话前会再次检查有效期。
该机制不会主动断开已经通过认证的流。退出登录仍可清理过期会话，并使用其中的
令牌执行配置的登出或撤销流程。Bearer 认证独立于会话截止时间。

引入服务端截止时间之前签发的 Cookie 缺少必填截止时间，升级后需要重新登录。
只有完成 Gateway 实例升级后才能依赖服务端过期限制；旧二进制不会执行该限制。

### 无状态会话与 Cookie 分片

会话 Cookie 就是完整的会话：其中包含 access token、（如签发）refresh token 与 ID token、
刷新时间点和绝对截止时间，并以 AES-256-GCM 封装。Gateway 不保存任何按副本划分的会话状态，
因此请求落到任意副本、Gateway 重启或 EdgionPlugins 更新之后，都能直接认证，无需刷新令牌。
令牌校验本身不变：冷启动的副本仍会拉取 discovery/JWKS，introspection 结果按副本缓存。
修改 `sessionSecretRef` 仍会使已有会话失效。

封装后的值放不进一个 `maxSessionCookieBytes` 大小的 Cookie 时，会拆分为
`<name>_0` .. `<name>_{N-1}`，并额外写入保存 `N` 的 `<name>_chunks` Cookie（与 Envoy OAuth2
过滤器的命名一致）。每次写入都会让另一种形态的 Cookie 过期；登出会让单个 Cookie 与全部分片位过期。
分片不完整或无效，或同时带有分片与单个 Cookie 时，请求按未认证处理（不会回退到另一种形态）。
登录时会话超过 `maxSessionCookieChunks` 个 Cookie，会返回 `Session cookie exceeds configured size limit`；
刷新后的会话放不下时，Gateway 记录 `session cookie too large` 并结束会话（当前请求仍继续），
而不是保留一个 refresh token 可能已被轮换的旧 Cookie。

刷新需要 `renewAccessTokenOnExpiry: true` 且存在 refresh token。access token 被判定过期、
Cookie 中没有 access token，或到达刷新时间点时触发刷新。刷新时间点为 `expires_in` 减去
`clockSkewSeconds` 与 `accessTokenExpiresLeeway` 中的较大者，且提前量不超过有效期的一半；
身份提供方未返回 `expires_in` 或返回 `0` 时按 300 秒计。通过 introspection 校验的不透明令牌依赖该刷新时间点。
同一副本上的并发请求共享一次刷新；不同副本同时刷新同一个已过期会话时可能各自调用 token 端点，
启用严格 refresh token 重用检测的身份提供方可能将其视为重用。

运维与安全说明：

- 建议使用带 `__Host-` 前缀的 `sessionCookieName`（例如 `__Host-edgion_oidc_session`，
  配合默认的 `sessionCookieSecure: true`）。分片名会继承该前缀，浏览器因此会拒绝非安全来源
  或兄弟子域写入分片 Cookie。
- 登出只会让浏览器中的 Cookie 过期。登出前被复制的 Cookie 带有 refresh token，在默认配置下
  会持续认证（必要时自动刷新），直到会话绝对截止时间（`sessionLifetime`）。请开启
  `revokeTokensOnLogout`，在登出时撤销 refresh token；本地（JWKS）校验时当前 access token
  仍可用到过期为止，若要求被撤销的令牌立即失效，还应使用基于 introspection 的校验。
- 无状态会话之前签发的 Cookie 不含 access token：只有在存在 refresh token 且
  `renewAccessTokenOnExpiry: true` 时才能通过刷新继续认证，否则需要重新登录。
- 默认预算（3800 × 8 字节）使 Cookie 请求头远低于下游 HTTP/2 头部列表上限（64 KiB）。
  令牌较大时，前置代理或 CDN 可能需要调大请求与响应头缓冲（例如 nginx 的
  `large_client_header_buffers` 和 `proxy_buffer_size`）。
- 名为 `<sessionCookieName>_chunks` 或 `<sessionCookieName>_0` .. `_15` 的应用 Cookie
  会被视为 Gateway 所有并被剥离；请选择不会与之冲突的 `sessionCookieName`。
  修改 `sessionCookieName` 后，旧 Cookie 会遗留到过期为止；旧名称不再被剥离，这些封装后的
  Cookie 在此期间会被转发到上游。
- 调小 `maxSessionCookieBytes` 可能使已有分片会话失效（重组后大小超过新值的 16 倍）。

### Token 验证参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `verificationMode` | Enum | `Auto` | 验证模式。可选值：`Auto` | `JwksOnly` | `IntrospectionOnly` |
| `tokenSigningAlg` | String | 无 | 指定 Token 签名算法（不可为 `none`） |
| `allowedSigningAlgs` | Array\<String\> | 无 | 允许的签名算法列表（不可包含 `none`） |
| `useJwks` | Boolean | `true` | 是否使用 JWKS 进行本地验证 |
| `tls.verify` | Boolean | 继承 `outboundTls.verify`（默认 `true`） | 控制 HTTPS 的证书校验。设为 `false` 可跳过证书校验，但不会允许 HTTP。对于使用私有 CA 的 IdP，请配合 `tls.validation.caCertificateRefs`（Secret/ConfigMap 引用列表，含 `ca.crt` 键）或 `tls.validation.wellKnownCACertificates: System` 使用；`tls.validation.subjectAltNames` 会增加 SAN 固定并强制进行完整证书验证。如需对 IdP 进行 mTLS 连接，请配合 `tls.clientCertificateRef`（含 `tls.crt`/`tls.key` 的 Secret）。已声明的 TLS 材料如果未解析、只解析了一部分或格式错误，OIDC 插件构建会失败，受影响路由将 fail-close；系统绝不会回退到忽略声明策略的客户端。内联 CA（`caCert`）已不再支持。注意：上表「基础参数」中的 `clientSecretRef` 是 OAuth2 客户端密钥，与 TLS 配置无关。 |
| `issuers` | Array\<String\> | 无 | 令牌 `iss` 的允许列表。省略时使用发现文档的签发者，空列表关闭令牌的签发者校验 |
| `audiences` | Array\<String\> | 无 | 允许的 audience 列表 |
| `clockSkewSeconds` | Integer | `120` | 时钟偏差容差（秒） |
| `jwksCacheTtl` | Integer | `300` | JWKS 缓存 TTL（秒），取值范围 1～31536000（一年） |
| `jwksMinRefreshInterval` | Integer | `10` | JWKS 最小刷新间隔（秒），取值范围 1～31536000（一年） |
| `introspectionEndpoint` | String | 无 | 自定义令牌内省端点的绝对 URL，默认要求 HTTPS |
| `introspectionEndpointAuthMethod` | Enum | `client_secret_basic` | Introspection 端点认证方式。可选值：`client_secret_basic` | `client_secret_post` |
| `introspectionCacheTtl` | Integer | `0` | Introspection 结果缓存 TTL（秒），`0` 禁用 |
| `tokenEndpointAuthMethod` | Enum | `client_secret_basic` | Token 端点认证方式。可选值：`client_secret_basic` | `client_secret_post` |

discovery 拉取失败会记住 5 秒，并发或紧随其后的请求复用同一次失败，而不会再次访问身份提供方。该窗口结束后下一次调用会重试；成功的文档会替换失败状态，并在该插件 generation 的生命周期内保持缓存。该间隔不可配置。

### 内存缓存限制

只有 positive introspection 结果使用 TinyUFO/S3-FIFO：

```yaml
introspection:
  tinyUfoTtlCache:
    maxEntries: 2048
    maxLogicalBytes: 8MiB
```

该配置继承 Gateway 的 `tiny_ufo_ttl_cache` 默认值。覆盖时必须同时设置两个字段；
省略两个字段则继承进程默认值。字节字段表示单个缓存实例的总逻辑记录权重预算，
并非精确 RSS 上限。不存在 access token 缓存：会话 Cookie 自身携带 access token。
让并发请求共享一次刷新的短期（5 秒）刷新结果缓存使用 Gateway 的 `lru_cache` 默认值。
Discovery/JWKS 继续使用专用 snapshot provider；refresh singleflight registry 也相互独立。

### Header 转发参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `setAccessTokenHeader` | Boolean | `false` | 是否将 Access Token 传给上游 |
| `setIdTokenHeader` | Boolean | `false` | 是否将 ID Token 传给上游 |
| `setUserinfoHeader` | Boolean | `false` | 是否将 Userinfo 传给上游 |
| `accessTokenInAuthorizationHeader` | Boolean | `false` | 是否将 Access Token 写入上游的 `Authorization: Bearer` 头 |
| `claimsToHeaders` | Object | 无 | Claims 到 Header 的映射（支持 dot-notation，如 `user.name`） |
| `storeClaimsInCtx` | Boolean | `false` | 是否将 Claims 存入上下文变量 `oidc_claims`（供下游插件读取；已从访问日志中排除，claims 不会被持久化） |
| `maxHeaderValueBytes` | Integer | `4096` | 单个映射 Header 值的最大字节数 |
| `maxTotalHeaderBytes` | Integer | `16384` | 所有映射 Header 的总最大字节数 |

认证成功后，网关先清除所有 `claimsToHeaders` 配置的目标请求头，再生成上游请求头。声明缺失、为空、类型不支持、不安全或超限时，目标头保持不存在。即使固定令牌输出耗尽总请求头预算，也必须执行清理；清理失败返回 `401`（见下文），不转发上游。此规则不扩展到跳过或禁用插件的路径。

`claimsToHeaders` 的目标不能是 `Host` 或报文分帧/逐跳头（`Content-Length`、`Transfer-Encoding`、`TE`、`Trailer`、`Expect`、`Connection`、`Keep-Alive`、`Proxy-Connection`、`Upgrade`）（不区分大小写）；配置校验会拒绝它们：HTTP/2 的 `:authority` 可能在协议转换时重新生成 `Host`，而目标头在每次请求都会被清除，会改变请求的报文分帧。请使用 `X-Tenant` 等专用身份头。

### 安全参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `hideCredentials` | Boolean | `false` | 认证成功后是否移除客户端原始 `Authorization` 头。此开关不控制会话/状态 Cookie；Gateway 自有 Cookie 在代理前始终剥离。 |
| `authFailureDelayMs` | Integer | `0` | 认证失败响应前额外等待 0–5000 毫秒。省略或设为 `0` 时不等待，超过上限的配置无效。 |

### 网络参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `timeout` | Integer | `3` | OIDC Provider 请求超时（秒） |

令牌交换、令牌刷新和 introspection 响应体具有固定的 **1 MiB（1,048,576 字节）**
上限，计入 JSON 空白字符。读取过程中会执行限制，包括分块传输响应。
超限、读取失败或 JSON 无效都会使本次交互失败，不会将截断内容作为凭证使用。
这些失败作为上游错误返回客户端时，使用不包含提供方详情的 **502 Bad Gateway**。
现有会话刷新回退和 `unauthAction` 行为仍然适用。Auto 模式下，JWT 格式无效后
回退 introspection 仍失败时，保持原有的 401 拒绝结果。此上限不可配置。

---

### 已配置的投影头

插件执行时，先删除全部配置的投影目标头，再进行有界 claim/载荷投影。
缺失、空值、不支持类型、非法字符或超限值使目标头保持不存在；
总预算耗尽后的目标头同样不会残留客户端值。删除或投影写入失败在 `authFailureDelayMs` 之后返回
`401 Unauthorized - Authentication required`，记录诊断码 `AuthHeaderMutationRejected`，不转发请求。
未认证的 `Pass` 放行也会清理配置目标。启用的固定输出头（`X-Access-Token`、`X-ID-Token`、`X-Userinfo`，
以及 session cookie 模式下开启 `accessTokenInAuthorizationHeader` 时的 `Authorization`）在每条放行路径上
写入前先删除，因此超限的值、或不是合法 HTTP 请求头文本的值（例如含控制字符）会被跳过，该头保持为空，而不是留下客户端自带的副本——
跳过不算失败，不会拒绝请求；bearer 模式下保留已验证的客户端 `Authorization`。`hideCredentials` 删除失败也同样处理。
`AuthHeaderMutationRejected` 是访问日志诊断码（`diagnostics` 数组中的 `error` 条目），不是指标，单次出现本身也不是告警条件；
该码与其他鉴权插件共用，在那些插件中客户端可以触发它（把被隐藏的查询参数凭证发到查询串已封存的 gRPC-JSON 转码路由）。请通过基于日志的告警按其速率告警。
未配置的头不受影响；插件禁用或条件跳过时不会执行清理，这些路径不保证身份头可信。

## 安全开关推荐配置

Edgion 的 `usePkce` / `useNonce` 两个开关默认为 `false`，与 Kong、APISIX、Envoy 等同类网关的默认行为一致（OIDC 规范对授权码流将二者定义为 OPTIONAL）。**但在生产部署中，强烈建议两者都设为 `true`**——它们提供的是 OIDC 授权码流的纵深防御，开销可忽略，主流 IdP（Keycloak、Auth0、Okta、Google、Azure AD 等）均原生支持。

### `useNonce: true`（防 ID Token 重放与跨会话注入）

- **缓解威胁**：攻击者从自己合法 OIDC 会话获取 ID Token，设法注入到受害者的 callback 流中绑定身份；或同一 Token 被多次回放
- **工作原理**：Edgion 在 `/authorize` 请求中带一个随机 `nonce`，存入签名的 state cookie；callback 拿到 ID Token 后校验 `nonce` claim 必须匹配
- **为何 Edgion 代码路径下威胁已被部分缓解**：授权码流 + 服务器侧 token exchange 让 ID Token 不经过浏览器，`state` 校验挡住了经典 CSRF；nonce 作为防御深化仍然有价值（防 IdP 侧重放、多客户端 token 混用等边缘场景）
- **启用代价**：IdP 必须把 nonce 回写到 ID Token 的 `nonce` claim。主流 IdP 自动支持；非标准 / 老旧 IdP 可能不支持——需先在测试环境验证

### `usePkce: true`（防授权码拦截）

- **缓解威胁**：公共客户端场景（SPA / 原生 App），授权码在 redirect_uri 上途中被第三方应用拦截并用于换取 Token
- **工作原理**：Edgion 在 `/authorize` 请求带 `code_challenge`（SHA-256(code_verifier)），callback 换 token 时带 `code_verifier`；IdP 验证二者绑定
- **适用范围**：即便 Edgion 是"机密客户端"（有 client_secret），启用 PKCE 仍是 OAuth 2.1 最佳实践，且对 IdP 是无感的额外绑定
- **启用代价**：IdP 必须支持 PKCE（RFC 7636）。主流 IdP 默认支持

### 推荐的最小生产配置

```yaml
config:
  usePkce: true      # 必开
  useNonce: true     # 必开
  sessionCookieSecure: true      # 默认已 true，保持
  sessionCookieSameSite: "Lax"   # 默认已 Lax，根据跨站需求可调
  tls:
    verify: true
  verificationMode: Auto
```

### 何时可以不启用？

- **封闭内部环境 + bearer only 模式**（无 browser 交互、无 code flow）：`useNonce` / `usePkce` 不起作用，可保持 `false`
- **IdP 不支持 nonce / PKCE 且无法替换**（罕见）：保留 `false`，但必须通过其他方式弥补（如严格的 `sessionCookieSameSite=Strict` + IdP 侧的 referrer 校验）

---

## 快速开始

### 最小配置示例（Bearer Only）

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: oidc-api
  namespace: production
spec:
  requestPlugins:
    - type: OpenidConnect
      config:
        discovery: "https://idp.example.com/.well-known/openid-configuration"
        clientId: "my-api"
        bearerOnly: true
        verificationMode: JwksOnly
        unauthAction: Deny
```

## Web 登录示例（Code Flow + PKCE）

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: oidc-web
  namespace: production
spec:
  requestPlugins:
    - type: OpenidConnect
      config:
        discovery: "https://idp.example.com/.well-known/openid-configuration"
        clientId: "web-app"
        clientSecretRef:
          name: oidc-client-secret
        bearerOnly: false
        unauthAction: Auth
        usePkce: true
        useNonce: true
        sessionSecretRef:
          name: oidc-session-secret
```

## Secret 约束

- `clientSecretRef`：读取 `clientSecret` / `client_secret` / `secret`
- `sessionSecretRef`：读取 `sessionSecret` / `session_secret` / `secret`
- `sessionSecret` 必须至少 32 字节（用于 AES-256-GCM）
- 当前模式会用到某个 secret 时，若引用的 Secret 没有可用值，会在资源状态中报告：
  没有任何可接受的 key 时为 `ResolvedRefs=False`、原因 `MissingKeys`；值为空、不是
  UTF-8，或 session secret 少于 32 字节时为 `DecodeError`。client secret 除了"bearer-only +
  `verificationMode: JwksOnly` 且未开启 `revokeTokensOnLogout`"之外都会检查；session secret 在
  `bearerOnly` 为 false 时检查。当前模式用不到的引用不检查内容是否可用，但 Secret 不存在、引用被拒绝
  等错误仍会报告。

Controller 通常会解析这两个引用，并将值随插件 generation 下发。Gateway 在构造该
generation 时消费解析后的值；如果解析值缺失或为空，Gateway 仅在构造期执行一次旧式
Secret store 回退，请求路径不会重新读取 Secret。Session secret 会立即派生为该
generation 的 AES-256-GCM cipher，运行时插件配置不会保留原始 session-secret 字符串。
OAuth client secret 则作为一个不透明的 generation 值保留，仅用于向 IdP 进行客户端认证。

Secret 更新会在替换后的插件 generation 发布时生效；已开始的请求继续固定使用原有
generation。轮换 `sessionSecretRef` 会使上一 generation 加密的 cookie 失效，因此应预期
用户在 session secret 轮换后需要重新认证。

仅当当前模式和请求路径确实需要某个 Secret 时，Secret 缺失、为空、不是有效 UTF-8，或
session secret 少于 32 字节，才会在 `authFailureDelayMs` 延迟后返回相同的无细节
`401 Unauthorized` 响应和已配置的 Bearer challenge。基础的 `bearerOnly: true` +
`verificationMode: JwksOnly` 路径不需要 OAuth client secret；调用需要客户端认证的 IdP
端点时才需要。访问日志只记录固定失败分类，不包含 Secret 身份或内容。

IdP 传输、响应解码和请求期间的 TLS 失败属于独立的依赖故障，不受上述凭据 401 契约约束。
当这些故障需要终止认证请求时，HTTP 响应为固定的 `502 Bad Gateway`，不附加
`WWW-Authenticate`，也不执行 `authFailureDelayMs`。响应和访问日志均不包含 IdP
URL、提供方 HTTP 状态、响应正文或解析器错误文本。请通过访问日志中的静态失败分类
定位失败操作及原因，并在 IdP 侧检查具体故障。已声明的 TLS CA 和 mTLS 材料由该
generation 的规范 outbound client 消费；
未解析或格式错误的声明材料遵循前述构造期 fail-close 行为，不会走上述认证凭据回退逻辑。

该错误响应策略不改变认证回退规则：Auto 模式下，JWT 格式无效后 introspection 仍失败，
保持原来的 401；会话刷新失败仍按旧 token 的验证结果与 `unauthAction` 处理。JWKS
已有旧缓存时仍可降级使用，userinfo 失败仍可回退到已验证 claims，撤销失败仍继续完成
本地注销。Bearer 请求权限不足仍返回带 `insufficient_scope` challenge 的 403。
在 gRPC 路由上，网关的标准响应适配器会将依赖故障的 502 映射为 `INTERNAL`，
并使用固定的 `grpc-message` 文案 `502 Bad Gateway`。

## 出站流量策略

每一次 OpenID Connect 出站调用——包括配置的 discovery 以及发现得到的 JWKS、token、introspection、userinfo、revocation 端点——都只连接网关出站流量策略允许的地址。主机名目的地由 `EgressResolver` 在拨号时分类。IP 字面量目的地在 reqwest 连接前分类，因为 reqwest 对字面量会跳过自定义 DNS。默认共享客户端与 SAN 钉扎客户端都会忽略 `HTTP_PROXY` / `HTTPS_PROXY`，并且不跟随重定向。回环、链路本地和未指定地址始终被拒绝。RFC1918 私网地址遵循 `outbound_egress_block_private` / `EDGION_OUTBOUND_BLOCK_PRIVATE`（默认 `false`），因此除非打开该开关，典型的集群内身份提供方仍然可达。被拒绝的目的地会失败关闭，公开响应体和 PluginLog 标签不包含端点或解析地址。JWKS 在后续刷新失败时仍可能使用此前缓存的密钥集；该 stale-serve 路径没有改变。TLS SNI、证书校验、自定义 CA 和 SAN 钉扎仍使用原来的主机名。详见[出站流量策略（SSRF 防护）](../../ops-guide/infrastructure/connectors.md#出站流量策略ssrf-防护)。

## 安全默认值

- 默认不透传 token 到 upstream
- Header 注入防护：拒绝 `\r`、`\n`、`\0`
- Header 大小限制：
  - `maxHeaderValueBytes`（默认 `4096`）
  - `maxTotalHeaderBytes`（默认 `16384`）
- Session cookie 大小限制：每个 Cookie `maxSessionCookieBytes`（默认 `3800`），
  每个会话最多 `maxSessionCookieChunks`（默认 `8`）个 Cookie

## 常见排查

- `401 Unauthorized - Missing bearer token`
  - `bearerOnly=true` 且请求未带 `Authorization: Bearer ...`
- IdP 依赖故障
  - 需要终止请求的依赖故障返回固定的 `502 Bad Gateway`；请检查访问日志中的失败操作及静态原因分类，SAN 校验失败还可查看既有出站 TLS SAN mismatch 指标
- `Session cookie exceeds configured size limit`
  - 封装后的会话（access、refresh、ID token）需要超过 `maxSessionCookieChunks` 个 Cookie；请在身份提供方侧减小令牌体积，或在 32768 字节预算内调大 `maxSessionCookieChunks`

## 相关文档

- [JwtAuth 插件](../http-route/filters/edgion-plugins/jwt-auth.md) - JWT 令牌认证
- [ForwardAuth 插件](forward-auth.md) - 外部鉴权插件
- [JWE Decrypt 插件](jwe-decrypt.md) - JWE 解密认证

### 请求 Cookie 清理失败

所有继续转发的路径（包括未认证 Pass）都会原子删除 Gateway 的会话 Cookie、其分片 Cookie 和状态 Cookie。
Cookie 字段包含非 UTF-8 字节时清理失败并返回 HTTP 400；内部更新失败返回 HTTP 500，
均不会转发未清理的原始请求。成功清理保留应用 Cookie 的名称和值，但可能规范化分隔符并合并字段。
没有匹配的 Gateway Cookie 时，保留原始字段。
