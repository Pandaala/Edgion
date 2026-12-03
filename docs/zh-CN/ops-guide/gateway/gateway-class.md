# GatewayClass

绑定 Edgion 控制器，并可选择指定调优参数集。

## 概述

`GatewayClass` 是集群作用域的资源，用于告知 Kubernetes 哪个控制器管理一类 Gateway。要在 Edgion 上运行 Gateway，需要创建一个 `controllerName` 与 Edgion 控制器匹配的 GatewayClass，然后在 Gateway 上设置 `gatewayClassName` 引用它。GatewayClass 还可以通过 `parametersRef` 指向 `EdgionGatewayConfig` 来调优数据面行为。

一个 Edgion Controller 部署接管所有 `controllerName` 与其身份匹配的 GatewayClass。每个 Gateway 使用自己引用的 class 的配置。`parametersRef` 是可选的——未设置时 Gateway 使用内置默认值；设置时必须引用 `edgion.io/EdgionGatewayConfig`。

## 配置

以下示例显式配置 `conf_center.controller_name: edgion.io/gateway-controller`。
请将示例中的身份替换为实际部署配置或生成的值。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata:
  name: edgion
spec:
  controllerName: edgion.io/gateway-controller
```

## 字段参考

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `spec.controllerName` | String | 是 | 必须与 Controller 配置或生成的 `controller_name` 完全一致。 |
| `spec.parametersRef` | Object | 否 | 指向调优网关行为的 `EdgionGatewayConfig` 的引用。设置后 `group` 必须为 `edgion.io`，`kind` 必须为 `EdgionGatewayConfig`，否则 GatewayClass 将被拒绝（`Accepted: False`）。 |
| `spec.parametersRef.group` | String | 否 | 参数资源的 API group：`edgion.io`。 |
| `spec.parametersRef.kind` | String | 否 | `EdgionGatewayConfig`。 |
| `spec.parametersRef.name` | String | 否 | `EdgionGatewayConfig` 资源的名称。 |
| `spec.description` | String | 否 | 人类可读的描述。 |

`EdgionGatewayConfig` 是集群作用域的，因此 `parametersRef` 不包含 `namespace` 字段。

## controllerName

Kubernetes 未配置 `conf_center.controller_name` 时，使用
`edgion.io/gateway-controller/{POD_NAMESPACE}/{EDGION_CONTROLLER_DEPLOYMENT_NAME}`。
通过 Downward API 注入 namespace，并显式注入稳定的 Deployment 名称，不能使用 Pod 名称；
同一部署的所有副本必须生成相同身份。缺失或非法的组成部分会导致启动失败。
显式配置优先，空白或格式非法的值也会导致启动失败。FileSystem 和 etcd 必须显式配置身份。
详见 [Controller 配置](../configuration/controller-config.md)。

Controller 为所有匹配此 controllerName 的 GatewayClass 校验参数、报告状态并发布配置。
新增匹配类无需重启 Controller。已移除的 `conf_center.gateway_class` 启动配置不再接受，
显式提供该键（包括 null）会报错；请通过 RBAC 控制类创建和 controllerName 分配。
GatewayClass 的监听忽略 `label_selector`，因此没有匹配标签的类也能获得状态。
`no_watch_kinds: [GatewayClass]` 同时关闭状态报告和 Gateway 处理。

Kubernetes 所有权按 `controller_name` 判断。Controller 只有在已发布匹配的 GatewayClass 实例后才处理 Gateway，原始对象与已发布对象必须具有相同且非空的 Kubernetes UID。缺失、属于其他控制器或未监听的 class 不能授权处理 Gateway；因此 `no_watch_kinds: [GatewayClass]` 会停止处理 Gateway。class 删除或替换时，相关 Gateway 缓存会撤销，待所有权重新成立后恢复。class 的 `Accepted=False` 本身不转移所有权，普通 generation 更新也不会撤销所有权。

独立部署必须使用不同的 controller name 和 GatewayClass。运行时不会检测显式配置的身份冲突。共享同一 controller name 的 HA 副本必须共享选举域及配置、资源视图。下述版本校验不能阻止两套独立选主且管理范围重叠的部署交替写入不同的期望状态。

EdgionAcme 的 handler 准入和服务资格使用同一套 Gateway/class 所有权证明。这并不保证部署交接时已经运行的证书申请能够被隔离或恢复；该调度边界与 GatewayClass 状态报告是不同的问题。

排查 Route 挂载时，同时检查 `status.parents[].parentRef` 和 `controllerName`。Gateway 只使用当前 Edgion 控制器对应条目的 `Accepted` 结果；其他控制器的 `Accepted=True` 不会覆盖 Edgion 的 `Accepted=False`。不同资源类型、Listener section 或端口的父引用分别判断。Controller 会保留读取到的其他控制器状态，并清理自己的过期或重复条目。

Kubernetes 模式下，Controller 的通用状态更新会检查计算所依据的资源版本。如果其他写者先更新了资源，陈旧写入会以 `409 Conflict` 失败，保留已成功写入的新状态。Controller 会记录失败，但不立即重试；后续资源事件、相关依赖变化或成功重新 LIST 可以触发再次协调。状态恢复没有固定时限；如果状态持续不更新，请检查 Controller 的状态写入告警及 API 权限。

## 配置场景

### 无参数的基础 class

最简单的配置。引用此 class 的 Gateway 将使用 Edgion 默认值。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata:
  name: edgion
spec:
  controllerName: edgion.io/gateway-controller
  description: "Edgion Gateway powered by Pingora"
```

