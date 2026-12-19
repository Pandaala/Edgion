# Secret 管理

Edgion 将 Kubernetes Secret 用于 TLS 证书、插件凭据和 Controller 管理员 Token。本页介绍 Secret 的引用方式、涉及的 Secret 类型、管理员凭据 Secret 以及运维建议。

## Edgion 使用 Secret 的场景

| 用途 | 引用位置 | 典型 Secret 类型 |
|------|---------|-----------------|
| Gateway TLS 证书 | Gateway 的 `listeners[].tls.certificateRefs` | `kubernetes.io/tls` |
| 扩展 TLS（mTLS、密码套件、OCSP） | `EdgionTls.spec.secretRef` 和 `clientAuth.caSecretRef` | `kubernetes.io/tls`（服务端）、`Opaque`（CA） |
| 插件凭据 | `jwt-auth`、`basic-auth`、`openid-connect` 等插件 | `Opaque` |
| 后端认证 | 后端 mTLS 客户端证书 | `kubernetes.io/tls` |
| Controller 管理员 Token | 运维人员创建的 `edgion-admin-credentials`（单个 `token` 键，注入为 `EDGION_ADMIN_TOKEN` 环境变量） | `Opaque` |

### TLS 证书 Secret

标准 Kubernetes TLS Secret 包含 `tls.crt` 和 `tls.key`：

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: my-tls-secret
  namespace: production
type: kubernetes.io/tls
data:
  tls.crt: <base64-encoded-cert>
  tls.key: <base64-encoded-key>
```

用于 mTLS 客户端验证的 CA Secret 持有 CA 证书，通常是包含 `ca.crt` 键的 `Opaque` Secret：

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: client-ca
  namespace: production
type: Opaque
data:
  ca.crt: <base64-encoded-ca-cert>
```

⚠️ 切勿将真实证书或密钥材料提交到源代码控制。上方所有值均为占位符。

## 管理员 Token（`edgion-admin-credentials`）

Controller Admin API 采用**纯 Token** 认证。它从 `edgion-admin-credentials` Secret（命名空间：`edgion-system`）读取单个预共享管理员 Token，该 Secret 仅包含一个键 `token`。
该 Secret 必须由运维人员创建——Controller 不再自动生成。

Kubernetes 推荐方式是使用 `deploy.sh`，该脚本会幂等地创建 Secret 并将其作为 `EDGION_ADMIN_TOKEN` 环境变量注入到 controller Deployment（通过 `token` 键上的 `valueFrom.secretKeyRef`）：

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: edgion-admin-credentials
  namespace: edgion-system
type: Opaque
data:
  token: <base64-encoded-admin-token>
```

```bash
# 运行 deploy.sh 后读取管理员 Token
kubectl -n edgion-system get secret edgion-admin-credentials \
  -o jsonpath='{.data.token}' | base64 -d
```

也可以直接通过 Controller 配置中的顶层 `admin_token` 字段设置 Token（优先从 Secret 注入环境变量，而非明文配置）。

若未配置管理员 Token（且未设置 `cli_tokens`），服务器仍可启动，但所有 Admin API 业务路由返回 **503 fail-close**。
`/health`、`/ready`、`/metrics` 和 `/api/v1/auth/status` 保持可访问。

完整引导矩阵参见 `skills/02-features/02-config/03-auth-bootstrap.md`。

## 管理建议

1. 按用途拆分 Secret，不要把无关凭据塞进一个对象。
2. 使用最小权限 RBAC，限制各 Secret 的可见范围。
3. 在生产环境启用 Secret 轮换策略。
4. 变更 Secret 后，观察引用资源的状态和网关日志，确认变更已生效。

## 故障排查

### 引用 Secret 后 Gateway 或 Route 状态异常

- 确认 Secret 名称和命名空间正确。
- 当 Secret 在其他命名空间时，确认 [ReferenceGrant](./reference-grant.md) 已授权该引用。
- 确认 Secret 键名与消费方期望一致（TLS 使用 `tls.crt`/`tls.key`，CA 使用 `ca.crt`，插件使用各自特定的键）。

### 轮换后的证书是否已经加载？

用 [edgion-cli cert](../edgion-cli.md) 对比 Controller 和指定 Gateway。Controller 要求对应的 Secret 读取权限，仅有 `diagnostics` 权限无法访问。

对比 UID、resourceVersion 和叶证书序列号。`Observed` 表示 Controller 已观察到该 Secret。
`Retained` 表示更新被拒后仍保留旧证书。拒绝原因可查看 `reasons`。
`Loaded` 仅表示已加载的候选证书，具体握手还取决于 SNI 等条件。`timeStatus` 只检查叶证书有效期。
收到 413 时请缩小查询范围或减小分页大小。收到 429 或 Controller 初始化期间的 503 时请稍后重试。
通过本机回环地址查询时同样脱敏。

#### 证书诊断 API

以下示例假设本机使用 HTTP 管理端口。12101 使用 Controller 令牌，12001 使用目标 Gateway 的管理令牌。

```bash
curl -fsS -H "Authorization: Bearer ${EDGION_TOKEN:?}" \
  'http://127.0.0.1:12101/api/v1/diagnostics/certificates?namespace=default&limit=20&offset=0'

