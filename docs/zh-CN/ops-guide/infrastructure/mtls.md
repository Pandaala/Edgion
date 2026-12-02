# mTLS 配置

> **🔌 Edgion 扩展**
>
> 下行（客户端→Gateway）的 mTLS 通过 `EdgionTls` CRD 配置，不属于标准 Gateway API 规范。

配置双向 TLS（mTLS），使 Gateway 在呈现自身服务端证书的同时也验证客户端证书。Edgion 在两个独立的地方支持 mTLS：**数据面**（客户端 → Gateway）通过 `EdgionTls` 配置，**控制面**（Controller ↔ Gateway gRPC）通过 `conf_sync_security` 配置。

## 概述

单向 TLS 中，客户端验证服务端。mTLS 添加了反向检查：服务端也根据受信任 CA 验证客户端证书。

```
one-way TLS:   client ──verify server cert──► Gateway
mTLS:          client ──verify server cert──► Gateway
               client ◄──verify client cert── Gateway
```

完整的 `EdgionTls` schema（TLS 版本控制、密码套件、OCSP、会话管理）详见 [EdgionTls](../gateway/tls/edgion-tls.md)。本页重点介绍与 mTLS 相关的字段。

## 配置

在 `EdgionTls` 资源中添加 `clientAuth` 块，并将其附加到 HTTPS 监听器，即可启用 mTLS。

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: mtls-config
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret              # 服务端证书
  clientAuth:
    mode: Mutual                     # 要求有效的客户端证书
    caSecretRef:
      name: client-ca                # 签发受信任客户端证书的 CA
```

### clientAuth 参数参考

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `mode` | Enum | `Terminate` | 客户端认证模式（见下文） |
| `caSecretRef` | Object | none | CA 证书 Secret。`mode` 为 `Mutual` 或 `OptionalMutual` 时**必填** |
| `verifyDepth` | Integer | `1` | 证书链验证深度（1-9） |
| `allowedSans` | Array\<object\> | none | 带类型的 Subject Alternative Name 允许列表（`type` + `value`） |
| `allowedCns` | Array\<String\> | none | Common Name 允许列表 |

#### `clientAuth.mode` 取值说明

| 模式 | 说明 |
|------|------|
| `Terminate` | 单向 TLS：只验证服务端证书（默认） |
| `Mutual` | 双向 TLS：客户端**必须**提供有效证书 |
| `OptionalMutual` | 可选双向 TLS：客户端证书可选，但提供时会被验证 |

### 将 EdgionTls 附加到监听器

在 HTTPS 监听器的 `certificateRefs` 中引用 `EdgionTls` 资源，并设置 `cert-provider` 选项，使 Gateway 使用扩展 TLS 栈：

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: main-gateway
  namespace: production
spec:
  gatewayClassName: edgion
  listeners:
    - name: https
      port: 443
      protocol: HTTPS
      tls:
        options:
          edgion.io/cert-provider: "edgion-tls"
        certificateRefs:
          - group: edgion.io
            kind: EdgionTls
            name: mtls-config
```

## CA 证书 Secret

CA Secret 持有签发受信任客户端证书的 CA 证书：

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

⚠️ 切勿将真实证书或密钥材料提交到源代码控制。上方的值均为占位符。

## 常见场景

### 1. 严格 mTLS（强制要求客户端证书）

每个客户端必须提供由受信任 CA 签发的证书，否则握手被拒绝：

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: strict-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: Mutual
    caSecretRef:
      name: client-ca
---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: main-gateway
  namespace: production
spec:
  gatewayClassName: edgion
  listeners:
    - name: https
      port: 443
      protocol: HTTPS
      tls:
        options:
          edgion.io/cert-provider: "edgion-tls"
        certificateRefs:
          - group: edgion.io
            kind: EdgionTls
            name: strict-mtls
```

### 2. 可选 mTLS（提供时验证）

允许已认证和匿名客户端同时访问，但验证任何提供的证书——适合分阶段推出时使用：

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: optional-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: OptionalMutual
    caSecretRef:
      name: client-ca
```

### 3. 限制允许的客户端身份

在 `Mutual` 模式上进一步通过允许的客户端 SAN 或 CN 进行限制：

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: restricted-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: Mutual
    caSecretRef:
      name: client-ca
    verifyDepth: 2
    allowedSans:
      - type: DNS
        value: "client.example.com"
    allowedCns:
      - "Trusted Client"
```

## 使用 curl 测试

```bash
curl --cert client.crt --key client.key \
     --cacert server-ca.crt \
     https://api.example.com/api
