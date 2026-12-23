# 监听器

Gateway Listener 如何绑定端口、选择协议，以及决定哪些路由可以附加。

## 概述

`Gateway` 声明一个或多个 **Listener**。每个 Listener 绑定一个 `port` 和 `protocol`，可选地通过 `hostname` 约束流量，配置 TLS，并通过 `allowedRoutes` 控制哪些路由（以及来自哪些命名空间的路由）可以附加。单个 Gateway 通常混合配置多个 Listener——例如一个 HTTP Listener 重定向到一个 HTTPS Listener。

`Gateway.status.listeners[].attachedRoutes` 按 Listener 名称统计匹配的 HTTPRoute 和 GRPCRoute。只有 Route 对相应 Gateway 父引用的状态为 `Accepted=True` 时才计入；部分规则无效但父引用仍被接受的 Route 也计入。即使 Listener 自身为 `Accepted=False`，它仍统计已接受的匹配 Route。共享端口的两个 Listener 各自计数，每条 Route 在每个 Listener 上最多计 1。策略更新期间，计数使用 Controller 评估该父引用时的 Gateway 配置。

Route 被拒绝时，查看对应父引用 `Accepted` 条件的原因和消息。只有接受了 Route 且有规则被丢弃的父引用才会显示 `PartiallyInvalid=True`。一个父引用被拒绝不会清除其他父引用的诊断。

## Listener 字段

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | string | 是 | Gateway 内唯一的 Listener 名称。 |
| `port` | int | 是 | 绑定的端口。 |
| `protocol` | enum | 是 | `HTTP`、`HTTPS`、`TLS`、`TCP`、`UDP` 之一。 |
| `hostname` | string | 否 | SNI / Host 头匹配，支持通配符 `*.example.com`。 |
| `tls` | object | 条件必填 | `HTTPS` 和 `TLS` 时必填，包含 `mode` 和 `certificateRefs`。 |
| `allowedRoutes` | object | 否 | 可附加的路由种类和命名空间。 |

### TLS 块

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `tls.mode` | enum | 仅 `TLS` 必填 | HTTPS 默认使用 `Terminate`，TLS 监听器必须显式指定 `Passthrough`。 |
| `tls.certificateRefs` | list | `Terminate` 时必填 | 持有证书和私钥的 Secret 引用。 |
| `tls.options` | map | 否 | 通过 `edgion.io/*` 键配置的 Edgion TLS 扩展。 |

### AllowedRoutes 块

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `allowedRoutes.namespaces.from` | enum | 否 | `Same`（默认）、`All` 或 `Selector`。 |
| `allowedRoutes.namespaces.selector` | object | 条件必填 | 标签选择器，当 `from: Selector` 时使用。 |
| `allowedRoutes.kinds` | list | 否 | 允许的路由种类（如 `HTTPRoute`、`GRPCRoute`、`TLSRoute`、`TCPRoute`）。 |

## 协议 → 路由种类映射

| 协议 | 默认路由种类 | TLS 模式 |
|------|-------------|---------|
| `HTTP` | `HTTPRoute`（h2c 时也支持 `GRPCRoute`） | — |
| `HTTPS` | `HTTPRoute`（也支持 `GRPCRoute`） | `Terminate` |
| `TLS` | `TLSRoute` | 显式指定 `Passthrough` |
| `TCP` | `TCPRoute` | — |
| `UDP` | `UDPRoute` | — |

gRPC 没有独立的 Listener 协议。将 `GRPCRoute` 附加到 `HTTPS` Listener（h2 over TLS）或 `HTTP` Listener（h2c，明文），并在 `allowedRoutes.kinds` 中列出 `GRPCRoute`。详见 [grpc.md](grpc.md)。

## 各协议文档

- [HTTP 监听器](http.md)
- [HTTPS 监听器](https.md)
- [gRPC 监听器](grpc.md)
- [TCP 监听器](tcp.md)

## 多个 Listener 共用端口

同一 Gateway 中每个 Listener 的 `name` 必须唯一。选择相同的本地地址和端口时，按以下规则配置。

- TCP 和 UDP 可以共用端口号。例如，DNS 服务可以同时声明 `TCP:53` 和 `UDP:53`。每种传输协议各使用一个套接字。
- 多个 HTTP Listener 可以通过不同的 `hostname` 共用端口。多个 HTTPS Listener 或多个 TLS 透传 Listener 也可以按同样方式配置。
- `TCP`、`HTTP`、`HTTPS` 和 `TLS` 之间不能混用同一个 TCP 套接字。即使主机名不同，也要为 HTTPS 终止和 TLS 透传分配不同的端口或本地地址。

同一 Gateway 内发生协议冲突时，受影响的 Listener 均显示 `Conflicted=True`、原因 `ProtocolConflict`，并且 `Accepted=False`、`Programmed=False`。其他端口和同端口的 UDP Listener 可继续使用。

