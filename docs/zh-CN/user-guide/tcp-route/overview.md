# TCPRoute 总览

TCPRoute 用于四层 TCP 流量转发，不解析 HTTP 协议语义。

Edgion 接受 TCPRoute v1，并能在 Gateway 进程启动时已绑定的监听端口上转发流量。
启动后新增监听端口需要重启 Gateway 进程。Gateway API v1.6.2 的
`GATEWAY-TCP` profile 会动态创建端口，因此 Edgion 暂不在
`GatewayClass.status.supportedFeatures` 中声明完整的 `TCPRoute` feature。

## 基本结构

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: tcp-route
  namespace: default
spec:
  parentRefs:             # 绑定到哪个 Gateway
    - name: my-gateway
      sectionName: tcp
  rules:                  # 路由规则列表
    - backendRefs:        # 后端服务
        - name: my-tcp-service
          port: 6379
```

关键字段说明：

| 字段 | 说明 |
|------|------|
| `parentRefs` | 将路由绑定到一个或多个 Gateway 的 TCP 监听器 |
| `rules` | 路由规则列表，每条包含 backendRefs |

> TCPRoute 工作在四层，不支持 Matches 和 Filters，路由决策仅依赖监听器绑定关系。

## 核心概念

### ParentRefs

指定此路由绑定到哪个 Gateway 的哪个 TCP 监听器：

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | String | 是 | Gateway 名称 |
| `namespace` | String | 否 | Gateway 命名空间（默认同路由） |
| `sectionName` | String | 否 | 监听器名称 |

建议每个 TCP 监听器只绑定一个 TCPRoute。路由的父引用已被接受（`Accepted=True`）时，对应监听器仍可能因冲突无法服务。Gateway 只在当前监听器可用且允许挂载的路由中，按 `namespace/name` 字典序选择最小的一条。监听器归属变化后，新连接使用更新后的选择。

如果 GatewayClass 引用的 EdgionGatewayConfig 尚不存在，其 TCP 监听器会等待共享准入，不会抢占已获准监听器的流量。对于已经绑定的端口，只要保留 Gateway 和原监听器声明，就可以原地修正错误的 `allowedRoutes.kinds` 并添加 TCPRoute，无需重启 Gateway。

每个监听器单独判断路由能否挂载。例如，Gateway A 只在 9001 端口允许你的命名空间。即使同一条路由已挂载到 Gateway B 的 9000 端口，它也不能接收 A 的 9000 端口上的流量。引用 A 时省略 `sectionName` 和 `port` 也遵循这一规则。

若选中路由的插件策略不可用或拒绝连接，Gateway 会关闭连接，不会改用其他路由。

### Rules

TCPRoute 的 Rule 只包含 backendRefs，没有 matches 和 filters 字段。每条 Rule 直接将流量转发到指定后端。

### BackendRefs

定义 TCP 流量转发的后端服务列表：

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | String | 是 | Service 名称 |
| `port` | Integer | 是 | 端口号 |
| `weight` | Integer | 否 | 权重（默认 `1`），用于加权分流 |

## 完整示例

以下示例展示了一个完整的 Gateway + TCPRoute 配置，将 Redis 流量通过网关转发到后端：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: edge-gw
  namespace: gateway-system
spec:
  gatewayClassName: edgion
  listeners:
    - name: tcp-redis
      protocol: TCP
      port: 6379
    - name: tcp-mysql
      protocol: TCP
      port: 3306
---
# Redis 路由
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: redis-route
  namespace: gateway-system
spec:
  parentRefs:
    - name: edge-gw
      sectionName: tcp-redis
  rules:
    - backendRefs:
        - name: redis-primary
          port: 6379
          weight: 100
---
# MySQL 路由
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: mysql-route
  namespace: gateway-system
spec:
  parentRefs:
    - name: edge-gw
      sectionName: tcp-mysql
  rules:
    - backendRefs:
        - name: mysql-primary
          port: 3306
```

## 子文档导航

| 主题 | 文档 | 说明 |
|------|------|------|
| 后端配置 | [backends/](./backends/overview.md) | 后端服务引用与权重配置 |
| Stream Plugins | [stream-plugins.md](./stream-plugins.md) | TCP 流量的 Edgion 扩展插件 |