```

`mode: Mutual` 时，没有有效客户端证书的客户端在 TLS 握手阶段被拒绝。

## 常见问题

### Q1：握手失败，提示"certificate required"。什么原因？

**A**：监听器处于 `Mutual` 模式，客户端未提供证书，或提供的证书不是由 `caSecretRef` 中 CA 签发的。请确认客户端证书链接到该 CA，且 `caSecretRef` 指向正确的 Secret。

### Q2：我的 `EdgionTls` 资源被忽略了——Gateway 使用了普通证书。为什么？

**A**：监听器必须通过 `tls.options."edgion.io/cert-provider": "edgion-tls"` 主动开启。没有该选项，监听器会回退到内置的 `certificateRefs` 处理，`EdgionTls` 的扩展字段（包括 `clientAuth`）不会生效。

### Q3：如何将已验证的客户端身份传递给后端？

**A**：在 `EdgionTls` 资源上设置注解 `edgion.io/expose-client-cert: "true"`。Gateway 随后会通过请求头将客户端证书信息转发给后端。

### Q4：证书 Secret 在其他命名空间。需要什么？

**A**：在 Secret 所在命名空间创建 `ReferenceGrant` 以授权引用。详见[跨命名空间引用](./reference-grant.md)。

---

## 控制面 mTLS（conf_sync gRPC）

除了数据面 mTLS（客户端 ↔ Gateway）外，Edgion 还支持 **Controller 与 Gateway 之间 gRPC 通道**（`conf_sync`）的 mTLS。这可以保护配置同步流量免受窃听和伪造。

### 生成证书

使用 `edgion-cli gen-certs` 生成证书束。每套证书通过名称标识（`--cert-name`，默认 `primary`），输出到 `{name}/` 子目录：

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name primary
```

这将在 `certs/grpc/primary/` 下生成：

| 文件 | 用途 |
|------|------|
| `ca.crt` | CA 证书（分发给双方） |
| `ca.key` | CA 私钥（仅签发用，不部署到运行时） |
| `server.crt` / `server.key` | Controller 服务端证书 |
| `client.crt` / `client.key` | Gateway 客户端证书 |

服务端证书默认包含 `localhost`、`127.0.0.1`、`::1` 作为 SAN。生产环境可添加自定义 SAN：

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name primary \
    --server-san edgion-controller.edgion-system.svc.cluster.local
```

预置备用证书集（用于轮换）：

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name secondary \
    --server-san edgion-controller.edgion-system.svc.cluster.local
```

### Controller 配置

在 `edgion-controller.yaml` 中添加：

```yaml
conf_sync_security:
  active: primary              # 选择当前生效的证书集
  certs:
    - name: primary
      cert: certs/grpc/primary/server.crt
      key: certs/grpc/primary/server.key
      ca: certs/grpc/primary/ca.crt
    # 可选：预置备用证书集，用于证书轮换
    - name: secondary
      cert: certs/grpc/secondary/server.crt
      key: certs/grpc/secondary/server.key
      ca: certs/grpc/secondary/ca.crt
```

证书路径相对于 `work_dir` 解析。

### Gateway 配置

在 `edgion-gateway.yaml` 中添加：

```yaml
conf_sync_security:
  active: primary
  certs:
    - name: primary
      cert: certs/grpc/primary/client.crt
      key: certs/grpc/primary/client.key
      ca: certs/grpc/primary/ca.crt
    # 可选：预置备用证书集，用于证书轮换
    - name: secondary
      cert: certs/grpc/secondary/client.crt
      key: certs/grpc/secondary/client.key
      ca: certs/grpc/secondary/ca.crt
```

启用 mTLS 后，Gateway 会自动将 `server_addrs` 连接从 `http://` 升级为 `https://`。

> **Etcd 模式（HA 多 Controller）：手工签发证书，SAN 覆盖全部地址。**
> `auto_ca` 仅支持 Kubernetes——它依赖 `kube::Client` 并写入 K8s Secret，在裸机/VM 上启动即失败；
> etcd 模式必须使用手工签发的 conf_sync 证书。当 `server_addrs` 配置了多个 Controller 时，
> **服务端证书的 SAN 必须覆盖 Gateway 可能轮转到的每一个 Controller 地址**——Gateway 以当前连接
> 的地址作为 TLS 校验主机名。使用可重复的 `--server-san` 参数签发：
> ```bash
> edgion-cli gen-certs --output file --output-dir certs/grpc \
>   --server-san 10.0.0.11 --server-san 10.0.0.12
> ```
> 只覆盖第一个 Controller 的 SAN 会通过所有单 Controller 测试、**恰好在真实 failover 时失败**
> （轮转落到第二个地址后 TLS 校验拒绝），因此端到端 failover 集成测试会对此做断言。

