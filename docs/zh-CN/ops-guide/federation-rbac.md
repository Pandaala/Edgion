# 联邦 RBAC

Controller 通过评估从实际匹配路由派生出的 `(verb, kind)` 对，对联邦 Center 在 Admin API 上执行的每个操作进行授权。本文档说明授权模型、内置默认策略、启动时生效的开关及常见配置示例。

## 工作原理

每个 Center 请求（盲代理 UI 调用、同步操作、failover）都经过与本地管理请求相同的授权层。Center 被分配受限标识（`CenterRestricted`），其允许的操作由 `[center].rbac` 配置块管理。本地管理员 Token 映射到 allow-all（通配符）策略，Center 授权不影响它。

授权按 `(verb, kind)` 决定：

- **verb**——操作类型：`get`、`list`、`list-keys`、`watch`、`create`、`update`、`delete`、`failover`、`server-info`、`diagnostics` 等。
- **kind**——PascalCase 资源种类（如 `EdgionConfigData`、`HTTPRoute`、`RegionRoute`）。Kind 匹配**区分大小写**；使用规范 PascalCase 拼写。Verb 不区分大小写。

Controller 的 RBAC 规则不按命名空间或对象名称授权。这一限制也适用于 [CLI Token](#cli-token-rbac)。

## 内置默认值（省略 `rbac` 时）

当 `[center]` 已配置但 `rbac` 字段不存在时，会自动应用安全的内置默认策略：

| Verb | Kind | 是否允许 |
|------|------|---------|
| `get`、`list`、`list-keys` | **除 `Secret` 外**的所有资源 | 是 |
| `get`、`list`、`watch`、`list-keys` | `Secret` | **否**——凭据安全 |
| `create`、`update`、`delete` | `EdgionConfigData` | 是 |
| `create`、`update`、`delete` | 任何其他 kind | 否 |
| `list`、`watch`、`failover` | `RegionRoute`（合成标签，非资源 kind） | 是 |
| `server-info` | `NonResource`（合成标签，非资源 kind） | 是 |
| `diagnostics` 及其他 | 任何 | 否 |

关键说明：

- `EdgionTls` 在默认策略下**可读**（TLS 配置，非通过 Secret 暴露的原始密钥材料），只有 `Secret` kind 被排除。
- `EdgionConfigData` 写入授权覆盖**所有**插件元数据，而非仅限 region-route 或 IP-restriction 记录。这是 kind 级粒度的已知限制。
- `RegionRoute` 是合成分类标签。`list` 用于 `GET /api/v1/region-routes/effective`，`watch` 用于联邦订阅，`failover` 用于 POST 故障切换。没有路由使用 `(get, RegionRoute)`。

存在显式 `rbac` 块时，它**完全覆盖**内置默认。不进行合并。

## `center.enabled` 开关

```yaml
center:
  enabled: false   # 默认：true
```

设置 `enabled: false` 后重启 Controller，即可禁用其联邦客户端。`[center]` 下的所有字段（包括 `rbac` 和 `address`）都在启动时读取。修改后需重启所有使用该配置的 Controller 副本。资源更新和证书轮换仍通过各自的 watch 路径动态生效。

## 授权示例

### 1. 默认（省略 `rbac`）

覆盖 Center 的自动化操作（IP-restriction 同步、region-route 同步、failover）以及对除 `Secret` 外所有资源 kind 的读取访问。适合大多数标准部署。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  # rbac 省略——使用内置默认策略
```

### 2. 严格只读

适用场景：Center 仅允许观察资源（用于仪表板/审计目的），无写入权限，无 failover。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: [get, list]
        kinds: [HTTPRoute, GRPCRoute, TCPRoute, Service, EdgionConfigData,
                EdgionGatewayConfig, EdgionTls]
      - verbs: [list, watch]
        kinds: [RegionRoute]
```

注意：明确枚举具体 kind。**不要**对读取 verb 使用 `kinds: ["*"]`——见[安全说明](#安全说明)。

### 3. 仅管理 region-route 和 IP-restriction

适用场景：Center 管理 region-routing 和 IP-restriction 策略（含 region-route failover），但不应读取其他资源。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: [get, list, create, update, delete]
        kinds: [EdgionConfigData]
      - verbs: [failover]
        kinds: [RegionRoute]
```

### 4. 完全控制——附安全警告

适用场景：**仅限受信任的内部部署，Center 运维和 Controller 运维是同一团队，且您已接受以下风险。**

> **警告——启用前请阅读[安全说明](#安全说明)。**
> 通配符读取可能暴露敏感资源。`verbs: ["*"]` 包含写权限。`"*":"*"` 等价于授予 Center 对 Controller 的完全控制权。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: ["*"]
        kinds: ["*"]
```

### 5. 自定义最小权限

适用场景：已启用特定 Center 功能，想精确授予所需权限——不多不少。

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      # Center 同步：读写插件元数据
      - verbs: [get, list, create, update, delete]
        kinds: [EdgionConfigData]
      # 区域 failover
      - verbs: [failover]
        kinds: [RegionRoute]
      # 仪表板读取：仅枚举特定 kind
      - verbs: [get, list]
        kinds: [HTTPRoute, GRPCRoute, Service, EdgionGatewayConfig]
```

## 安全说明

### 读取结果中的敏感信息

在 Kubernetes、文件系统和 etcd 模式下，本地令牌和联邦请求通过 Controller HTTP 接口读取 Secret 时都会得到脱敏视图。排查更新时，对比两次查询的 UID 和 `metadata.resourceVersion`。同一对象的版本变化也可能仅由元数据更新引起，不能据此断定凭据内容已变化或 Gateway 已加载新值。

单条和列表查询保留 Secret 类型和键名，将 `data` 和 `stringData` 中的每个值替换为 `[redacted]`，并标记 `redacted: true`。Secret 响应省略标签和注解，元数据列表也遵循此规则。创建和更新时，带此标记或包含上述占位值的 Secret 会返回 HTTP 400。请使用原始清单写入。现有写权限保持不变。

默认联邦策略拒绝访问 Secret，其他可读资源仍可能包含敏感信息。显式配置的 `rbac` 会替换默认策略。联邦 Watch 目前只接受 `RegionRoute`，即使策略包含通配符，也不能订阅 Secret。

**只列出调用方需要读取的资源类型。** 具体配置见示例 2 和 5。

### 宽泛的写入授权

- 写入授权（`create`、`update`、`delete`）允许 Center 修改所授权 kind 的资源。`EdgionConfigData` 写入授权覆盖**所有**插件元数据对象，而非特定对象。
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

  # 范围有限的读写——管理插件元数据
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
