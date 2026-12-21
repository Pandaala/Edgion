# Header Cert Auth 插件

> **🔌 Edgion 扩展**
> 
> HeaderCertAuth 是 `EdgionPlugins` CRD 提供的客户端证书认证插件，不属于标准 Gateway API。

## 概述

Header Cert Auth 通过验证客户端证书来实现身份认证。支持两种模式：
- **Header 模式**（`mode: Header`）：从 HTTP Header 中读取客户端证书（适用于前端代理已完成 TLS 终结的场景）
- **Connection 模式**（`mode: Connection`）：复用 mTLS 连接上下文中已验证的客户端证书（直接 TLS 连接场景）

## 快速开始

### 创建 CA 证书 Secret

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: client-ca-cert
type: Opaque
data:
  ca.crt: <base64-encoded-ca-certificate>
```

### 配置插件

将示例地址替换为直接连接网关的 TLS 终止代理地址。

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: trusted-proxies
spec:
  visibility: Namespace
  data:
    type: IpList
    config:
      items:
        - name: edge
          cidrs: ["192.0.2.10/32"]
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: cert-auth-plugin
spec:
  requestPlugins:
    - type: HeaderCertAuth
      config:
        mode: Header
        trustedIpRefs:
          - name: trusted-proxies
        certificateHeaderName: X-Client-Cert
        caSecretRefs:
          - name: client-ca-cert
```

---

## 配置参数

| 参数 | 类型 | 必填 | 默认值 | 说明 |
|------|------|------|--------|------|
| `mode` | Enum | ❌ | `Header` | 证书来源模式：`Header` / `Connection` |
| `certificateHeaderName` | String | ❌ | `"X-Client-Cert"` | 证书输入或输出头名称 |
| `certificateHeaderFormat` | Enum | ❌ | `base64Encoded` | 证书编码格式：`base64Encoded`（不含分隔行的 base64 PEM 正文）/ `urlEncoded`（URL 编码的完整 PEM） |
| `trustedIpRefs` | Array | ✅* | `[]` | 可信 TLS 终止代理的 IpList 引用，仅限 Header 模式 |
| `forwardPolicy` | Enum | ❌ | `Sanitize` | 清理或转发证书的策略，见下表 |
| `requireBackendMtls` | Boolean | ❌ | `false` | 要求每次选中的后端连接使用 TLS，且网关已加载用于该连接的客户端证书和私钥 |
| `caSecretRefs` | Array | ✅* | `[]` | 用于验证客户端证书的 CA Secret 引用。所引用 Secret 中的所有证书都作为信任锚加载；若叶证书由中间 CA 签发，请同时包含中间 CA。Connection 模式不需要 |
| `skipConsumerLookup` | Boolean | ❌ | `false` | 是否跳过消费者映射，直接透传证书 DN/SAN |
| `consumerBy` | Enum | ❌ | `sanOrCn` | 消费者身份提取方式：`sanOrCn`（首个 SAN，缺失时回退到 CN）/ `cn`（仅 CN）/ `fingerprint`（证书 SHA-256 指纹） |
| `upstreamHeaders` | Object | ❌ | 见子表 | 向上游传递身份信息的请求头名称 |
| `allowAnonymous` | Boolean | ❌ | `false` | 认证失败时是否以匿名身份放行 |
| `errorStatus` | Integer | ❌ | `401` | 验证失败返回的状态码（必须在 400–599 之间） |
| `errorMessage` | String | ❌ | `"TLS certificate failed verification"` | 验证失败消息 |
| `authFailureDelayMs` | Integer | ❌ | `0` | 认证失败响应前额外等待 0–5000 毫秒。省略或设为 `0` 时不等待，超过上限的配置无效。 |

\* Header 模式下必填。

### `upstreamHeaders` 子字段

| 参数 | 类型 | 必填 | 默认值 | 说明 |
|------|------|------|--------|------|
| `consumerHeader` | String | ❌ | `"X-Consumer-Username"` | 解析出的消费者身份 |
| `dnHeader` | String | ❌ | `"X-Client-Cert-Dn"` | 证书主题 DN |
| `sanHeader` | String | ❌ | `"X-Client-Cert-San"` | 首个 SAN 值 |
| `fingerprintHeader` | String | ❌ | `"X-Client-Cert-Fingerprint"` | 证书 SHA-256 指纹 |