curl -fsS -H "Authorization: Bearer ${EDGION_GATEWAY_ADMIN_TOKEN:?}" \
  'http://127.0.0.1:12001/api/v1/diagnostics/certificates/default/my-tls-secret'
```

| GET 路径 | Controller 权限 | 过滤条件 |
|---|---|---|
| `/api/v1/diagnostics/certificates` | `list Secret` | 可选 `namespace`，默认所有命名空间 |
| `/api/v1/diagnostics/certificates/{namespace}/{name}` | `get Secret` | Secret 的命名空间和名称 |

响应中的 `data.role` 为 `Controller` 或 `Gateway`。CLI 会校验目标角色，即使结果为空，角色缺失或不匹配也会报错。

两个接口都接受 `limit`（1–50，默认 20）和 `offset`（0–10000，默认 0）。
从 `data.items` 读取结果，将 `data.nextOffset` 作为下一页偏移量，直到响应省略该字段。
每页独立读取当前状态。匹配超过 10,001 行时，请按命名空间或单个 Secret 缩小范围。

| 每行字段 | 含义 |
|---|---|
| `namespace`、`name`、`uid`、`resourceVersion` | Secret 身份和可用的版本信息。仅修改元数据也可能改变版本号。 |
| `source`、`owner`、`listener`、`referenceIndex` | Controller 中的 Secret，或 Gateway 上来自 EdgionTls、Gateway 的候选证书。原生证书引用索引从 0 开始。 |
| `state`、`lastUpdateRejected`、`reasons` | Controller 显示 `Observed`。Gateway 显示 `Loaded`（已加载）、`Retained`（保留旧证书）、`Unattached`（未挂载）或 `Rejected`（拒绝）。未挂载时也应检查更新拒绝标记。 |
| `certificate` | 叶证书的 `serialNumber`、`subject`、`issuer`、`keyAlgorithm`、`dnsNames`（最多 32 个）、`dnsNamesTruncated`、`notBefore`、`notAfter`、`remainingSeconds`、`timeStatus` 和证书链长度 `chainLength`。无法取得摘要时为 null。 |
| `keyMatchesCertificate` | true 表示密钥匹配，false 表示不匹配，null 表示无法判断。 |

Gateway 的 `lastUpdateRejected=true` 表示最近一次更新被拒，包括首次加载失败、保留旧证书及保留后未挂载的情况。
`Retained` 行的 UID、版本和证书摘要属于保留的旧证书，`reasons` 列出最新一次失败的固定原因类别。
更新成功后拒绝标记清除。原生 Gateway 的无效引用可能在 Controller 处理时被省略，空结果请结合 Listener 的 `ResolvedRefs` 条件排查。
Controller 在查询期间切换运行代会返回 503，请稍后重试。

Controller 包含 TLS 类型的 Secret 和其他带 `tls.crt` 的 Secret。文件模式下，
`AmbiguousSecretIdentity` 表示同名 Secret 同时存在省略命名空间和显式声明 `default` 的两份配置，请先消除歧义再对比版本。

### TLS 握手失败

- 确认证书链与私钥匹配。
- 确认证书未过期。
- 确认客户端发送的 SNI 与证书 SAN 匹配。

### Admin API 返回 401/403/503

- 从 `edgion-admin-credentials` 获取 Token（见上文——由 `deploy.sh` 创建），或显式配置 `admin_token`。503 表示既未配置管理员 Token 也未配置 `cli_tokens`；401 表示提供的 Token 未知；403 表示该 Token 的 RBAC 策略拒绝该操作。

## 常见问题

### Q1：Controller 管理员 Token 存储在哪里？

**A**：存储在 `edgion-system` 命名空间的 `edgion-admin-credentials` Secret（单个 `token` 键）中，由运维人员通过 `deploy.sh` 创建。controller Deployment 将 `token` 值以 `EDGION_ADMIN_TOKEN` 环境变量形式注入。Controller 不再自动生成该 Secret。

### Q2：可以引用其他命名空间的 Secret 吗？

**A**：可以，但必须在 Secret 所在命名空间创建 `ReferenceGrant` 以授权引用。详见[跨命名空间引用](./reference-grant.md)。

### Q3：我的插件报告缺少凭据，但 Secret 已存在。为什么？

**A**：Secret 内部的键名必须与插件期望的字段名匹配。查阅插件文档了解所需键，并确认它们在 Secret 的 `data` 中存在（且为 base64 编码）。

## 相关文档

- [TLS 终结](../gateway/tls/tls-termination.md)
- [EdgionTls](../gateway/tls/edgion-tls.md)
- [mTLS 配置](./mtls.md)
- [跨命名空间引用](./reference-grant.md)
