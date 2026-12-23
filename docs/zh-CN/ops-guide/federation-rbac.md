# 联邦 RBAC

> **升级提醒：联邦默认权限已变更**
>
> 如果此前省略了 `center.rbac`，请在升级前为每个成员集群显式配置权限，并重启所有 Controller 副本。否则读取、订阅和区域故障切换都会被拒绝。已有显式规则的授权范围保持不变。

建议从[只读观察区域路由](#推荐授权)开始，按成员集群实际委托给 Center 的操作逐项授权。

## 工作原理

Controller 通过 `center.rbac` 控制 Center 代理的 Admin API 请求和区域 Watch 订阅。本地管理员 Token 仍拥有完整权限。清空授权后，联邦注册、心跳和统计上报仍可运行。如需停止连接，请设置 `center.enabled: false`。

授权按 `(verb, kind)` 决定：

- **verb**——操作类型：`get`、`list`、`list-keys`、`watch`、`create`、`update`、`delete`、`failover`、`server-info`、`diagnostics` 等。
- **kind**——PascalCase 资源种类（如 `EdgionConfigData`、`HTTPRoute`、`RegionRoute`）。Kind 匹配**区分大小写**；使用规范 PascalCase 拼写。Verb 不区分大小写。

Controller 的 RBAC 规则不按命名空间或对象名称授权。这一限制也适用于 [CLI Token](#cli-token-rbac)。

## 默认权限

省略 `center` 时，Controller 不启用联邦。启用后，mTLS 负责验证对端身份，只有 `center.rbac.allow` 中的规则授予业务权限。省略 `rbac`、设为 `null`、配置 `rbac: {}` 或 `rbac: {allow: []}` 均不授予任何业务权限。

已连接的 Center 仍可通过 `GET /api/v1/access` 查看自身权限。请以 Center 身份核对，本地管理员 Token 查到的是管理员自己的权限。Admin API 拒绝操作时返回 HTTP 403，Watch 被拒绝时返回 `Forbidden`。公开探针不受影响。

## `center.enabled` 开关

```yaml
center:
  enabled: false   # 默认：true
```

设置 `enabled: false` 后重启 Controller，即可禁用其联邦客户端。`[center]` 下的所有字段（包括 `rbac` 和 `address`）都在启动时读取。修改后需重启所有使用该配置的 Controller 副本。资源更新和证书轮换仍通过各自的 watch 路径动态生效。

## 推荐授权

### 只读观察区域路由

联邦客户端证书的主体备用名称（SAN）中必须有且仅有一个 SPIFFE URI，路径须与 `/controllers/<cluster>/<name>` 一致。本例可用 `spiffe://example.org/controllers/prod/ctrl-1`，请将 `example.org` 替换为实际信任域。`edgion-cli` 生成的普通 Gateway 客户端证书不含该 URI。身份缺失或不匹配时，联邦客户端无法启动，此时尚未进入 RBAC 授权阶段。

建议先使用以下配置，查看生效的路由、引用区域设置的对象、区域变更订阅和 Controller 就绪状态。请替换连接信息和证书路径，移除不需要的规则。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  enabled: true
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/federation/controller.crt
        key: certs/federation/controller.key
        ca: certs/federation/ca.crt
  rbac:
    allow:
      - verbs: [list, watch]
        kinds: [RegionRoute]
      - verbs: [server-info]
        kinds: [NonResource]
```

### 按操作选择权限

| 操作 | Verb | Kind |
|---|---|---|
| 查看生效的路由和引用区域设置的对象 | `list` | `RegionRoute` |
| 订阅区域变更 | `watch` | `RegionRoute` |
| 查看 Controller 身份和就绪状态 | `server-info` | `NonResource` |
| 列出区域设置的键并查看详情 | `list`、`get` | `EdgionConfigData` |
| 预览和执行区域故障切换 | `failover` | `RegionRoute` |
| 浏览其他资源 | `get`、`list`，按需添加 `list-keys` | 逐一列出所需种类，如 `HTTPRoute` |
| 管理配置对象 | 仅授予需要的 `create`、`update`、`delete` | `EdgionConfigData` |

### 区域故障切换

如果还需要查询区域设置并切换目标，请将以下两条规则追加到上方**同一个** `center.rbac.allow` 列表。区域设置的键列表接口使用 `list`。这两项读取权限覆盖**所有** ConfigData 类型。

```yaml
      - verbs: [get, list]
        kinds: [EdgionConfigData]
      - verbs: [failover]
        kinds: [RegionRoute]
```

专用切换接口校验源对象的前置条件后，更新 `ClusterRegionSetting`。仅执行故障切换时，无需授予通用写权限。

### 按需写入配置

如果 Center 需要更新已有 IP 列表，可在所需读取权限之外，仅追加以下 `update` 规则。只有在 Center 还负责创建或删除对象时，才添加相应操作。授权前请核对[写入范围](#宽泛的写入授权)。如果必须限制 Center 只能修改 IP 列表，请保持通用写权限关闭，当前 RBAC 无法实现这种限制。

```yaml
      - verbs: [update]
        kinds: [EdgionConfigData]
```

修改后重启成员集群的所有 Controller 副本。通过 `GET /api/v1/access` 核对各资源允许的操作，以及 `regionRoute.watch`、`regionRoute.failover` 等权限。

## 安全说明

### 读取结果中的敏感信息

在 Kubernetes、文件系统和 etcd 模式下，本地令牌和联邦请求通过 Controller HTTP 接口读取 Secret 时都会得到脱敏视图。排查更新时，对比两次查询的 UID 和 `metadata.resourceVersion`。同一对象的版本变化也可能仅由元数据更新引起，不能据此断定凭据内容已变化或 Gateway 已加载新值。

单条和列表查询保留 Secret 类型和键名，将 `data` 和 `stringData` 中的每个值替换为 `[redacted]`，并标记 `redacted: true`。Secret 响应省略标签和注解，元数据列表也遵循此规则。创建和更新时，带此标记或包含上述占位值的 Secret 会返回 HTTP 400。请使用原始清单写入。现有写权限保持不变。

逐一列出需要读取的资源种类，避免授予通配符读取权限或 Secret 权限。其他资源也可能包含敏感信息。即使使用通配符授权，联邦 Watch 也只接受 `RegionRoute`。

### 宽泛的写入授权

- 每项写权限都覆盖 Controller 可写范围内该种类的全部对象。`EdgionConfigData` 包括 `ProxyProtocolTrust`、`WafPolicy`、`WafRuleBundle`、`Selector`、`RequestAccessUrlAllowList`、`KeyList`、`IpList` 和 `ClusterRegionSetting` 等。RBAC 无法按 `spec.data.type` 限制授权，写入者能改变其他工作负载使用的信任策略或 WAF 规则。
- `server-info` 和 `diagnostics` 会暴露进程和配置详情。

### Kubernetes Secret 写入范围

默认联邦策略拒绝对 Secret 的读写。本地管理员 Token 拥有全部权限。`cli_tokens` 或显式 `center.rbac` 规则可以授予 Secret 的 `create`、`update` 或 `delete` 权限，对应的通配符也会生效。读取结果脱敏不限制这些写操作。

在标准 Kubernetes 部署中，Controller 使用自己的 ServiceAccount 执行写入。调用者个人的 Kubernetes RoleBinding 不参与这次授权。`watch_namespaces` 是整个 Controller 共用的范围，默认值 `[]` 表示所有命名空间。集群还会检查 Controller 的权限。

例如，假设 Controller 可以更新 `test` 和 `prod` 中的 Secret。即使某个 CI 任务平时只部署到 `test`，持有 `update Secret` 权限的令牌也能请求更新 `prod` 的凭据。成功日志记录操作和目标，无法据此确定调用令牌或最终用户。

如果业务团队只应管理 `test`，请让团队使用自己的 Kubernetes 身份，通过 `test` 中的 [RoleBinding](https://kubernetes.io/docs/reference/access-authn-authz/rbac/#rolebinding-and-clusterrolebinding) 授予所需权限，直接调用 Kubernetes API。收紧 Controller 自身的 Secret 写权限前，请核对内部 CA 轮换、ACME 证书和托管凭据所需的命名空间及操作。

### 规范 kind 大小写

`rbac` 块中的 Kind 名称与规范 PascalCase Kind 名称**区分大小写**匹配。小写或别名拼写（如 `edgionconfigdata`、`httpRoute`）永远静默不匹配。始终使用规范形式：`EdgionConfigData`、`HTTPRoute`、`GRPCRoute`、`RegionRoute`、`Service`、`EdgionTls` 等。

---

## CLI Token RBAC

仅向平台管理员和受信任的自动化任务提供 Controller Admin API 访问权限。任何 HTTP 客户端都可以使用 CLI Token。请为每个任务单独发放令牌，只授予必要的操作和资源类型，避免共享管理员 Token。

**不要向需要按命名空间隔离的业务用户发放 Controller Token。** 即使任务指定了 `-n test`，持有者仍可选择其他命名空间。详见 [Kubernetes Secret 写入范围](#kubernetes-secret-写入范围)。

授权模型与[Center RBAC](#工作原理)相同：每个 Token 携带 `[center].rbac` 风格的 `FedRbacConfig`（相同的 `verbs × kinds` 分类法，相同的默认拒绝行为，相同的规范大小写规则）。Verb 和 kind 的完整列表及大小写规则见上方[工作原理](#工作原理)。

### 生成 Token

```bash
# 1. 生成新 Token（32 字节 CSPRNG，URL-safe base64，edg_ 前缀）
edgion-cli gen-token
```

输出：

```
Token (use with --token or EDGION_TOKEN):
  edg_<base64url>

SHA-256 (paste into controller cli_tokens[].token_sha256):
  <64 lowercase hex chars>
```

SHA-256 是对**完整的 `edg_` 前缀 Token** 计算的——即作为 `Authorization: Bearer <token>` 发送的完整字符串。这是要粘贴到配置中的值。

### Controller 配置

在 Controller YAML 配置中添加 `cli_tokens` 块（可与 `center` 和 `admin_token` 共存）：

```yaml
cli_tokens:
  # 只读——适合监控管道
  - name: monitor-bot
    token_sha256: "<gen-token 生成的 SHA-256>"
    rbac:
      allow:
        # 枚举具体 kind；对读取 verb 切勿使用 kinds: ["*"]。
        - verbs: [get, list]
          kinds: [HTTPRoute, GRPCRoute, TCPRoute, Service,
                  EdgionGatewayConfig, EdgionTls, EdgionConfigData]

  # 可写入所有 EdgionConfigData 类型，包括 WAF 和 PROXY 信任策略。
  - name: plugin-manager
    token_sha256: "<gen-token 生成的 SHA-256>"
    rbac:
      allow:
        - verbs: [get, list, create, update, delete]
          kinds: [EdgionConfigData]
```

修改配置后重启 Controller。标准 Kubernetes 部署可执行：

```bash
kubectl -n edgion-system rollout restart deployment/edgion-controller
kubectl -n edgion-system rollout status deployment/edgion-controller
```

### 使用 CLI Token

```bash
# 通过标志（仅长选项；-t 已被 --target 占用）
edgion-cli --token edg_<base64url> get httproute

# 通过环境变量（CI 推荐方式——避免 Token 出现在 shell 历史记录中）
export EDGION_TOKEN=edg_<base64url>
edgion-cli get httproute -n production
```

优先级：`--token` > `EDGION_TOKEN` > 缓存的登录 Token（`~/.edgion/token`，由 `edgion-cli login --token` 写入）。

验证是惰性的：第一个真实请求返回 `401 Unauthorized`（未知 Token）或 `403 Forbidden`（权限不足）。唯一的公开认证端点是 `GET /api/v1/auth/status`。

### 安全说明

**1. 同时限制操作和资源类型。**
`verbs: ["*"]` 覆盖规则所列类型的全部操作。同时配置 `kinds: ["*"]` 会授予完整管理员权限。请明确列出每个任务所需的操作和类型。

**2. 限制读取权限。**
Secret 的 HTTP 读取仍会显示名称和版本。详见[读取结果中的敏感信息](#读取结果中的敏感信息)。

**3. Verb 和 Kind 字符串使用规范大小写。**
Verb 字符串不区分大小写匹配（`get`、`GET`、`Get` 均有效）。Kind 字符串与规范 PascalCase Kind 名称**区分大小写**匹配。大小写错误的 kind（如 `edgionconfigdata`）永远静默不匹配任何请求。始终使用规范 PascalCase：`EdgionConfigData`、`HTTPRoute`、`Service` 等。

**4. Token 轮换。**
在配置中替换 `token_sha256`，然后重启每个 Controller 副本。每个实例在退出前仍使用启动时读取的 Token 表；只有所有实例都以新配置重启后，撤销才全部生效。新 `edg_` Token 的分发应与此次滚动更新协调。

**5. `--token` 和 `EDGION_TOKEN` 适用于 CI/自动化。**
它们**不**修改 `~/.edgion/token`（无缓存——每次调用是临时的）。缓存的登录 Token 不受影响。建议使用 `EDGION_TOKEN` 而非 `--token`，以避免 Token 泄露到 shell 历史记录或进程列表中。

**6. 迁移：无认证模式已移除。**
以前绕过认证的部署，现在必须配置 `admin_token`（或 `EDGION_ADMIN_TOKEN`）和/或 `cli_tokens`。两者均未设置时，Admin API 以 503 失败关闭。纯 Token 认证模型及升级路径见 [Controller 配置](configuration/controller-config.md#认证)。

**7. `list-keys` 会暴露资源名称。**
`list-keys` verb 即使未授予完整的 `get` 或 `list` 访问权限，也会暴露资源名称（以及 namespace/kind 元数据）。如果资源名称的存在是敏感信息，将 `list-keys` 视为读取授权并明确枚举 kind，而非使用 `kinds: ["*"]`。

**8. `EDGION_TOKEN` / `--token` 不使用缓存的会话 Token。**
这些路径完全绕过 `ensure_auth`，不读取也不写入 `~/.edgion/token`。每次调用对本地 Token 缓存完全无状态。

**9. 测试接口仅用于隔离的测试环境。**
Controller 仅在启用 `--test-mode` 时注册批量清理和调试接口，仍会检查 `NonResource` 上的 `wipe-all` 或 `debug` 权限。`wipe-all` 可删除包括 Secret 在内的多种资源。请勿在生产环境启用测试模式。

### 配置 schema 参考

完整字段参考和两 Token 示例，见 [Controller 配置](configuration/controller-config.md#cli_tokens----静态-cli-token)。

---

## 相关文档

- [Controller 配置](configuration/controller-config.md)
- [edgion-cli](edgion-cli.md)