---

## 常见配置场景

### 场景 1：Header 模式（前端代理 + 证书传递）

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Header
      trustedIpRefs:
        - name: trusted-proxies
      certificateHeaderName: X-Client-Cert
      certificateHeaderFormat: urlEncoded
      caSecretRefs:
        - name: client-ca-cert
      forwardPolicy: ForwardOnly
```

### 场景 2：Connection（mTLS）模式

复用 TLS 握手阶段已验证的证书，无需配置 `caSecretRefs`。

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Connection
      forwardPolicy: SanitizeSet
      consumerBy: sanOrCn
```

### 场景 3：允许匿名访问

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Header
      trustedIpRefs:
        - name: trusted-proxies
      caSecretRefs:
        - name: client-ca-cert
      allowAnonymous: true
```

### 场景 4：要求网关为后端连接配置 mTLS

先为目标 Service 配置 `BackendTLSPolicy`，并通过 `Gateway.spec.tls.backend.clientCertificateRef` 引用网关的客户端证书和私钥。仅配置证书或打开此开关都不会自动启用后端 TLS。

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Connection
      requireBackendMtls: true
```

此开关适用于 `Header` 和 `Connection` 两种模式。插件执行后，即使允许匿名访问，网关也会在每次连接或复用连接前检查所选后端，重试时重新检查。如果选中明文连接，或 TLS 连接缺少网关的客户端证书或私钥，网关会在本地拒绝请求，不向该后端发送请求。

普通 HTTP 请求会收到 HTTP 502。原生 gRPC 和 gRPC-Web 请求会收到 HTTP 200，错误状态为 `grpc-status: 13`（`INTERNAL`）。排查时，原生 gRPC 请查看仅含尾部元数据的响应（Trailers-Only），gRPC-Web 请查看响应体末尾的 trailer 帧。

**后端必须要求并验证网关的客户端证书。** 网关只能检查自身的连接配置，无法据此确认后端是否接受了网关身份。

`RequestMirror` 使用独立的客户端。只要全局、Gateway、路由、委托路由或任一候选后端的插件链中有启用了此开关的有效 HeaderCertAuth 插件，网关就会跳过镜像，无论镜像排在认证之前还是之后。即使插件条件未命中或最终选中了其他后端，也会跳过镜像。主请求仅在该插件实际执行后才受此开关约束。

---

## 行为细节

- **Header 模式**：从指定 Header 读取 PEM 格式证书，使用 `caSecretRefs` 中的 CA 证书进行验证
- **Connection 模式**：从 mTLS 握手上下文中直接获取已验证的客户端证书
- **消费者身份**：根据 `consumerBy` 从证书的 SAN、CN 或指纹提取身份信息，写入 `upstreamHeaders.consumerHeader`（默认 `X-Consumer-Username`）
- 匿名请求始终删除证书头。升级时请移除旧字段 `hideCredentials`，并为 Header 模式添加 `trustedIpRefs`，否则配置无效。

| 策略 | 模式 | 上游收到的证书头 |
|---|---|---|
| `Sanitize`（默认） | 两种模式 | 删除全部同名头 |
| `ForwardOnly` | Header | 仅保留可信代理提供且验证成功的单张证书 |
| `SanitizeSet` | Connection | 删除传入值，按配置格式写入握手已验证的客户端叶证书 |

Header 模式先检查物理直连地址，忽略 XFF、RemoteIp 和 PROXY 协议声明的地址。所有列表都须可读且可用，至少一个匹配。修改列表后新请求使用更新后的规则。请勿信任共享 NAT 或透传负载均衡器。代理必须验证客户端，即使认证失败或没有证书也要删除所有外来证书头，只有认证成功后才能设置新值。

Header 模式只接受一个头值和一张叶证书。证书头最大 64 KiB，DER 最大 16 KiB，实际还受 HTTP 头限制。Connection 模式的 `SanitizeSet` 也遵循这些上限。

### 证书身份请求头的归属

