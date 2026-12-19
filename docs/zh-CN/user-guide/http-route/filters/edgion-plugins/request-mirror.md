# Request Mirror 插件

> **🔌 Edgion 扩展**
> 
> Edgion 同时支持标准 Gateway API `RequestMirror` filter 和可复用的 `EdgionPlugins` `RequestMirror` 配置。
> 本页重点说明可复用的 `EdgionPlugins` 形式，以及两种入口共享的运行时行为。

## 概述

Request Mirror 将获准转发的请求异步复制到另一个后端服务，适用于流量复制和影子测试。镜像结果不会改变主请求的响应。

**特性**：
- 异步发送，无需等待镜像响应
- 支持按比例采样镜像流量
- 镜像结果可记录在 access log 中
- 支持并发限制，防止镜像目标过载

## 快速开始

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: mirror-plugin
spec:
  requestPlugins:
    - type: RequestMirror
      config:
        backendRef:
          name: mirror-service
          port: 8080
```

---

## 认证与镜像

Edgion 在 `RequestMirror` 的声明位置检查配置的条件并采样。发送前，当前请求适用的请求阶段插件都必须放行。普通 `backendRef` 选路还会执行所选后端的插件。请求阶段的拒绝、重定向或其他本地响应都会阻止镜像发送。

例如，在 `RequestMirror` 之后配置 [BasicAuth](./basic-auth.md) 并启用 `hideCredentials: true`。认证失败返回 401 时，镜像服务收不到请求。认证成功且后续插件未再改写这些头时，副本包含认证后的 `X-Consumer-Username`，不含 `Authorization`。

镜像不会统一清除凭据或身份头。未被插件处理的客户端身份头和 Cookie 仍可能发送给镜像服务。仅在主请求发往上游时才注入的 [CredentialInjector](./credential-injector.md) 凭据不会进入副本。[HeaderCertAuth](./header-cert-auth.md) 保护的证书头也不会被复制，启用 `requireBackendMtls` 时会跳过镜像。

两种配置方式的发送时机、`Host` 改写、请求体处理和重试行为相同，详见[发送时机与请求内容](../gateway-api/request-mirror.md#发送时机与请求内容)。

## 跨命名空间授权

默认目标命名空间是声明镜像的 **EdgionPlugins** 资源所在命名空间。
镜像目标仅支持核心 Service（`group: ""`、`kind: Service`）。

Controller 默认启用 ReferenceGrant 校验。跨命名空间镜像需要目标命名空间
中的授权，其 `from` 必须指定 `group: edgion.io`、
`kind: EdgionPlugins` 和插件资源所在命名空间。
针对 HTTPRoute 的授权不能授权这个插件引用。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata:
  name: allow-production-plugin-mirror
  namespace: testing
spec:
  from:
    - group: edgion.io
      kind: EdgionPlugins
      namespace: production
  to:
    - group: ""
      kind: Service
      name: mirror-service
```

目标被拒绝时，EdgionPlugins 报告 `ResolvedRefs=False/RefNotPermitted`。
Edgion 跳过该镜像，在请求的插件日志中记录 `mirror ref denied`，主请求继续。
不支持的目标 group 或 kind 会被跳过，并报告 `InvalidKind`。
授权变化会自动触发插件重新校验；配置同步后，新请求使用更新的授权结果，
但撤销授权不会取消已经启动的镜像任务。

目标 Service 缺失时，EdgionPlugins 报告 `ResolvedRefs=False/BackendNotFound`。
Service 创建后，Controller 会重新校验引用。Pod 就绪状态变化时，Gateway 根据
EndpointSlice 更新可用的镜像端点，无需重新处理 EdgionPlugins。

如果旧配置或新配置包含启用且被当前 GatewayClass 的
`EdgionGatewayConfig.spec.pluginPolicy` 允许执行的跨命名空间镜像，无效的 DSL/WAF 更新会返回
HTTP 500，而不会保留旧插件运行时，防止目标变更、删除或撤销授权后旧镜像仍继续发送。
配置恢复有效后，普通镜像授权拒绝仅跳过镜像。

## 配置参数

