# ACME 自动证书

> **🔌 Edgion 扩展**
>
> `EdgionAcme` 是 Edgion 自定义 CRD（`edgion.io/v1`），通过 ACME 协议（RFC 8555，如 Let's Encrypt）申请和续期 TLS 证书，并可自动创建/更新匹配的 EdgionTls 和 Secret。不属于标准 Gateway API 规范。

EdgionAcme 在控制器（Controller）侧运行 ACME 客户端：注册账号、验证域名所有权、签发和续期证书，将证书写入 Kubernetes Secret，并可选自动维护 EdgionTls 资源，供 Gateway 使用。

内置 ACME 仅支持 **HTTP-01**，不集成 DNS-01 或 DNS 提供商 API。需要 DNS-01 或通配符证书时，可用 cert-manager 等外部工具签发，再通过 Gateway/EdgionTls 引用其标准 TLS Secret；Edgion 已支持加载和热更新这些 Secret，无需创建 EdgionAcme。

## 概述

证书申请和生效是两个阶段：Secret 更新后，Gateway 才会加载证书。发布结果前，Controller 会重新确认 EdgionAcme 的资源身份、配置版本没有变化，而且自己仍负责该任务；检查失败时不发布结果。这项检查不会撤回已发送给 CA 的请求，也不保证跨资源写入的原子性。

```
EdgionAcme (Controller) --ACME order--> ACME server (Let's Encrypt)
   ├─ HTTP-01: token published in status -> Gateway serves /.well-known/acme-challenge/<token>
   └─ on success: write cert to storage.secretName, update EdgionTls (autoEdgionTls)
```

**校验类型**

- **HTTP-01**：通过 `http://<domain>/.well-known/acme-challenge/<token>` 访问验证所有权。适合一个或多个非通配符域名；Gateway 的 HTTP 监听器必须可从公网访问。

**当前限制**

- 仅支持 **ECDSA** 证书（`ecdsa-p256` / `ecdsa-p384`）。
- 内置 ACME 独立管理账号和证书；也可直接加载 cert-manager 签发的 TLS Secret。

## 快速开始

### 前置条件

- Controller 已部署且具有读写 EdgionAcme、Secret 和 EdgionTls 的权限。
- HTTP-01 时：需要可访问的 HTTP 监听器（通常 80 端口），且域名解析到该 Gateway。
  可以保持 [HTTP 到 HTTPS 重定向](../http-to-https-redirect.md) 开启。`challenge.gatewayRef` 选中的 HTTP 监听器会优先直接响应匹配的有效挑战，其他已准入请求仍会重定向。

### 最小示例（HTTP-01，staging）

先使用 Let's Encrypt **staging** 验证流程——staging 的速率限制宽松，但签发的证书不受信任：

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: example-acme
  namespace: production
spec:
  # Let's Encrypt STAGING——仅用于测试（签发不受信任的证书）。
  server: "https://acme-staging-v02.api.letsencrypt.org/directory"
  email: admin@example.com
  privateKeySecretRef:
    name: example-acme-account
  domains:
    - example.com
    - www.example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: example-com-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

签发成功后，将 `server` 改为生产目录 `https://acme-v02.api.letsencrypt.org/directory`（省略 `server` 时默认使用）以获取受信任的证书。

创建后，Controller 注册 ACME 账号（将密钥存入 `privateKeySecretRef`），运行校验，将证书写入 `storage.secretName`，并创建/更新 EdgionTls。

## 配置参数