插件执行时，会先清理当前启用的输出目标，再写入身份值：
`skipConsumerLookup: true` 时为 `dnHeader`、`sanHeader` 和 `fingerprintHeader`，
否则为 `consumerHeader` 和 `fingerprintHeader`。清理会移除同名的所有重复输入。
输出名称互不相同时，证书没有 SAN 会使 SAN 目标头保持不存在；不是合法 HTTP 请求头文本的
DN/SAN 和指纹值（例如包含控制字符）会被省略，不会保留客户端原值；这样的消费者身份视为无效
（`allowAnonymous: true` 时走匿名放行）。
匿名放行也先清理这些目标，再写入匿名消费者标记和身份。

请求头删除或写入失败（通常是配置问题，例如网关无法写入的头名）按认证失败处理：在
`authFailureDelayMs` 之后返回配置的 `errorStatus`，不转发请求，即使配置了 `allowAnonymous: true`。
访问日志记录 `certificate header mutation failed` 和诊断码 `AuthHeaderMutationRejected`。
即使清理失败后请求中仍保留原始证书头，`accessLogExtern` 在所有脱敏模式下都会跳过对该请求头的直接采集。
认证失败仍采用原有的拒绝或匿名策略。禁用或条件跳过的插件不执行清理；未启用的输出名
以及无关请求头不属于保留名称。

证书头不能与启用的身份输出头或匿名标记同名。主请求每次向后端发送前都会复查证书头，后续改写造成冲突时会在本地拒绝请求。

当 `requireBackendMtls` 关闭时，只要 HeaderCertAuth 实际执行，[RequestMirror](./request-mirror.md) 就不会复制它保护的证书头的值，无论两个插件的声明顺序如何。认证拒绝时不会发送镜像。镜像客户端仍可能添加 `Accept: */*` 等默认值。

使用 EdgionTls 的 Connection 模式需要在 EdgionTls 上设置
`edgion.io/expose-client-cert: "true"`。通过 Gateway 的 `spec.tls.frontend.default` 或
`spec.tls.frontend.perPort` 配置 mTLS 时，Gateway 路径会自动暴露证书元数据。
Gateway 客户端认证应使用严格验证。`AllowInsecureFallback` 可能暴露未经验证的身份元数据，无法为 `SanitizeSet` 提供已验证的叶证书。

---

## 故障排除

- 网关保留 `X-Forwarded-For`、`X-Mirror`、`traceparent`、`tracestate`、`X-Trace-Id` 和 `grpc-timeout`。`certificateHeaderName` 和所有 `upstreamHeaders` 字段都必须使用其他名称。也请避开已配置的 `remoteIpHeader` 和 RequestId 自定义目标头。
- 按当前 GatewayClass 策略，新旧任一版 EdgionPlugins 启用了 HeaderCertAuth 时，如果 DSL 或 WAF 错误导致更新无效，网关会拒绝相关请求，以免沿用已撤销的代理访问权限。修正程序后即可恢复服务。

### 问题 1：证书验证失败

**原因**：CA 证书不匹配或证书链不完整。

**解决方案**：
```bash
# 验证证书链
openssl verify -CAfile ca.crt client.crt
```

### 问题 2：Header 中的证书解析失败

**原因**：证书编码格式与 `certificateHeaderFormat` 不匹配。

**解决方案**：确保前端代理传递证书时使用与配置一致的编码格式。

---

## 安全最佳实践

### ✅ 推荐做法

- 提供可信的 `caSecretRefs` CA 包并保持验证开启；若叶证书由中间 CA 签发，请同时包含中间 CA。
- 在 Header 模式下，确保只有可信的 TLS 终结代理才能设置 `certificateHeaderName`；对不可信入站流量剥离该头，防止客户端伪造证书。
- 对于已知客户端集合，结合 `consumerBy` 和上游授权进行访问限制。
- 保持 `forwardPolicy: Sanitize`（默认值），除非后端本身需要证书。
- 当网关直接终结 TLS 时，优先使用 Connection（mTLS）模式——证书在握手阶段完成验证，无法通过伪造请求头绕过。

### ❌ 需要避免

- 信任来自 TLS 终结代理以外的 `certificateHeaderName`（请求头伪造）。
- 在必须要求客户端证书的路由上启用 `allowAnonymous: true`。
- 在后端不需要证书时，将证书请求头转发至上游。

---

## 相关文档

- [mTLS 配置](../../../../ops-guide/infrastructure/mtls.md)
- [TLS 终结](../../../../ops-guide/gateway/tls/tls-termination.md)
- [Basic Auth](./basic-auth.md)
- [JWT Auth](./jwt-auth.md)