### 带调优参数的 class

> **🔌 Edgion 扩展**
>
> 通过 `parametersRef` 引用 `EdgionGatewayConfig` CRD 是 Edgion 扩展功能，不属于标准 Gateway API。

挂载 `EdgionGatewayConfig` 以调优该 class 中所有 Gateway 的数据面行为。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata:
  name: edgion
spec:
  controllerName: edgion.io/gateway-controller
  parametersRef:
    group: edgion.io
    kind: EdgionGatewayConfig
    name: prod-gateway-config
---
apiVersion: edgion.io/v1alpha1
kind: EdgionGatewayConfig
metadata:
  name: prod-gateway-config
spec:
  server:
    enableCompression: true
    downstreamKeepaliveRequestLimit: 10000
  httpTimeout:
    backend:
      defaultConnectTimeout: "5s"
      defaultRequestTimeout: "60s"
```

完整可调字段详见 [EdgionGatewayConfig](../configuration/edgion-gateway-config.md)。

### 无需重建 Gateway 即可切换参数

由于 Gateway 通过名称引用 class，可以将 `parametersRef` 指向不同的 `EdgionGatewayConfig`，无需重建 listener。压缩配置变更应用于后续请求；每条 HTTP/1 连接由首个请求捕获 keepalive 请求预算，并在该连接的生命周期内保持不变。

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata:
  name: edgion
spec:
  controllerName: edgion.io/gateway-controller
  parametersRef:
    group: edgion.io
    kind: EdgionGatewayConfig
    name: tuned-gateway-config
```

## 边界情况与注意事项

### 共享资源的部署状态

Kubernetes 中，`EdgionPlugins`、`EdgionStreamPlugins`、`EdgionBackend` 和
`LinkSys` 将每个部署的完整观察结果分别放在 `status.controllers[]` 中。
请按 `controllerName` 选择条目，再读取其 `status.conditions`；一个部署无论接管多少个
class 都只有一条观察结果。LinkSys 的凭据生命周期字段也在该条目的
`status` 内，不再读取顶层 `status.conditions` 或顶层生命周期字段。

每个资源最多保存 32 个部署条目。达到上限时，已有条目仍可更新，新部署不会挤掉其他条目；
Controller 会报告无法写入状态，本地配置处理不受影响。停用部署的条目不会按时间自动清除，
GatewayClass 删除也不会清理；需要操作员修改状态或重建资源。FileSystem 和 etcd
仍按原生状态格式持久化。
Gateway 收到的配置会保留完整 `status`，并包含由 Controller 生成的
`spec.currentStatus`。排查当前部署的路由接纳、Listener 状态或 ACME challenge 时，
应查看这份当前状态；其他部署的成功状态不会授权当前部署提供服务。
该字段是内部诊断和传输内容，不要写入资源 YAML。Route 缺少当前状态或对应的
`Accepted=True` 条目时，不会被数据面接纳。不同独立部署必须使用不同的 controller name 和 GatewayClass；
共用同一身份的副本必须共享选主域和配置视图。