### 基础参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `server` | String | Let's Encrypt 生产目录 | ACME 目录 URL，测试时使用 staging URL |
| `email` | String | **必填** | ACME 账号注册的联系邮箱 |
| `privateKeySecretRef` | Object | **必填** | 存储 ACME **账号**私钥的 Secret，不存在时 Edgion 自动创建；已有凭据时复用 |
| `domains` | Array\<String\> | **必填** | 申请的域名；不支持通配符域名 |
| `keyType` | Enum | `ecdsa-p256` | 证书密钥算法。可选值：`ecdsa-p256` \| `ecdsa-p384` |
| `challenge` | Object | **必填** | 校验配置；见[校验配置](#校验配置) |
| `renewal` | Object | （见下文默认值） | 续期时机；见[续期](#续期与重试renewal) |
| `externalAccountBinding` | Object | none | 部分 ACME 提供商（如 ZeroSSL）要求的外部账号绑定；见[外部账号绑定](#外部账号绑定) |
| `storage` | Object | **必填** | 已签发证书的存储位置；见[证书存储](#证书存储storage) |
| `autoEdgionTls` | Object | （已启用） | 自动创建/更新 EdgionTls；见[自动 EdgionTls](#自动-edgiontlsautoedgiontls) |

> 请用两个不同的 Secret 分别存放 `privateKeySecretRef`（ACME **账号**密钥）和 `storage.secretName`（签发的**证书**及其私钥）。续期时 Controller 会复用账号密钥。

`privateKeySecretRef` 和 `externalAccountBinding.keySecretRef` 接受 `name`，以及可选的
`namespace`、`group` 和 `kind`。仅支持 Kubernetes 核心 API 的 Secret：
`group` 应省略或设为 `""`，`kind` 应省略或设为 `Secret`；省略 `namespace`
时使用 EdgionAcme 所在命名空间。其他组或类型会产生 `Accepted=False`，以及原因
为 `InvalidKind` 的 `ResolvedRefs=False`，并阻止账号恢复、注册及凭据 Secret
读写。系统不会用同名 Secret 替代不支持的目标类型。

新建的账号 Secret 仅在与 EdgionAcme 同命名空间且 EdgionAcme 有 UID 时设置其
所有者引用。跨命名空间的账号 Secret 不设置该引用；账号不再使用后需由操作员清理，
删除 EdgionAcme 不会通过垃圾回收删除这些 Secret。

### 校验配置

`challenge` 仅支持 `type: http-01`，必须指定 `gatewayRef`。其他校验类型和未知字段会被拒绝。

**HTTP-01**（`type: http-01`）：

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `gatewayRef` | Object | **必填** | 提供校验响应的 Gateway HTTP 监听器引用；可用 `namespace`、`sectionName` 和 `port` 缩小目标范围 |
| `waitInsteadOfSelfCheck` | Duration | 省略时自动自检 | 跳过自检，等待指定时长再通知 CA。须小于 `10m`，`0s` 表示立即通知 |

只有被选中的明文 HTTP 监听器可以响应。若同时设置 `sectionName` 和
`port`，两者必须同时匹配。跨命名空间引用需要 `ReferenceGrant` 允许
`edgion.io/EdgionAcme` 引用 `gateway.networking.k8s.io/Gateway`；
`allowedRoutes` 不适用于 EdgionAcme。

Controller 将 token 发布到 `status.activeChallenges`；仅当挑战尚未过期、域名和 token 匹配、且请求到达选定的 HTTP 监听器时，Gateway 才响应 `http://<domain>/.well-known/acme-challenge/<token>`，校验结束后停止拦截该路径。

**升级提示**：默认行为已从固定等待 5 秒改为 HTTP 自检。Controller 使用系统 DNS 解析每个待验证域名，直连公网 HTTP 80 端口。自检禁止私网地址，不使用环境代理，也不跟随重定向。每次请求最多 5 秒，所有域名必须连续三轮都返回 HTTP 200 和完全匹配的验证正文，轮次间隔 2 秒。HTTP 请求和轮次间隔共用 2 分钟预算，等待 Kubernetes 恢复权限检查的时间另计。自检成功也不能证明所有 Gateway 副本均已就绪。

若超时，Controller 不会通知 CA，会尝试清理挑战并按现有策略重试。本次已占用的首次签发次数不会退还。可查看 `status.lastFailureReason`，检查 Controller 的 DNS、出站访问和 Gateway 的监听器配置。

若公网可达，但集群内无法回访公网入口或域名在集群内解析为私网地址，可显式设置等待时长。以下示例保留原来的 5 秒等待。此时由操作员估算传播时间，等待过短仍可能导致 CA 验证失败。

```yaml
spec:
  challenge:
    type: http-01
    gatewayRef:
      name: public-gateway
    waitInsteadOfSelfCheck: 5s
```

### 续期与重试（renewal）

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `renewal.renewBefore` | Duration | 未设置 | 可选的最小续期提前量 |
| `renewal.checkInterval` | Duration | `24h` | 最长检查间隔，必要时会缩短至续期时间。设为零时按 5 分钟处理。 |
| `renewal.failBackoff` | Duration | `5m` | 失败后的基础等待时间。连续失败时，每次等待时间乘以 4。 |

默认在证书剩余有效期为实际总有效期的三分之一时开始续期。设置 `spec.renewal.renewBefore: 336h` 可为续期至少预留 14 天。这样，21 天证书使用 7 天后开始续期，90 天证书仍在使用 60 天后开始续期。若保底时间达到或超过总有效期或发布时的剩余有效期，Controller 会忽略该保底值，避免刚发布就再次签发。因此，6 天证书仍在使用 4 天后开始续期。

为避免短时间内反复下单，Controller 会让证书至少使用 24 小时或发布时可用时长的三分之一，取较短者。这项限制优先于保底时间。例如，保底为 14 天，证书发布时还剩 14 天 10 分钟，则使用 1 天后才开始续期。

**升级前**请先更新 CRD，并检查所有显式设置的 `renewBefore`。该字段由固定提前量改为最小提前量。例如，90 天证书设置 `168h`，升级前提前 7 天续期，升级后提前 30 天续期。若资源已保存旧的 `renewBefore: 720h`，可删除该字段以使用无保底值的自动策略。

首次签发在同一配置版本下最多尝试 5 次。默认情况下，两次尝试之间依次等待 5 分钟、20 分钟、80 分钟和 5 小时 20 分钟。

当 `status.secretName` 与当前 `storage.secretName` 一致且 `status.certificateNotAfter` 有效时，Controller 会持续重试续期，即使旧证书已经过期。到期前，等待时间最多取剩余有效期的一半，再将间隔限制在 5 分钟到 24 小时之间。过期后仍按同样的上下限退避。重启或切换 Leader 后，Controller 会遵守已记录的 `status.scheduler.nextRetryAt`。

若旧状态缺少证书信息且已用完 5 次尝试，请先核实目标 Secret，再[手动触发](#手动触发)。

### 外部账号绑定

部分 ACME 提供商（如 ZeroSSL）要求外部账号绑定（EAB）以将新账号与已有账号关联：

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `externalAccountBinding.keyId` | String | **必填（存在时）** | 提供商的 EAB 密钥标识符 |
| `externalAccountBinding.keySecretRef` | Object | **必填（存在时）** | 引用一个 Kubernetes Secret，其 `hmacKey` 数据条目存储提供商提供的 base64url 编码 HMAC 密钥 |

创建 Secret：

```bash
kubectl create secret generic eab-hmac-key \
  --from-literal=hmacKey="<提供商提供的-base64url-编码-hmac-密钥>" \
  -n production
```

```yaml
externalAccountBinding:
  keyId: "your-eab-key-id"
  keySecretRef:
    name: eab-hmac-key
    namespace: production
```

Let's Encrypt 不需要 EAB，完全省略 `externalAccountBinding` 即可。

### 证书存储（storage）

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `storage.secretName` | String | **必填** | 在 EdgionAcme 所在命名空间中存储 `tls.crt` 和 `tls.key` 的 Secret 名称 |

首次签发时，请选择尚未使用的名称。Controller 会创建 TLS Secret 并记录 EdgionAcme 的名称和 UID。续期时，只有标记为 ACME 管理且记录的名称和 UID 均匹配的 TLS Secret 才会被更新。归属冲突时，Controller 保留原 Secret，将 EdgionAcme 的阶段设为 `Failed`。可查看 `status.lastFailureReason` 了解原因。

删除 EdgionAcme 后，证书 Secret 会保留。同名重建的 EdgionAcme 会获得新的 UID。此时，或需要替换手工创建的 Secret、缺少归属信息的旧版 Secret 时，请为 `storage.secretName` 选择新名称。

修改 `storage.secretName` 后，旧证书的 `Ready` 状态可能仍然保留。如果尚未进入续期窗口，即使通过 Admin 触发，新 Secret 也可能要等到续期时才会创建。请保留现有引用，逐项确认以下条件。

1. `status.phase` 为 `Ready`。
2. `status.secretName` 与新的 `spec.storage.secretName` 一致。
3. 签发资源所在命名空间中已存在新的 TLS Secret，证书在有效期内、覆盖预期域名，且与私钥匹配。

全部确认后再切换手动配置的证书引用。确认没有使用方仍在引用旧 Secret 后，方可清理。

### 自动 EdgionTls（autoEdgionTls）

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `autoEdgionTls.enabled` | Boolean | `true` | 是否为已签发证书创建/更新 EdgionTls |
| `autoEdgionTls.name` | String | `acme-<EdgionAcme 名称>` | 自动创建的 EdgionTls 名称 |
| `autoEdgionTls.parentRefs` | Array\<Object\> | none | 自动创建的 EdgionTls 附加到的 Gateway 监听器 |

## 常见配置场景

### 1. 多域名证书（HTTP-01）

单个 EdgionAcme 可以在一张证书（SAN 列表）中覆盖多个非通配符域名：

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: multi-domain-acme
  namespace: production
spec:
  email: admin@example.com
  privateKeySecretRef:
    name: multi-domain-acme-account
  domains:
    - example.com
    - www.example.com
    - api.example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: multi-domain-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

每个域名都必须解析到 Gateway 并通过各自的 HTTP-01 校验。

### 2. 生产签发（Let's Encrypt prod）

省略 `server` 默认使用生产目录。**注意速率限制**——先使用 staging 验证（见快速开始），再应用生产资源：

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: example-acme-prod
  namespace: production
spec:
  # 省略 server -> 默认使用 Let's Encrypt 生产目录。
  email: admin@example.com
  privateKeySecretRef:
    name: example-acme-account
  domains:
    - example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: example-com-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

## 手动触发

修复 DNS 或网络问题后，可通过 Admin API 请求立即重新检查签发或续期条件。下一次尝试前，Admin 触发会重置当前 spec generation 的持久化重试预算，并跳过已有失败的退避等待。仅修改 metadata 注解（包括 `edgion.io/trigger`）不构成签发命令，也不会重置预算；修改 spec 会开启新 generation。

Admin 触发仍需通过资源有效性和 HTTP-01 监听器授权检查；若证书处于 `Ready` 且未进入计算出的续期窗口，不会强制重新签发。成功响应只表示请求已入队，请查看 `status.phase` 和 `status.lastFailureReason` 确认后续结果。

### Admin API

> **需要认证**：将 `EDGION_TOKEN` 设置为 Controller 接受的 Bearer Token。若使用 `edgion-cli gen-token`，还需将其输出的 SHA-256 配置到 Controller 的 `cli_tokens`，并授予对 `Service` 的 `acme-trigger` 权限；仅生成 token 不会自动注册。详见[联邦 RBAC — CLI Token RBAC](../../federation-rbac.md#cli-token-rbac)。

将下面的地址替换为运行 ACME 服务的 leader Controller Admin 地址。当前 `edgion-cli` 没有 `acme trigger` 子命令，请使用以下 HTTP 请求：

```bash
curl -X POST "http://<controller-admin>:12101/api/v1/services/acme/<namespace>/<name>/trigger" \
  -H "Authorization: Bearer $EDGION_TOKEN"
```

成功响应：

```json
{
  "success": true,
  "data": "ACME check triggered for production/example-acme"
}
```

如果 ACME 服务未在被访问的副本上运行（例如未持有 leadership 的副本），请求不会入队，API 返回 HTTP 503 和以下响应。请改用 leader Controller 的 Admin 地址；若 leader 的服务尚未就绪，待就绪后重试：

```json
{
  "success": false,
  "error": "ACME service not running; trigger for production/example-acme was not queued"
}
```

## 状态与排查

### 状态阶段（status.phase）

| 阶段 | 说明 |
|------|------|
| `Pending` | 尚未签发证书——等待首次签发或重试 |
| `Issuing` | ACME 订单进行中（校验或签发中） |
| `Ready` | 证书已签发且有效 |
| `Renewing` | 续期进行中 |
| `Failed` | 最近一次尝试失败。查看 `status.scheduler.nextRetryAt` 了解下次重试时间。首次签发次数耗尽或证书归属冲突时，修复原因后修改 spec 或[手动触发](#手动触发)。 |

### 常用状态字段

- `status.certificateSerial`、`status.certificateNotBefore`、`status.certificateNotAfter`——当前证书的序列号、生效时间和到期时间（RFC 3339）
- `status.lastFailureReason`、`status.lastFailureTime`——最近一次失败的详情
- `status.secretName`、`status.edgionTlsName`——当前使用的 Secret 和 EdgionTls
- `status.accountUri`——已注册的 ACME 账号 URI
- `status.scheduler`——只读恢复检查点，包含观察到的 spec generation、预留尝试的 ID 和已消耗次数、尝试开始时间及下次重试时间

### 常见问题

1. **HTTP-01 失败**——确认域名已解析到 Gateway 且其 HTTP 端口（通常 80）可从公网访问。Gateway 必须通过 List-Watch 接收到已发布的 token 并响应 `/.well-known/acme-challenge/<token>`。
2. **长期处于 `Failed`**——查看 `status.lastFailureReason`，修复原因后使用[手动触发](#手动触发)重新发起并重置重试计数器。
3. **通配符请求被拒绝**——内置 HTTP-01 不支持通配符；请使用 cert-manager 等外部工具签发，并引用生成的 TLS Secret。
4. **被 ACME 服务器限速**——测试时切换到 staging 目录；Let's Encrypt 生产环境有严格的每域名限制。

## 获取帮助

如遇问题：

1. 检查上方的状态与排查部分
2. 检查 Controller 日志（ACME 在 leader Controller 上运行）
3. 在 GitHub 提交 issue

## 相关文档

- [EdgionTls 扩展](./edgion-tls.md)
- [TLS 终结](./tls-termination.md)
- [HTTPS 监听器](../listeners/https.md)
- [联邦 RBAC](../../federation-rbac.md)
