# 跨命名空间引用（ReferenceGrant）

`ReferenceGrant` 是标准 Gateway API 资源，用于显式授权跨命名空间资源引用。默认情况下，Gateway API 禁止某命名空间中的资源引用另一命名空间中的资源；`ReferenceGrant` 在*目标*命名空间中创建，授予例外权限，从而避免不受限制的跨命名空间访问带来的安全风险。

## 概述

Grant 始终位于被引用资源所在的命名空间（**目标**命名空间）。它声明哪些 `from` 资源（按 group、kind 和 namespace）可以引用该命名空间中哪些 `to` 资源（按 group 和 kind）。

```
namespace A (source)              namespace B (target)
  Gateway  ──── references ────►  Secret
                                  ReferenceGrant  ← lives here, allows the reference
```

> **API 版本**：Edgion 安装的 Gateway API CRD 以
> `gateway.networking.k8s.io/v1` 提供 ReferenceGrant；Edgion manifest 应使用该版本。

## 典型场景

- `gateway-system` 中的 Gateway 引用 `security` 命名空间中的 TLS 证书 Secret。
- 业务命名空间中的 HTTPRoute 引用共享命名空间中的后端 Service。

## 示例：允许 Gateway 引用跨命名空间 Secret

Secret 位于 `security` 命名空间，因此 Grant 在 `security` 中创建：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-gw-to-secret
  namespace: security
spec:
  from:
    - group: gateway.networking.k8s.io
      kind: Gateway
      namespace: gateway-system
  to:
    - group: ""
      kind: Secret
```

## 示例：允许 EdgionTls 引用跨命名空间 Secret

`EdgionTls` 的 `spec.secretRef`（服务端证书）和 `spec.clientAuth.caSecretRef`（mTLS CA）
都会经过同一套 ReferenceGrant 校验。除非存在匹配的授权，否则跨命名空间的 `secretRef`
会被拒绝（证书保持未解析，`ResolvedRefs` 条件报告 `RefNotPermitted`）：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-edgiontls-to-secret
  namespace: security
spec:
  from:
    - group: edgion.io
      kind: EdgionTls
      namespace: gateway-system
  to:
    - group: ""
      kind: Secret
```

## 示例：允许 HTTPRoute 引用跨命名空间 Service

Service 位于 `shared` 命名空间，因此 Grant 在 `shared` 中创建：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-route-to-service
  namespace: shared
spec:
  from:
    - group: gateway.networking.k8s.io
      kind: HTTPRoute
      namespace: production
  to:
    - group: ""
      kind: Service
```

## 示例：允许 Gateway 引用 ProxyProtocolTrust 数据

Gateway 可通过 `edgion.io/inbound-proxy-protocol` 引用入站 PROXY protocol 信任策略：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: edge
  namespace: gateway-system
  annotations:
    edgion.io/inbound-proxy-protocol: >-
      {"source":"resourceRef","resourceRef":{"name":"edge-load-balancers","namespace":"networking"}}
```

目标必须是已启用、没有 overlay 的 `ProxyProtocolTrust` EdgionConfigData：

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: edge-load-balancers
  namespace: networking
spec:
  enable: true
  visibility: Namespace
  data:
    type: ProxyProtocolTrust
    config:
      mode: trustedSources
      trustedCidrs: [10.0.0.0/8]
```

因为该目标为跨 namespace 且 `visibility: Namespace`，必须在 `networking` 中创建以下精确授权：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-edge-proxy-trust
  namespace: networking
spec:
  from:
    - group: gateway.networking.k8s.io
      kind: Gateway
      namespace: gateway-system
  to:
    - group: edgion.io
      kind: EdgionConfigData
      name: edge-load-balancers
```

开启引用校验时，同 namespace 目标始终允许；跨 namespace 但
`visibility: Cluster` 的目标无需 grant；只有跨 namespace 且
`visibility: Namespace` 时需要上述精确 grant。关闭 Controller 引用校验时，三种情况均允许。

在此示例中，开启引用校验后，如果目标存在且没有匹配的 ReferenceGrant，Gateway 和所选监听器均报告
`ResolvedRefs=False/RefNotPermitted`。如果目标不存在，两者均报告
`ResolvedRefs=False/InvalidProxyProtocolRef`。两种情况下 `Programmed` 均为 false。Controller 仍会同步显式的
`Invalid` 状态。Gateway 在启动时跳过受影响的监听器，运行中撤销授权则会让这些监听器拒绝新连接。

## 跨命名空间共享 LinkSys

假设 `apps` 中的限流插件配置了 `redisRef: shared/quota`。请在连接器所在的 `shared`
命名空间创建以下授权。它允许 `apps` 中所有 `EdgionPlugins` 使用这一个连接器。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-apps-quota
  namespace: shared