| 参数 | 类型 | 必填 | 默认值 | 说明 |
|------|------|------|--------|------|
| `backendRef` | Object | ✅ | 无 | 镜像后端引用 |
| `backendRef.name` | String | ✅ | 无 | 后端服务名称 |
| `backendRef.namespace` | String | ❌ | 同 EdgionPlugins | 后端服务命名空间 |
| `backendRef.port` | Integer | ❌ | 无 | 后端服务端口 |
| `fraction` | Object | ❌ | 无 (100%) | 镜像流量比例 |
| `fraction.numerator` | Integer | ✅ | 无 | 分子 |
| `fraction.denominator` | Integer | ✅ | 无 | 分母 |
| `percent` | Integer | ❌ | 无 (100%) | 镜像请求百分比（0-100），Gateway API v1.5 字段名，与 `fraction` 二选一 |
| `connectTimeoutMs` | Integer | ❌ | `1000` | 连接超时毫秒 |
| `writeTimeoutMs` | Integer | ❌ | `1000` | 写入超时毫秒 |
| `maxBufferedChunks` | Integer | ❌ | `5` | 单个镜像最多缓冲的请求体块数，范围 `1..=1024` |
| `maxBufferedBytes` | String | ❌ | `1MiB` | 单个镜像最多持有的请求体字节数，范围 `1B..=1GiB` |
| `mirrorLog` | Boolean | ❌ | `true` | 是否记录镜像日志 |
| `maxConcurrent` | Integer | ❌ | `1024` | 每个插件实例的最大并发镜像数，范围 `1..=65536`，同时受进程共享上限约束 |
| `channelFullTimeoutMs` | Integer | ❌ | `0` | 通道满时等待超时毫秒 |

EdgionPlugins 会将非法容量值（包括零）报告为配置错误。对应的 HTTPRoute
注解则在加载配置时记录非法值，并使用该字段的默认值。

所有实例还共享 Gateway 进程预算：`request_mirror.max_concurrent`（默认 `1024`）
和 `request_mirror.max_buffered_bytes`（默认 `64MiB`）。在
[Gateway 配置文件](../../../../ops-guide/configuration/gateway-config.md#request_mirror)中设置，
重启进程后生效；路由或插件参数则在配置热加载后作用于新请求。预算不足时跳过或取消镜像副本，
主请求继续。字节预算约束镜像持有的请求体数据，不代表进程 RSS，也不包含连接和 TLS 开销。

对于已经缓存的请求，镜像使用独立游标读取已提交的请求体快照，其持有的内存计入进程字节预算。
`maxBufferedBytes` 限制尚未释放的流式数据块，不限制快照总长度；磁盘快照仍按块读取。
操作者可以调高或调低进程预算，调高字节上限意味着允许镜像持有更多内存。

---

## 常见配置场景

### 场景 1：全量镜像到测试服务

```yaml
requestPlugins:
  - type: RequestMirror
    config:
      backendRef:
        name: test-service
        namespace: testing
        port: 8080
      mirrorLog: true
```

### 场景 2：按比例采样镜像

只镜像 10% 的流量：

```yaml
requestPlugins:
  - type: RequestMirror
    config:
      backendRef:
        name: analytics-service
        port: 8080
      fraction:
        numerator: 1
        denominator: 10
```

### 场景 3：限制并发防止过载

```yaml
requestPlugins:
  - type: RequestMirror
    config:
      backendRef:
        name: mirror-service
        port: 8080
      maxConcurrent: 50
      connectTimeoutMs: 500
      writeTimeoutMs: 500
```

---

## 注意事项

1. 镜像发送是异步执行的，运行时资源不足不会改变主请求的响应状态；复制已获预算的数据会增加有界处理开销，显式启用队列等待也会增加延迟
2. 镜像失败不会导致主请求失败
3. 请求体也会被镜像，`maxBufferedChunks` 和 `maxBufferedBytes` 分别限制持有的块数和字节数；它们限制同时持有的数据，而非累计上传大小
4. 当并发镜像数达到 `maxConcurrent` 上限时，新的镜像请求会被丢弃
5. 如果主后端在客户端上传完成前停止接收请求体，Edgion 会取消未完成的流式镜像，结果为 `body_abandoned`。已发出的数据无法撤回。只有请求头携带传输层 EOS 才能证明空请求体已完整，HTTP/2 中仅有 `Content-Length: 0` 无法提供该保证

---

## 相关文档

- [ProxyRewrite](./proxy-rewrite.md)
- [过滤器总览](../overview.md)