> **文件模式迁移**：将旧的单套 `tls` 配置移入 `certs` 列表。
> 使用 `active` 选择命名条目；仅有一个条目时可以省略 `active`：
> ```yaml
> conf_sync_security:
>   active: primary
>   certs:
>     - name: primary
>       cert: certs/grpc/server.crt
>       key: certs/grpc/server.key
>       ca: certs/grpc/ca.crt
> ```

### 配置参考

**`[conf_sync_security]`** — 顶层配置段

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `active` | String | — | 当前生效的证书集名称。存在多个 `[[certs]]` 时必填。 |

**`[[conf_sync_security.certs]]`** — 证书集（表数组）

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `name` | String | — | 证书集的唯一名称 |
| `cert` | String | — | PEM 证书路径（相对 work_dir） |
| `key` | String | — | PEM 私钥路径 |
| `ca` | String | — | CA 证书路径（用于验证对端） |
| `skip_tls` | Boolean | `false` | 紧急降级：跳过 TLS，以明文运行（输出 ERROR 日志） |

### 证书选择规则

| 配置状态 | 生效证书 |
|---------|---------|
| 单条 `[[certs]]` 且无 `active` | 自动选中唯一那条 |
| 多条 `[[certs]]` + `active = "name"` | 与 `name` 匹配的那条 |
| 多条 `[[certs]]` 且无 `active` | 启动报错 |
| `active` 未匹配任何 `certs` 条目 | 启动报错 |
| 无任何 mTLS 配置 | 启动失败（见下方行为矩阵） |

### 行为矩阵

| 配置状态 | 结果 |
|---------|------|
| 无 `conf_sync_security` 段 | **拒绝启动**（Controller 与 Gateway 均以非零码退出） |
| active 证书有效 | mTLS gRPC |
| `auto_ca: true`（Controller：只写它即可；Gateway：**还需**配 选中的 `certs` 证书路径） | mTLS gRPC（由 Controller 内置 CA 自动签发证书） |
| **Gateway** 上只写 `auto_ca: true`、没有证书路径 | 启动失败（auto_ca 意味着强制 mTLS，客户端证书必须能从磁盘读到） |
| `active` 名称不匹配任何证书集 | 启动失败 |
| 证书文件缺失或无效 | Controller 启动失败 / Gateway 连接失败并重试 |
| `skip_tls: true` | 明文 + ERROR 级别警告日志 |

### 迁移说明：`conf_sync_security` 现为必填

conf_sync 通道会把**解析后的 Secret**（TLS 私钥、后端凭证）从 Controller 推送到 Gateway。
因此该通道上的明文必须是一个显式的、可审计的选择，绝不能是"忘记写配置块"的静默后果。

过去省略 `conf_sync_security` 意味着"明文 gRPC"，现在则会让**两个二进制都拒绝启动**（非零退出码）。
如果你的部署依赖于"省略该段"，请在升级前从以下三者中选择其一：

- **Kubernetes（推荐）**：启用 Controller 内置 CA。**两端配置并不对称** —— 把 Controller 的配置块直接
  照抄到 Gateway 会导致 Gateway 以非零码退出：

  ```yaml
  # Controller —— 只写 auto_ca 即可（它在内存中自签服务端身份）
  conf_sync_security:
    auto_ca: true

  # Gateway —— auto_ca 加上 Controller 自动签发的客户端证书路径
  # （Secret `edgion-conf-sync-certs`，由官方 manifest 挂载）
  conf_sync_security:
    auto_ca: true
    active: primary
    certs:
      - name: primary
        cert: /etc/edgion/conf-sync-certs/client.crt
        key: /etc/edgion/conf-sync-certs/client.key
        ca: /etc/edgion/conf-sync-certs/ca.crt
  ```

- **文件模式 mTLS**：配置 选中的 `conf_sync_security.certs` 条目，提供 `cert` / `key` / `ca` 路径。
- **继续使用明文**：显式声明。

```yaml
conf_sync_security:
  active: insecure
  certs:
    - name: insecure
      skip_tls: true    # 不安全：conf_sync 走明文。仅限本地开发 / 非生产环境。
```

明文（`skip_tls: true`）在两端启动时仍会打印 ERROR 日志，并置位
`edgion_system_error_state{reason="skip_tls"}`，使这一降级状态在监控中保持可见。

