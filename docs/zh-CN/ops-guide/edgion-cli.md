# edgion-cli 命令行工具

`edgion-cli` 是 Edgion 的命令行管理工具，用于查看和管理网关资源配置。

> **谁可以使用管理接口？** 请将 Controller Admin API 访问权限限于平台管理员和受信任的自动化任务。管理员 Token 拥有全部权限。每个自动化任务应使用单独的 [CLI Token](federation-rbac.md#cli-token-rbac)，只授予必需的操作和资源类型。
>
> 如果业务用户只能管理自己的命名空间，请勿向其发放 Controller Token。CLI 的 `-n` 和清单中的 `metadata.namespace` 只选择操作目标，令牌本身没有命名空间限制。在 Kubernetes 中，请让用户用自己的身份运行 `kubectl`，通过目标命名空间内的 RoleBinding 授权。

## 安装

编译后的二进制文件位于 `target/release/edgion-cli` 或 `target/debug/edgion-cli`。

## 基本用法

```bash
edgion-cli [OPTIONS] <COMMAND>
```

### 全局选项

| 选项 | 简写 | 说明 | 默认值 |
|------|------|------|--------|
| `--target` | `-t` | 目标 API 类型 | `center` |
| `--server` | - | 服务器地址 | 根据 target 自动选择 |
| `--socket` | - | Unix socket 路径 | - |
| `--token` | - | 静态 CLI Token（长选项，`-t` 已被 `--target` 占用） | - |
| `--ca-cert` | - | 验证 `https://` 服务器的 CA 证书 PEM 文件，替换 OS CA 包；也可用 `EDGION_CA_CERT` 设置（见下文） | - |
| `--help` | `-h` | 显示帮助信息 | - |
| `--version` | `-V` | 显示版本信息 | - |

`--server` 使用 `https://` 且未指定 `--ca-cert` 时，CLI 用本机固定路径的 OS CA 包验证服务器证书
（按顺序取 `/etc/ssl/certs/ca-certificates.crt`、`/etc/pki/tls/certs/ca-bundle.crt`、`/etc/ssl/cert.pem` 中第一个存在的文件），不读取 `SSL_CERT_FILE` 和 macOS 钥匙串。主机上没有这样的 CA 包时，
CLI 会打印警告，HTTPS 验证失败。

服务器证书由私有 CA 签发时，用 `--ca-cert <PATH>` 指定该 CA（也可以设置 `EDGION_CA_CERT`；命令行参数优先，空值视为未设置）：

- 只信任该文件中的证书，不会再叠加 OS CA 包。这同样适用于 `HTTPS_PROXY` 指定的 `https://` 代理：需要把代理的 CA 也放进这个文件。
- 文件可以包含多张证书，证书之间可以有说明文字（注释、`openssl x509 -text` 的输出）。重复的证书会被忽略；去重后最多 1024 张证书（PEM 形式不超过 1 MiB）。
  不支持 `TRUSTED CERTIFICATE` 块，请先用 `openssl storeutl -certs <file>`（OpenSSL 3）转换整个文件。
- 可以是管道，例如取 Kubernetes Secret 中保存的 CA：
  `--ca-cert <(kubectl -n <namespace> get secret <name> -o jsonpath='{.data.ca\.crt}' | base64 -d)`。
- 所有连接 Edgion 服务器的命令都会读取它（即使服务器是 `http://`），文件不存在、无法读取或格式无效时命令直接失败。
  `login` 例外：它会打印警告并跳过服务器探测，Token 仍然会保存。不连接 Edgion 服务器的命令（`gen-certs`、`gen-token`、`wasm`、`waf`）不会读取它。

```bash
edgion-cli --server https://edgion-controller.example.com:12101 --ca-cert ./corp-ca.pem get httproute
```

`edgion-cli` 使用 Bearer Token 向 Controller Admin API 认证。CLI 不支持用户名密码或 OIDC 登录。Token 可以是本地管理员 Token，也可以是以 `edg_` 为前缀的 `cli_tokens` Token。CLI 按以下顺序选择 Token。

1. `--token <TOKEN>` 标志（仅长选项，`-t` 已被 `--target` 占用）
2. `EDGION_TOKEN` 环境变量（避免 Token 暴露在 shell 历史记录中）
3. 位于 `~/.edgion/token` 的缓存登录 Token，由 `edgion-cli login --token` 写入

验证为惰性：第一个请求返回 `401`（未知 Token）或 `403`（权限不足）。唯一的公开认证端点是 `GET /api/v1/auth/status`。

## Target 类型

`--target`（`-t`）选择要查看的配置。使用 `--server` 可以指定提供该视图的实例地址。

| 目标 | 配置视图 | 默认端口 | 命令 |
|------|----------|----------|------|
| `center`（默认） | Controller 持久化的源配置 | 12101 | `cert`、`get`、`apply`、`delete`、`diff`、`diagnostics`、`server-info`、`fleet-sync-status` |
| `server` | Controller 处理并发布的配置 | 12101 | `cert`、`get`、`route-status`（只读） |
| `client` | 所选 Gateway 实例上缓存的配置 | 12001 | `cert`、`get`（只读） |

### 使用示例

```bash
# 使用有权读取 HTTPRoute 的 Controller 令牌，依次查询本机 Controller 保存的源对象和发布的版本。
edgion-cli get httproute my-route -n prod -o yaml
edgion-cli -t server get httproute my-route -n prod -o yaml

# 查询同一路由在一个 Gateway 实例上的缓存。将 GATEWAY_ADMIN_URL 设为该实例的
# Admin API 地址，将 EDGION_GATEWAY_ADMIN_TOKEN 设为该实例的令牌。
EDGION_TOKEN="${EDGION_GATEWAY_ADMIN_TOKEN:?}" \
  edgion-cli -t client --server "${GATEWAY_ADMIN_URL:?}" get httproute my-route -n prod -o yaml
```

## 命令详解

### wasm - 本地检查与 Envoy 迁移

`wasm` 命令组完全在本地运行：不会解析 CLI Token、创建 Admin API
客户端、执行认证或发起网络请求。

```bash
edgion-cli wasm inspect --file ./plugin.wasm --format text
edgion-cli wasm inspect --file ./plugin.wasm --format json

edgion-cli wasm convert-envoy \
  --file ./envoy-wasm.yaml \
  --format yaml \
  --report ./conversion-report.json
```

`inspect` 支持 `text`、`json`、`yaml`，最多读取 64 MiB。模块畸形或不兼容时，
它仍会输出兼容性报告，但命令返回非零。

报告版本 2 标明 `edgion-proxy-wasm-http-v1` 和 `static_load_compatibility`。
`compatible: true` 不代表执行或实例化验证。请检查 import/hook 支持状态和警告：
`accepted_noop` 返回 OK 但不执行语义，`known_unsupported_trap` 在调用时 trap。
文本输出会转义模块名称和诊断中的控制字符，避免执行终端控制序列或插入报告行；
JSON/YAML 结构化报告保留原值。

`convert-envoy` 只接受一个 `envoy.filters.http.wasm` wrapper、其 v3
`typed_config`，或一个裸 `envoy.extensions.wasm.v3.PluginConfig`。它不会遍历
bootstrap、listener 或 filter chain。stdout 包含 `artifact` 和 `plugin`。在插件所在命名空间创建 `artifact` 对应的 EdgionConfigData。将 `plugin` 作为 `requestPlugins` 中 Wasm 条目的 `config`，并选择回调。文件路径相对于每台 Gateway 的 `work_dir/wasm/`。

转换严格执行，且没有有损放行选项。不支持的 runtime、context identity、非空
Envoy plugin name、环境变量或 capability 注入、基于 cluster 的远程拉取、
reload/cache 行为、冲突 oneof、未知字段和任意 `google.protobuf.Any` 都会成为 blocker。出现 blocker 时 stdout
不生成配置；可选 JSON 报告仍会以拒绝覆盖的方式创建；命令返回非零。
未指定 `--report` 时，同一份结构化报告写入 stderr，stdout 仍专用于生成的配置。

Envoy 会把非空 `PluginConfig.name` 作为 `plugin_name` 暴露给 guest。Edgion 的
`plugin_name` 属性固定为 `Wasm`，Edgion resource name 不能替代该值，因此转换器
只接受空的 Envoy plugin name。空 name 仍可转换，但报告会警告：Envoy 向 guest
暴露的是空 `plugin_name`；应测试 guest 不依赖该属性。

Envoy runtime 为空时允许转换，但报告会警告，并明确固定为 Edgion 的 Wasmtime
runtime。合法的 Envoy v3 远程 `HttpUri` 必须包含非空 cluster，而其传输与安全语义
无法恢复，因此远程来源始终阻止自动输出。报告可以给出 URL、timeout、retry 次数
和基础退避的暂定映射，供手工迁移参考；它不是兼容的生成配置。

这是迁移助手，不是“Envoy 无缝兼容”的证明。Edgion 使用其文档定义的 Wasmtime
Host ABI；fail-close 行为存在差异；guest callout 默认关闭；上游响应 body 始终
流式传输，Wasm 只能逐 chunk 观察。转换器不会下载远程模块、读取 Envoy
`source.file`、解析 cluster 或 Secret、读取环境变量，也不会改变响应缓冲策略。

### get - 获取资源

获取单个资源或列出资源列表。

```bash
edgion-cli get <KIND> [NAME] [OPTIONS]
```

**参数:**
- `KIND`: 资源类型（如 httproute, service, gateway）
- `NAME`: 资源名称（可选，不指定则列出所有）

**选项:**
- `-n, --namespace <NS>`: 指定命名空间
- `-o, --output <FORMAT>`: 输出格式（table, json, yaml, wide）

**示例:**

```bash
# 列出所有 HTTPRoute
edgion-cli get httproute

# 列出指定命名空间的 HTTPRoute
edgion-cli get httproute -n production

# 获取指定资源，输出 YAML 格式
edgion-cli get httproute my-route -n default -o yaml

# 获取指定资源，输出 JSON 格式
edgion-cli get service backend-svc -n default -o json
```

**支持的资源类型:**

| 类型 | 说明 |
|------|------|
| httproute | HTTP 路由规则 |
| grpcroute | gRPC 路由规则 |
| tcproute | TCP 路由规则 |
| udproute | UDP 路由规则 |
| tlsroute | TLS 路由规则 |
| service | Kubernetes Service |
| endpointslice | EndpointSlice |
| endpoint | Endpoints |
| gateway | Gateway 资源 |
| gatewayclass | GatewayClass 资源 |
| edgiontls | Edgion TLS 配置 |
| edgionplugins | Edgion HTTP 插件配置 |
| edgionstreamplugins | Edgion Stream 插件配置 |
| edgionconfigdata | 插件元数据 |
| linksys | LinkSys 配置 |
| referencegrant | ReferenceGrant |
| backendtlspolicy | BackendTLSPolicy |
| edgiongatewayconfig | Edgion Gateway 配置 |

### cert - 排查下游证书轮换

```bash
edgion-cli cert list -n shop --limit 10
edgion-cli cert get site -n shop -o json
edgion-cli -t client --server "${GATEWAY_ADMIN_URL:?}" cert get site -n shop -o yaml
```

`-t client cert` 优先使用 `--token`，其次读取 `EDGION_GATEWAY_ADMIN_TOKEN`。此命令不会读取 `EDGION_TOKEN` 或 Controller 登录缓存。

对 `cert` 命令，`center`（默认）和 `server` 都查询 Controller 的内存状态。
使用受限令牌时，`list` 需要 Secret 的 list 权限，`get` 需要 Secret 的 get 权限。
用 `client` 和目标 Gateway 的管理令牌查看该实例的下游 TLS 候选证书。
对比两端的 Secret UID、`resourceVersion` 和叶证书序列号，可判断更新是否到达该实例。
如果更新被拒绝，Gateway 可能继续使用旧证书，请检查 `state`、`lastUpdateRejected`
和 `reasons`。仅凭候选证书已加载，无法确认某次 SNI 握手实际选中了它。
两条命令均不返回 PEM、私钥或 Secret 原始数据。

`list` 默认查询所有命名空间，`get NAME` 默认查询 `default`。两者均按 Secret
所在的命名空间过滤。同一个 Secret 可能被多个资源、监听器或引用位置使用，因此能返回多行。
空页表示所选进程当前这一页没有匹配记录。默认表格显示摘要，使用 `-o json` 或 `-o yaml`
查看完整诊断字段，包括可用的有效期、签发者和 DNS 名称。

每次请求返回一页，`--limit` 指定每页行数（1–50，默认 20）。按提示传入
`--offset`（0–10000，默认 0）继续查询。还有下一页时，JSON 和 YAML 会包含
`nextOffset`。每次请求都会读取当前状态，并发更新可能导致跨页漏行或重复。

查看[证书诊断 API](infrastructure/secret-management.md#证书诊断-api) 的 curl 示例、返回字段和状态说明。

### route-status - 按父对象查看路由条件

```bash
edgion-cli -t server route-status httproute checkout -n shop
edgion-cli -t server route-status tlsroute checkout --bare
```

支持 HTTPRoute、GRPCRoute、TCPRoute、TLSRoute 和 UDPRoute，命名空间默认为 `default`。
令牌需要具备该资源类型的 `get` 权限。JSON 报告用 `controllerPublishedCache` 标明来源。
每条记录包含完整的 `parentRef`、报告该结果的 `controllerName`，以及该控制器给出的条件类型、状态和原因。
例如，两个控制器都对同一监听器报告了结果，输出会保留两条记录。

第二个示例查询源对象省略了 `metadata.namespace` 的原生缓存记录，报告显示 `"namespace": null`。
在 FileSystem 或 etcd 中可用 `--bare` 精确选择该记录，用 `-n default` 选择同名且显式属于
`default` 的记录。两个选项互斥。

在 Kubernetes、FileSystem 和 etcd 模式下，命令都读取所连接 Controller **已发布**的
`status.parents`。其中可以包含其他控制器或此前协调周期留下的记录。该视图用于检查
Controller 发布的内容；存储写入是否成功、Gateway 是否实际承载流量，需要分别核实。
Controller 仅返回路由身份和父状态，展开后的路由 spec 不占用 10 MiB 的报告响应额度。

| JSON 状态 | 含义 |
| --- | --- |
| `reported` | 缓存中有父对象记录。条件为 `False` 也属于查询成功。 |
| `noParents` | 路由已有状态，父对象列表为空。 |
| `noStatus` | 缓存中有这条路由，但没有状态。 |
| `notInCache` | Controller 确认发布缓存中没有这条路由。源对象仍可能存在。 |

以上四种结果均以零退出。拒绝访问、未经确认的 404、Controller 不可用或响应无效时，命令以非零退出且不输出 JSON 报告。

### server-info - 查询 Controller 实例

使用默认的 `center` 目标运行 `edgion-cli server-info`。启用授权时，令牌需要
`server-info` 权限。JSON 响应包含实例标识 `data.server_id`、模式 `data.mode`
和就绪状态 `data.ready`。查询成功时退出码为零，包括 Controller 返回 `ready: false` 的情况。

### fleet-sync-status - 检查各 Gateway 的配置同步进度

将具有 `diagnostics` 权限的 Controller 令牌放入 `EDGION_TOKEN`，将 Gateway
管理令牌放入 `EDGION_GATEWAY_ADMIN_TOKEN`。例如，分别向两个 Gateway Pod
建立端口转发，再查询两个副本上的路由和后端配置：

```bash
edgion-cli --server http://127.0.0.1:12101 fleet-sync-status \
  --gateway http://127.0.0.1:12001 --gateway http://127.0.0.1:12002 \
  --kind HTTPRoute --kind EdgionBackend
```

CLI 最多并发查询八个副本，按输入顺序显示结果。如果任一地址使用 HTTPS，且 CLI 依赖的系统 CA 包不可用，
CLI 会提示一次。可用 `--ca-cert` 为所有地址指定 CA 包。如果 Controller 已提供目标版本，
但某个 Gateway 未订阅该资源类型，该副本会显示 `missing_gateway_kind`。
退出码为零表示在本次采样期间，指定的每个副本都已将指定资源类型的目标版本发布到本机缓存。
如果某个副本联系不上、某类配置应用失败或缺少观测，命令会以非零状态退出。
如果采样期间 Controller 换代或目标版本变化，请重新查询。长期没有更新的健康 Watch
仍可处于已同步状态。需要验证监听器或上游的可用性时，可另行发送测试请求。

在 Kubernetes AllServe 模式下，用 `--server` 指定要检查的 Controller 实例。
连接到其他 Controller 实例的健康 Gateway 即使资源内容相同，也会显示 `generation_mismatch`。

JSON 中的 `target_versions.HTTPRoute` 是 Controller 的目标版本，
`gateways[].kinds.HTTPRoute` 是各副本的结果。例如目标版本为 42，某个副本显示
`status: "behind"`、`observed.applied_version: 40`，表示它仍然落后。版本号是同步游标，
两者的差值不能用来计算缺少多少条路由。如果首次 Controller 查询失败，命令会直接报错退出。

### diagnostics - 查询 Controller 配置诊断

```bash
edgion-cli diagnostics conflicts
edgion-cli diagnostics unknown-fields
```

使用默认的 `center` 目标和具有 `diagnostics` 权限的令牌。两个命令都输出 Controller
返回的 JSON。`data.conflicts` 列出重复资源实际生效的配置文件以及被覆盖的文件，在
FileSystem 以外的模式下为空。

查询未知字段时，`data.total` 是包含未知字段的资源数，`data.truncated` 表示是否省略了资源条目。
每个条目的 `paths` 最多列出 20 条路径，多出的路径以 `(+N more)` 标记。
即使 `data.truncated` 为 false，超过 512 字节的路径也会缩短。报告覆盖 EdgionPlugins、
EdgionStreamPlugins、具有类型化配置的 EdgionConfigData 和 LinkSys。通过 Admin API 写入时被剔除的未知字段
会在当次写入响应中报告。详见[未知配置字段检测](./plugin-config-unknown-fields.md)。

查询成功时退出码为 0，即使报告中列出了问题。查询失败时退出码非零。
若 etcd 备用节点返回主节点提示，请连接当前主 Controller 后重试。

### diff - 比较本地清单与已保存配置

在默认的 `center` 目标上运行 `edgion-cli diff -f route.yaml -f plugins.yaml`。
令牌需要每个资源的读取权限。命令按输入顺序比较各文件中的非空 YAML 文档，
单个文件和单次源对象响应的上限均为 10 MiB。每个对象独立读取，期间的并发修改可能反映在后续结果中。

退出码 **0** 表示全部一致，**1** 表示至少一个对象拟新增或有差异，**2** 表示比较失败。
失败时仅向标准错误写入诊断，整批结果不输出。只有 Controller 确认指定对象不存在时才计为拟新增。
资源类型不可用、404 缺少确认标记（包括旧版 Controller 的响应）或响应无法识别时，比较失败。
请使用 Bearer 令牌认证。diff 会拒绝包含用户名或密码的服务器 URL。

空 YAML 文档会跳过，显式顶层 `null` 或 `~` 会使整批失败。标量映射键保留原始拼写，包括数字键；重复键会被拒绝。
整数值小于 `-9223372036854775808` 或大于 `18446744073709551615` 时比较失败。
使用 `!Count` 等仍由解析器推断类型的应用标签时也适用。大整数标识符请加引号，以字符串形式保留。
比较基于源对象的结构。忽略格式和映射键顺序，保留列表顺序。有命名空间的资源省略
`namespace` 时按 `default` 比较；集群级资源应省略命名空间或设为 null。
忽略顶层 `status` 以及元数据中的 `uid`、`resourceVersion`、`generation`、
`creationTimestamp`、`managedFields`、`selfLink`、`deletionTimestamp`、
`deletionGracePeriodSeconds`。已持久化的后端默认值（例如 Service 端口协议）、标签、
注解和其他用户字段均参与比较。Kubernetes 准入或实际应用清单后的结果可能与源对象比较结果不同。

每行用序号标识文档。有差异时只列出涉及的类别（`labels`、`annotations`、其他
`metadata` 或 `content`）。输出不包含字段名或值。若 Controller 返回已有 Secret 的脱敏视图，
命令无法比较完整内容，会以退出码 2 结束并取消整批输出。请将这类 Secret 从比较清单中分离。
已确认不存在的 Secret 仍会报告为新增。

### apply - 应用配置

从 YAML 文件创建或更新资源。**仅 center target 支持此命令。**

```bash
edgion-cli apply -f <FILE|DIR> [-f <FILE|DIR> ...] [OPTIONS]
```

**选项:**
- `-f, --file <PATH>`: YAML 文件或目录路径（必需，可重复；按命令行顺序处理）
- `--dry-run`: 逐份文档提交到 Controller 进行只读校验。Controller 必须可访问，使用受限令牌时需具备 diagnostics 权限。发现 schema 错误、未知字段、业务校验错误或请求失败时，命令返回非零退出码。未知字段检查的覆盖范围取决于资源类型。

**示例:**

```bash
# 应用单个文件
edgion-cli apply -f route.yaml

# 应用目录下所有 YAML 文件
edgion-cli apply -f ./configs/

# 按顺序批量应用，并复用一个 CLI 运行时和客户端
edgion-cli apply -f gateway.yaml -f backend.yaml -f route.yaml

# 试运行
edgion-cli apply -f route.yaml --dry-run
```

### delete - 删除资源

删除指定资源。**仅 center target 支持此命令。**

```bash
edgion-cli delete <KIND> <NAME> [OPTIONS]
edgion-cli delete -f <FILE>
```

**选项:**
- `-n, --namespace <NS>`: 指定命名空间
- `-f, --file <PATH>`: 从 YAML 文件中读取要删除的资源

**示例:**

```bash
# 删除指定资源
edgion-cli delete httproute my-route -n default

# 从文件删除
edgion-cli delete -f route.yaml
```

### gen-certs - 生成 mTLS 证书

生成 conf_sync gRPC 通道 mTLS 所需的自签证书束。此命令不依赖运行中的 Controller 或 Gateway。

```bash
edgion-cli gen-certs [OPTIONS]
```

**选项:**

| 选项 | 说明 | 默认值 |
|------|------|--------|
| `--output` | 输出目标：`file`（写入文件）或 `k8s`（写入 K8s Secret） | `file` |
| `--output-dir` | 输出目录（仅 `--output file` 时生效） | `certs/grpc/` |
| `--cert-name` | 证书集名称，文件输出到 `<output-dir>/<cert-name>/` | `primary` |
| `--ca-days` | CA 证书有效天数 | `3650` |
| `--cert-days` | 服务端/客户端证书有效天数 | `365` |
| `--server-san` | 额外 SAN 条目（可多次指定） | 默认包含 localhost、127.0.0.1、::1 |
| `--force` | 强制覆盖已有证书 | `false` |

**生成的文件**（存放于 `<output-dir>/<cert-name>/`）：

```
<output-dir>/<cert-name>/
├── ca.crt        # CA 证书
├── ca.key        # CA 私钥（仅签发用）
├── server.crt    # Controller 服务端证书
├── server.key    # Controller 服务端私钥
├── client.crt    # Gateway 客户端证书
└── client.key    # Gateway 客户端私钥
```

**示例:**

```bash
# 生成到默认目录
edgion-cli gen-certs --output file

# 指定输出目录，强制覆盖
edgion-cli gen-certs --output file --output-dir /etc/edgion/certs --force

# 添加 K8s Service FQDN 作为 SAN
edgion-cli gen-certs --output file \
    --server-san edgion-controller.edgion-system.svc.cluster.local

# 写入 K8s Secret
edgion-cli gen-certs --output k8s
```

生成证书后，在 YAML 配置文件中配置 mTLS。详见[控制面 mTLS](infrastructure/mtls.md#控制面-mtlsconf_sync-grpc)。

### gen-token - 生成静态 CLI Token

在本地生成以 `edg_` 为前缀的 Token 及其 SHA-256 十六进制摘要。生成 Token 不会自动授予任何权限。平台管理员需要在 Controller 上配置对应的规则。

```bash
edgion-cli gen-token
```

**输出示例：**

```
Token (use with --token or EDGION_TOKEN):
  edg_<URL-safe base64, 43 chars>

SHA-256 (paste into controller cli_tokens[].token_sha256):
  <64 lowercase hex chars>
```

**工作流程：**

1. 运行 `edgion-cli gen-token` 生成 Token。
2. 为该任务添加一个具名的 `cli_tokens` 条目，将摘要填入 `token_sha256`，在 `rbac.allow` 中列出必要的操作和资源类型。
3. 重启使用此配置的每个 Controller 实例。
4. 通过凭据管理系统将原始 Token 注入受信任任务的 `EDGION_TOKEN` 环境变量，避免在脚本或 shell 历史记录中保存明文。

> **安全说明：** SHA-256 是对完整的 `edg_` 前缀 Token 计算的——即作为 `Authorization: Bearer` 值发送的完整字符串。Controller 配置中只存储 SHA-256 摘要，切勿存储原始 Token。

如需 RBAC 配置、轮换说明及所有安全注意事项，请参见[联邦 RBAC — CLI Token RBAC](federation-rbac.md#cli-token-rbac)。

### login - 持久化 Token

将 Bearer Token 保存到 `~/.edgion/token`，使后续命令无需 `--token` 或 `EDGION_TOKEN` 即可认证。这是纯 Token 方式——没有用户名/密码或 OIDC 登录。

```bash
edgion-cli login --token <TOKEN>
```

`<TOKEN>` 可以是本地管理员 Token（从 `edgion-admin-credentials` Secret 读取），也可以是 `gen-token` 生成的以 `edg_` 为前缀的 `cli_tokens` Token。从 Kubernetes 读取管理员 Token：

```bash
kubectl -n edgion-system get secret edgion-admin-credentials \
  -o jsonpath='{.data.token}' | base64 -d
```

仅当既未设置 `--token` 也未设置 `EDGION_TOKEN` 时才使用缓存的 Token（见[全局选项](#全局选项)下的优先级列表）。

## 连接配置

### 默认连接

根据 target 类型，`edgion-cli` 使用以下默认连接：

| Target | 默认地址 |
|--------|----------|
| center | `http://localhost:12101` |
| server | `http://localhost:12101` |
| client | `http://localhost:12001` |

### 自定义连接

使用 `--server` 选项指定服务器地址：

```bash
# 连接到远程 Controller
edgion-cli --server http://controller.example.com:12101 get httproute

# 连接到远程 Gateway
edgion-cli -t client --server http://gateway.example.com:12001 get service
```

## 输出格式

### table (默认)

以表格形式显示资源列表：

```
┌──────────────┬───────────┬───────────┐
│ NAME         │ NAMESPACE │ KIND      │
├──────────────┼───────────┼───────────┤
│ my-route     │ default   │ HTTPRoute │
│ api-route    │ prod      │ HTTPRoute │
└──────────────┴───────────┴───────────┘
```

### json

以 JSON 格式输出 API 结果。Controller 返回的 Secret 会隐藏数据值并省略标签和注解。
写入时请使用原始清单。预检和实际写入都会拒绝带脱敏标记或含占位值的 Secret。

### yaml

以 YAML 格式输出相同的视图，Secret 同样经过脱敏。

### wide

列表显示资源版本和标签。隐藏的 Secret 标签显示为 `[redacted]`，仅查询元数据时也一样。
可对比同一 UID 的版本号确认对象是否更新，单独修改元数据也会导致版本变化。

## 故障排查

### 连接失败

如果连接失败，`edgion-cli` 会显示详细的错误信息和提示：

```
Error: Request to http://localhost:12101/api/v1/namespaced/httproute failed

Connection failed:
  - Is the controller running?
  - Check if the server address is correct
  - Try: curl -v http://localhost:12101/api/v1/namespaced/httproute

Hint: edgion-cli is trying to connect to: http://localhost:12101
      Target: Center (controller)
      Use --server to specify a different address
```

### 常见问题

1. **"apply command only supported for 'center' target"**
   
   `apply`、`delete` 命令只能在 `center` target 下使用。`server` 和 `client` target 仅支持只读操作。

2. **资源未找到**
   
   检查资源名称、命名空间是否正确，以及 target 是否指向正确的组件。

3. **连接超时**
   
   确认目标服务正在运行，网络连接正常。

## 与 kubectl 的对比

| 操作 | kubectl | edgion-cli |
|------|---------|------------|
| 获取资源 | `kubectl get httproute` | `edgion-cli get httproute` |
| 指定命名空间 | `kubectl -n prod get httproute` | `edgion-cli get httproute -n prod` |
| 应用配置 | `kubectl apply -f route.yaml` | `edgion-cli apply -f route.yaml` |
| 删除资源 | `kubectl delete httproute my-route` | `edgion-cli delete httproute my-route` |
| 输出 YAML | `kubectl get httproute -o yaml` | `edgion-cli get httproute -o yaml` |

**区别:** `edgion-cli` 可以直接连接 Edgion 的 Admin API，无需 Kubernetes 集群，适用于文件系统模式部署。

## 相关文档

- [Gateway 资源总览](gateway/overview.md)
- [监控指标](observability/metrics.md)
- [Access Log 用户指南](observability/access-log.md)
- [控制面 mTLS](infrastructure/mtls.md)