多个 Gateway 共享进程时，Controller 保留先准入的服务，拒绝后来申请同一地址和端口的不兼容协议。原服务释放该地址和端口后，Controller 会重新评估被拒绝的 Listener。若需绑定新套接字或切换服务协议，请重启 Gateway 进程。

共用一个套接字的 GatewayClass 必须引用同一个 EdgionGatewayConfig，或全部省略 `parametersRef`。名为 `default` 的配置与内置默认配置不同。后加入且配置不兼容的 Listener 会显示 `SharedListenerPolicyConflict`。可以热更新已选配置的内容，切换配置名称需要重启。如果已准入的成员改指向其他配置，Gateway 会暂停该套接字的路由。Controller 将冲突成员移出准入集合或原配置目标恢复后，兼容成员即可恢复服务。

多个共享 Gateway 在同一绑定地址和端口声明原本各自可用的原生 `TCP` Listener 时，**所有冲突的 Listener 都会停止转发新连接**，包括此前正在服务的 Listener。每个冲突的 Listener 均显示 `Conflicted=True`、原因 `ListenerConflict`，并且 `Accepted=False`、`Programmed=False`。若两个服务都要接收流量，请使用不同的端口或互不重叠的本地 IP。

冲突解除后，Controller 会自动重新评估剩余的 Listener。若 Gateway 启动时因冲突跳过了该套接字，需要重启 Gateway 进程才能绑定。

同一套接字的各个 Gateway 应统一继承进程的绑定地址，或全部通过 `edgion.io/local-bind-ip` 显式指定同一地址。Controller 分开检查这两种写法。混用会导致启动失败，热更新不会重新执行启动时的绑定检查。

以下规则适用于负责路由转发的 HTTP、HTTPS 或 TLS 监听器，不包括启动时仅做重定向的服务。如果热更新在同一监听器上混用继承地址和显式指定的 `0.0.0.0`，该监听器会暂停路由，包括 gRPC 流量。请保留原 Gateway 及其监听器。若唯一的冲突是绑定地址的写法不同，移除冲突声明后即可恢复路由，无需重启。

如果移除最后一个保持原绑定的 Gateway，剩余 Gateway 无法接管该套接字。即使重新同步配置，新连接仍会被拒绝。请按目标绑定配置滚动重启 Gateway 进程。路由移除后，已有连接上的 HTTP 请求仍可能收到 404。

如果唯一提供服务的 Gateway 因配置错误暂时被拒绝，请在原对象上修正配置，保留其身份、GatewayClass、绑定方式和服务模式。同一监听器上仍在等待首次准入的其他 Gateway 不会阻止恢复。

已有 TCP 或 TLS 监听器的冲突解除后，路由可以继续热更新。如果启用了入站 PROXY 协议，原绑定方退出且接手方未参与启动时的绑定，即使策略相同，Gateway 也可能报告 `ListenerPolicyTransition` 并需要重启。

## 边界情况

- **hostname 选择**：请求匹配最具体的 Listener `hostname`。没有 `hostname` 的 Listener 匹配任意主机；通配符 `*.example.com` 仅匹配一个标签。
- **跨命名空间 AllowedRoutes**。默认的 `from: Same` 仅允许 Gateway 所在命名空间的路由附加。`from: All` 允许来自任意命名空间的路由。对于 HTTPRoute 和 GRPCRoute，使用 `from: Selector` 并配置标签选择器时，其行为取决于配置源。
  - **Kubernetes 模式**下，Controller 在一次授权计算中只读取一次路由所在 Namespace 的标签，供所有监听器和父引用共用。若 Namespace 记录缺失，选择器拒绝附加。更改标签键或值后，Gateway 收到更新的路由时，旧授权可以撤销，新授权可以生效。
  - **文件系统和 etcd 模式**均不监听 Kubernetes Namespace。缺少 Namespace 记录时，选择器回退为 `Same`。此时更改 Kubernetes 中的标签不会改变路由授权。
- **四层路由的命名空间选择器**。在 Kubernetes 中，修改路由所在 Namespace 的标签后，Controller 会重新评估使用 `from: Selector` 的监听器与 TCPRoute、UDPRoute、TLSRoute 的挂载关系。标签不再匹配时会撤销挂载，重新匹配且满足其他条件时可恢复挂载，无需修改 Gateway 或路由。
- **TLS Passthrough**：如需端到端加密到后端，使用 `protocol: TLS` + `mode: Passthrough` 并附加 `TLSRoute`。详见 [../../../user-guide/tls-route/overview.md](../../../user-guide/tls-route/overview.md)。

## 相关文档

- [Gateway 总览](../overview.md)
- [GatewayClass](../gateway-class.md)
- [TLS 路由（Passthrough）](../../../user-guide/tls-route/overview.md)