spec:
  from:
    - group: edgion.io
      kind: EdgionPlugins
      namespace: apps
  to:
    - group: edgion.io
      kind: LinkSys
      name: quota
```

按实际持有引用的资源填写 `from.kind`。同命名空间引用无需授权。

| 来源资源 | 适用字段 |
|---|---|
| `EdgionPlugins` | RateLimitRedis 和 GraphqlRateLimit 的 `redisRef`、WebhookKeyGet 的 `vars[].webhookRef`、DSL 的 `linkSysRefs[]`、AiProxy 的 `tokenQuota.redisRef` |
| `EdgionStreamPlugins` | ConnectionRateLimit 启用 Redis 时的 `redisRef` |
| `EdgionBackend` | `spec.ai.credentialPool.redisRef` |

升级前请给已有的跨命名空间引用补齐授权。即使关闭 Controller 的通用引用校验开关，
这些字段仍需授权。缺少授权时，来源资源会报告 `ResolvedRefs=False` 和 `RefNotPermitted`。
撤销授权并同步后，Gateway 会拒绝使用相关插件的请求或连接，受影响的 AI 后端会停用。
`onRedisFailure: Allow` 只处理运行时故障。恢复授权后无需重启或重新提交来源资源。

## 字段参考

| 字段 | 类型 | 说明 |
|------|------|------|
| `spec.from[].group` | String | 引用方资源的 API group（如 `gateway.networking.k8s.io`） |
| `spec.from[].kind` | String | 引用方资源的类型（如 `Gateway`、`HTTPRoute`） |
| `spec.from[].namespace` | String | 引用方资源必须所在的命名空间 |
| `spec.to[].group` | String | 目标资源的 API group。`Secret` 和 `Service` 等核心资源使用 `""`（空字符串） |
| `spec.to[].kind` | String | 目标资源的类型，可选搭配 `name` 字段限定到单个对象 |

## 资源引用默认值 {#reference-defaults}

Kubernetes 核心 API 组用空字符串 `""` 表示。省略 `group` 时，默认值取决于字段。
原生 Gateway API 字段不把字面值 `core` 当作空组。例如，在 HTTPRoute 的 Service
后端上写 `group: core` 会导致 `ResolvedRefs=False`，原因为 `InvalidKind`。选中该后端的请求会收到 HTTP 500。

| 引用字段 | 省略 `group` / `kind` 时的默认值或必填值 | Namespace |
|---|---|---|
| Route 的 `backendRefs[]`、RequestMirror 的 `backendRef`（包括插件形式） | 默认 `""` / `Service` | 默认使用声明引用的 Route 或插件所在的 Namespace |
| Route 的 `parentRefs[]` | 默认 `gateway.networking.k8s.io` / `Gateway` | 默认与 Route 相同 |
| Gateway 的 `allowedRoutes.kinds[]` | 默认 `gateway.networking.k8s.io`，必填 `kind` | 由 `allowedRoutes.namespaces` 控制 |
| Route 的 `extensionRef` | 必填 `edgion.io` / `EdgionPlugins` | 仅限 Route 所在的 Namespace |
| Gateway 监听器的 `certificateRefs[]` 和 `spec.tls.backend.clientCertificateRef` | 默认 `""` / `Secret` | 默认与 Gateway 相同 |
| Gateway 前端 TLS 的 `validation.caCertificateRefs[]`（默认配置和 `perPort`） | 必填 `""` 和 `Secret` 或 `ConfigMap` | 默认与 Gateway 相同 |
| BackendTLSPolicy 的 `targetRefs[]` 和 `validation.caCertificateRefs[]` | 两项均必填，核心资源用 `""` | 仅限策略所在的 Namespace |
| GatewayClass 的 `parametersRef` | 必填 `edgion.io` / `EdgionGatewayConfig` | 集群级资源，省略 `namespace` |
| ReferenceGrant 的 `from[]` 和 `to[]` | 两项均必填，精确匹配 | `from[].namespace` 必填，目标位于授权所在的 Namespace |
| EdgionTls 的 `secretRef`、`clientAuth.caSecretRef` 和 EdgionAcme 的 `privateKeySecretRef`、`externalAccountBinding.keySecretRef` | 默认 `""` / `Secret`，拒绝 `core` | 默认与声明引用的资源相同 |

Edgion 的 ExtensionRef 只支持 `edgion.io` 组中的自定义资源 `EdgionPlugins`，空组无法指向该资源。
ReferenceGrant 按目标的实际 API 组匹配。即使引用字段接受 `core` 别名，授权访问 Secret、Service 或 ConfigMap 时也必须写 `to[].group: ""`。

### 接受 `group: core` 的自定义字段

只有下表列出的字段在引用核心资源时允许用小写 `core` 代替 `""`。建议统一写 `""`。
Secret 引用的 `kind` 默认为 `Secret`，Service 目标的 `kind` 默认为 `Service`，策略的 `targetRefs[]` 除外。
插件字段路径从插件的 `config` 开始。表中的 TLS 配置块仅指其下的
`validation.caCertificateRefs[]`（必填 `kind`）和 `clientCertificateRef`（默认 `Secret`）。

| 资源或插件 | 支持别名的字段 |
|---|---|
| EdgionBackend | `spec.ai.credentialPool.credentials[].secretRef` |
| LinkSys 凭据（相对于 `spec.config`） | Redis、etcd、Elasticsearch、OTLP 的 `auth.secretRef`，Redis 的 `topology.sentinel.auth.secretRef`，Kafka 的 `sasl.password.secretRef`，OAuth2 的 `provider.clientAuthentication.activeSecretRef` 和 `provider.clientAuthentication.previousSecretRef` |
| LinkSys 服务和 TLS（相对于 `spec.config`） | Webhook 的 Service `target`，支持 TLS 的连接器的 `tls`、HTTP DNS 的 `connection.tls`、OAuth2 的 `provider.tls`。CA 仅支持 Secret |
| EdgionPlugins 认证 | BasicAuth、KeyAuth、HmacAuth 的 `secretGroups[].secretRefs[]`，JwtAuth 的 `issuerGroups[].secretRefs[]`，HeaderCertAuth 的 `caSecretRefs[]`，Csrf 和 JweDecrypt 的 `secretRef` |
| EdgionPlugins 凭据和条件 | OpenidConnect 的 `clientSecretRef` 和 `sessionSecretRef`，LdapAuth 的 `bindPasswordRef`，CredentialInjector 的 `credentialRef`（仅 Secret），`secretMatch` 条件的 `secretRef` 和 `hmacAuth` 条件的 `secretGroups[].secretRefs[]` |
| EdgionPlugins 服务和 TLS | OpenidConnect、LdapAuth 的 `tls`，ExtProc 的 `grpcService.tls`，ForwardAuth、Guardrail 的 Service `target` 和 `tls`，AiGuard 的 `evaluator.target`（Service）和 `evaluator.tls` |
| HTTPRoute 自定义内联 ForwardAuth（仅文件和 etcd） | 规则或后端过滤器的 `externalAuth.target`（Service）和 `externalAuth.tls`。Kubernetes 中请使用 EdgionPlugins |
| EdgionConfigData 的 WasmArtifact（相对于 `spec.data.config.source`） | `urlSecretRef`、`fetch.authHeaderSecretRef`、`oci.pullSecretRef`、`fetch.tls` |
| EdgionBackendTrafficPolicy | `spec.targetRefs[]`（仅 Service，必填 `kind`）和 `spec.healthCheck.active.tls`，均限策略所在的 Namespace |
| EdgionGatewayConfig | `spec.outboundTls`，必须指定目标 `namespace` |

这些字段省略 `group` 时默认为空组。除表中另有说明外，省略 `namespace` 时使用声明引用的资源所在的 Namespace。
别名不改变跨 Namespace 访问权限。CredentialInjector 的 `credentialRef` 引用 LinkSys，或策略的 `targetRefs[]` 引用 EdgionBackend 时，仍须明确指定 `group: edgion.io` 和对应的 `kind`。
对于类型固定且没有 `group` 字段的引用（如 `redisRef`），请沿用该字段的语法。

## 安全建议

1. `from` 粒度尽量小——精确指定命名空间和 kind。
2. `to` 中只放必要的 kind。
3. 在可行时使用可选的 `to[].name` 字段，将 Grant 限定到单个命名对象。
4. 定期审计跨命名空间授权。

## 常见问题

### Q1：我创建了 ReferenceGrant，但跨命名空间引用仍被拒绝。为什么？

**A**：确认 Grant 在**目标**命名空间（被引用资源所在的命名空间），而非源命名空间。同时确认 `from` 中的 group/kind/namespace 与引用方资源完全匹配，以及核心资源的 `to.group` 为 `""`。

### Q2：同命名空间的引用也需要 ReferenceGrant 吗？

**A**：不需要。同一命名空间内的引用始终允许；ReferenceGrant 仅在源和目标处于不同命名空间时才需要。

### Q3：为什么我的 ReferenceGrant 被 API server 拒绝？

**A**：使用 `apiVersion: gateway.networking.k8s.io/v1`，与 Edgion 安装的 Gateway API CRD 保持一致。

## 相关文档

- [Secret 管理](./secret-management.md)
- [mTLS 配置](./mtls.md)
- [GatewayClass 配置](../gateway/gateway-class.md)