### 证书轮换

**原地续签 Gateway 客户端证书。** 当前 Gateway 的 `ca` 文件中，第一个 PEM 块必须是直接签发新客户端叶证书的 CA 证书。该 CA 的主体名称须与叶证书的签发者名称匹配，且其公钥须能验证叶证书的签名。若首块是中间 CA 的上级根证书，或直接签发者排在证书包后面，校验都会失败。满足条件时，将当前路径下的 `cert` 和 `key` 替换为已生效的新证书和匹配私钥。健康的 Watch 流继续使用已有连接，新建 TLS 连接会使用校验通过的新证书。

刷新失败时，Gateway 将 `edgion_system_error_state{component="conf_sync_client",reason="cert_reload_invalid"}` 置为 `1`。文件监听器刷新失败时还会记录 `conf_sync client cert reload rejected; keeping previous identity`。此时已有 Watch 仍可能正常，重连也可在旧叶证书过期前使用缓存身份。若新证书持续被拒绝，旧证书过期后就无法新建连接。
每五分钟的巡检会重试失败的刷新，包括新建连接时首次发现的错误。文件恢复可用后，即使修改时间和大小都没变，刷新成功也会清零该指标。

**客户端与服务端使用不同签发方。** 如果 CA A 签发 Gateway 客户端证书，而 Gateway 的 `ca` 文件只包含用于验证 Controller 的 CA B，请在旧叶证书过期前完成以下步骤。

1. 将 A 续签的客户端证书链和匹配私钥放到当前配置的路径。逐副本比对叶证书的 SHA-256 指纹，确认每个副本都能读到新证书，且 `ca` 文件仍包含 B。Controller 必须信任 A 签发的客户端证书链。
2. 先重启一个 Gateway 副本。新进程在启动时加载已就位的客户端身份，用 B 验证 Controller；Controller 验证 Gateway 提供的客户端证书链。
3. 查看**该副本本次启动后**的日志，确认已启用 mTLS，并找到某个同步资源类型的 `List completed, starting watch`。这条日志表示新进程已通过新建的双向认证连接成功获取配置。确认后再重启下一个副本。

Controller 更换信任根时会撤销使用旧根认证的连接。

如果要预置两套命名证书，切换后仍可回滚：

1. 生成新证书集：`edgion-cli gen-certs --cert-name secondary ...`
2. 在 Controller 和 Gateway 的 YAML 中添加 `secondary` 条目，保持 `active: primary` 不变
3. 重启两个进程，验证新证书文件可正常加载
4. 切换：将两边配置改为 `active: secondary` 并重启
5. 若发现异常，改回 `active: primary` 并重启，即可立即回滚

### Kubernetes 部署

K8s 部署时，可将证书生成为 K8s Secret：

```bash
edgion-cli gen-certs --output k8s --cert-name primary
```

将 Secret 挂载到 Controller 和 Gateway Pod，并在 YAML 配置中引用挂载路径。

### 验证

启用 mTLS 后，先确认两侧都以你预期的模式启动了：

```
# Controller 日志
conf_sync mTLS enabled for gRPC server

# Gateway 日志
conf_sync mTLS enabled for gRPC client
```

**这两行只能证明配置意图，不能证明链路真的通。** 它们是各自根据自己的配置在启动时打印的，所以哪怕两端
根本连不上——CA 不匹配、叶证书过期、SAN 对不上——两行照样都会出现，而链路始终建立不起来。更麻烦的是，
处于这种状态的 Gateway 会继续用最后一份已知配置服务流量，并且一直是 `Ready`，所以别的地方也看不出异常。

要拿到机械证明，请抓取每个 **Gateway** 的指标监听端口（`:12090`）：

```promql
edgion_system_error_state{component="conf_sync_client",reason="confsync_disconnected"} == 0
```

每个 Gateway 都为 `0`，才说明它们当前都持有一条到 Controller 的、已建立的 conf_sync 流——而这只有在
mTLS 握手真正成功时才可能。停在 `1` 的 Gateway 就是没连上；去看那个 Gateway 自己的日志，以及 Controller
侧限流的 `conf_sync TLS handshake failed` WARN（它会带上 peer），找原因。

也可以尝试明文 gRPC 连接 Controller 的 gRPC 端口——应被拒绝。

## 相关文档

- [EdgionTls](../gateway/tls/edgion-tls.md)
- [TLS 终结](../gateway/tls/tls-termination.md)
- [后端 TLS](../../user-guide/http-route/backends/backend-tls.md)
- [edgion-cli gen-certs](../edgion-cli.md)