这是发布前的状态格式变更：包含旧 `gatewayClassName` 或 `gatewayClassUid` 字段的
观察条目不会自动迁移，Controller 会暂停该资源的状态持久化，但继续处理本地配置。
仅更新 CRD 不代表旧状态已迁移。如需清理，请协调相关部署后显式重置状态或重建资源；
正常运行期间 Controller 会保留其他部署的观察结果。

### GatewayClass 注意事项

- 多个 class 可以分别引用不同的 EdgionGatewayConfig，但不支持共用一个物理监听端口。
- `controllerName` 在 Gateway API 中是不可变的；如需更换控制器，必须删除并重新创建 GatewayClass。
- 如果 `controllerName` 与 Controller 配置的名称不完全匹配，Edgion 永远不会设置 `Accepted` 状态，引用该 class 的 Gateway 将保持未编程状态。
- `parametersRef` 的 `group` 或 `kind` 错误时会以 `Accepted: False` 拒绝；未设置 `parametersRef` 是有效的，将回退到默认值。
- `EdgionGatewayConfig` 是集群作用域的，因此 `parametersRef` 不包含 `namespace`。
- 共享的 `EdgionGatewayConfig.status` 只报告配置自身的合法性。可见的 `globalPluginsRef` 条目若格式错误（不是合法的对象名或 namespace），或包含不允许在早期阶段使用的 RequestId 来源或条件，错误记录在消费该配置的 GatewayClass 上：`Accepted=False/InvalidParameters`。请在 GatewayClass 状态中查看此类部署局部错误。
- 当本 Controller 无法解析其 EdgionGatewayConfig 声明的引用时，消费它的 GatewayClass 还会报告 `ResolvedRefs=False/InvalidParameters`，消息会列出每个未解析的字段，class 仍为 `Accepted`。该状态可通过 `kubectl describe gatewayclass` 或 `-o yaml` 查看（默认的 `kubectl get` 列只显示 `Accepted`）。覆盖的引用及期间 Gateway 的行为：
  - `globalPluginsRef` 目标不存在（在观察 EdgionPlugins 时）：执行该 class 全局插件的请求返回 `500`。
  - `realIp.trustedIpRefs` 的 IpList 不存在、不是已启用的 IpList，或（启用 ReferenceGrant 校验时）不是 Cluster 可见：该 class 忽略转发头（任一列表不可用时所有可信列表都不生效），客户端 IP 取有效下游对端。即使没有流量，列表可用性变化也会触发 Class 状态更新；仅修改 CIDR 时，新内容直接在 Gateway 生效。
  - `outboundTls` 的 CA Secret 或 ConfigMap 不存在（或 ConfigMap 缺少 `ca.crt`），或客户端证书 Secret 不存在：继承的出站 TLS fail closed（若另一个 EdgionGatewayConfig 也声明了 CA 引用，则 CA 冲突会回退到系统根证书）。Gateway 会从所有 EdgionGatewayConfig（包括没有被任何 class 引用的）合并继承的 TLS 默认值，因此影响可能波及其他 class，不限于本 class。

  存在但缺少所需 key（`ca.crt`、`tls.crt`/`tls.key`）的 Secret 不在此检测范围内，Gateway 在使用时仍会拒绝。`dnsResolver.linkSysRef` 不在检查范围内。
- `EdgionGatewayConfig` 的更改动态生效（无需重启 Gateway）；详见其页面中关于热重载的字段说明。

## 相关文档

- [Gateway 总览](overview.md)
- [监听器](listeners/README.md)
- [EdgionGatewayConfig](../configuration/edgion-gateway-config.md)
- [Preflight 策略](preflight-policy.md)
