# Wasm 插件

> **请求生命周期更新**：请求条目现在固定一个 VM、HTTP context 和模块代次直到请求终结。
> 在 `requestPlugins` 的配置中设置 `response: {headers: true, body: true, trailers: true}`
> 可让响应伴随钩子复用该上下文；三个开关默认均为 false。
> 仅观察响应时，设置 `requestHooks: false` 并至少启用一个响应钩子。请求阶段只登记命中条目，不读取请求体，也不执行 guest 请求钩子。最终上游响应头到达时，如果模块导出了选中的响应钩子，或导出了 HTTP 上下文的 create、done、delete 回调之一，网关就创建上下文。否则响应直接继续，无需为该请求借用 VM 或安装流观察器。所有插件和模块代次共享进程实例上限
> `gateway.wasm_limits.max_instances`（默认 128），请求、空闲池和定时器持有的 VM 都计入其中。
> 长 SSE 会独占实例直到请求终结。单个繁忙插件可用完剩余名额，新实例申请失败时立即按 `failOpen` 处理。
> 定时器现在持有独立持久 VM，成功 tick 间保留 root 字段，但与请求 root 只共享显式 KV。
> body/trailers 仅观察；流失败禁用绑定并记录一次 WasmExecutionError，不改写已开始的响应。
> 执行 future 取消或请求 owner 析构直接丢弃实例，不重入 guest；正常 logging 调用 done/delete 一次。
> dispatch 后 Continue 或其他未交付 token 不再允许健康复用。完整当前契约见
> [English lifecycle reference](../../../../../en/user-guide/http-route/filters/edgion-plugins/wasm.md#request-owned-execution-and-response-hooks)。

> 从 Envoy 迁移时，可使用 `edgion-cli wasm inspect` 按 Edgion 精确 Host
> Profile 检查模块，并使用 `edgion-cli wasm convert-envoy` 将单个 v3 HTTP
> Wasm Filter 或裸 PluginConfig 严格转换为制品与配套的插件配置。参见
> [CLI 指南](../../../../ops-guide/edgion-cli.md#wasm---本地检查与-envoy-迁移)。
> 这是迁移助手，不是无缝兼容证明；用户须在 `requestPlugins` 中选择回调，响应 body
> 仍保持逐 chunk 流式处理。Edgion 还会把 guest 可见的 `plugin_name` 固定为
> `Wasm`；即使 Envoy plugin name 为空，转换器也会报告差异 warning。

> **🔌 Edgion 扩展**
>
> Wasm 插件在网关进程内通过 [wasmtime](https://wasmtime.dev/) 直接执行 [proxy-wasm](https://github.com/proxy-wasm/spec) ABI guest 模块——一个满足下述 Edgion HTTP profile 的 core WebAssembly 二进制文件。它由 `EdgionPlugins` CRD 提供，不属于标准 Gateway API。

## Wasm 解决什么问题？

Proxy-Wasm 定义代理扩展 ABI；二进制导入、SDK 初始化方式和宿主运行语义都必须匹配。与 Envoy 或 Higress 使用相同 ABI 标记，不代表兼容。你不需要针对 Edgion 内部 API 编写原生 Rust 插件，而是用你偏好语言的 [proxy-wasm SDK](https://crates.io/crates/proxy-wasm) 编译出一个体积较小的 WebAssembly 模块，把编译产物 `.wasm` 字节码交给本插件。每个插件运行时对其加载代次编译一次，并池化初始化后的实例供请求复用；插件重建可能再次编译。

实现的 ABI 是一个刻意收敛的子集（见下文）：header 读写、本地响应、**HTTP callout**（请求阶段 Pause/恢复，以及 `on_tick` 内发起）、**请求 body 整体缓冲模式**（完整 body、由 guest 声明、可拒绝或改写请求）、**响应 body 只读观测**（按 chunk）、**shared data** 与**定时器**（`on_tick`）。不支持完整响应体缓冲和响应 body 改写；主上游响应始终保持流式传输。

## 命名兼容档位

`edgion-proxy-wasm-http-v1` 表示本页定义的有界 HTTP 子集。
`edgion-cli wasm inspect` 的报告版本 2 包含档位名，检查类型为
`static_load_compatibility`。通过只表示静态分析接受该产物，不代表执行过 guest、
认证其 SDK，或保证在运行时配置限制下能够实例化。

| 层次 | 契约 |
|---|---|
| 二进制 | core Wasm、精确的 `env` 函数签名，接受 ABI 0.2.0/0.2.1；缺标记警告，混合或未知标记拒绝。不支持 WASI 和 component。 |
| SDK | Rust 参考 guest 固定 `proxy-wasm` 0.2.5 和 `wasm32-unknown-unknown`；其他 SDK、编译器、target 组合需要独立构建与执行证据。 |
| 宿主调用 | `implemented` 仍受阶段和参数限制；`accepted_noop` 返回 OK 但不执行语义；`known_unsupported_trap` 在调用时 trap。 |
| 回调 | `known_not_invoked` 可加载但不调用；响应 trailers 仅用于配置 `response.trailers: true` 的请求伴随回调。 |
| 行为验证 | 编译、静态接受、运行断言分别记录，见[样例清单](../../../../../../edgion-tests/wasm/compatibility-profile.md)。 |

TinyGo 与 upstream Go 是不同工具链。upstream Go SDK 使用 Go 1.24+ WASI reactor，
其 WASI 导入不在本档位内。C++ 也不能仅凭 ABI 标记被视为已认证。
不模拟 Envoy cluster 名、任意 Envoy property 或 Higress 扩展。
将来的最小 WASI 适配必须另行确定初始化、时钟、随机数、环境、文件系统和调度权限；
它与 WASI HTTP component 支持是两项不同决策。

## 支持的 ABI 子集

### 钩子（Hooks）

| proxy-wasm 钩子 | EdgionPlugins 阶段 | 运行时机 |
|---|---|---|
| `proxy_on_context_create` | 创建上下文 | 根上下文和每个打开的 HTTP 上下文各一次 |
| `proxy_on_vm_start` / `proxy_on_configure` | —（实例初始化） | 每个池化实例在服务任何请求之前执行一次 |
| `proxy_on_request_headers` | `requestPlugins` 且启用 `requestHooks` | 请求 header 到达、访问后端之前 |
| `proxy_on_request_body` | `requestPlugins` 且启用 `requestHooks`，与 header 钩子同一条目 | `proxy_on_request_headers` **之后**每请求一次，仅当 guest 模块导出该钩子——见[请求 body 整体缓冲模式](#请求-body-整体缓冲模式) |
| `proxy_on_http_call_response` | —（callout 回调） | 每个完成的 callout 回调一次：请求阶段发起的在挂起的请求上下文上，`proxy_on_tick` 发起的在 root context 上 |
| `proxy_on_response_headers` | `requestPlugins[].config.response.headers` | 上游响应 header 到达 |
| `proxy_on_response_body` | `requestPlugins[].config.response.body` | 每个上游 body chunk 一次，**只读**（见[响应 body 观测](#响应-body-观测只读)） |
| `proxy_on_response_trailers` | 请求条目的 `response.trailers: true` | 同一 HTTP context，只读；真实 trailers 结束流 |
| `proxy_on_tick` | —（后台） | guest 设定 tick 周期后周期性触发（见[定时器](#shared-data-与定时器)） |
| `proxy_on_done` / `proxy_on_delete` | —（上下文清理） | 每个请求级上下文结束之后 |

Wasm 不能作为独立条目配置在 `upstreamResponsePlugins`。请求条目的 `response.headers: true` 会安装内部异步响应伴随回调。
如果模块需要完整请求 body，应将其放在 `requestPlugins`。`RequestBodyBuffer`
可为 DSL 等受支持的后续消费者保留请求 body，但响应阶段的 Wasm 宿主阶段不会暴露该缓存。

### Host 调用

| Host 函数 | 支持 | 说明 |
|---|:---:|---|
| `proxy_get_header_map_pairs` / `proxy_get_header_map_value` | ✅ | 请求头、响应头、附属响应 trailers，以及（callout 回调内）`HttpCallResponseHeaders`——callout 响应头外加合成的 `:status` |
| `proxy_replace_header_map_value` / `proxy_add_header_map_value` / `proxy_remove_header_map_value` / `proxy_set_header_map_pairs` | ✅ | 设置/追加/删除/整体替换；钩子返回后应用到真实请求/响应。对 callout 响应 map 的写入被拒绝。每个钩子阶段最多 1,024 次 header 写入（请求头阶段内的 callout 回调共用这一额度）：每次 replace 或 add 计 1，`proxy_set_header_map_pairs` 按 pair 数计，删除不计。会超出上限的那次调用返回 `BAD_ARGUMENT`（2），且不做任何修改；遇到非 OK 状态就 panic 的 SDK（如 Rust SDK）会因此 trap，此时按 `failOpen` 处理 |
| `proxy_send_local_response` | ✅ | 以最终 HTTP 状态码（`200`–`599`）、响应体和响应头短路请求；无效状态码会替换为 `500`。响应体按字节原样透传，二进制内容（图片、protobuf 等）不会被改写；空响应体产生无 body 的响应。也可在 `proxy_on_http_call_response` 内调用（鉴权 callout 后拒绝）。每次调用最多 1,024 个 header pair；超出时返回 `BAD_ARGUMENT`（2），并保留此前已接受的本地响应。遇到非 OK 状态就 panic 的 SDK（如 Rust SDK）会因此 trap，此时按 `failOpen` 处理 |
| `proxy_http_call` | ✅（请求头 + tick 阶段） | 见 [HTTP callout](#http-calloutpause恢复)。请求 body、响应头、响应 body 阶段均返回 `UNIMPLEMENTED`（12）；tick 外呼须由所属插件的 allowlist 授权（见[定时器](#shared-data-与定时器)） |
| `proxy_continue_request` / `proxy_continue_stream(Request)` | ✅ | 恢复因 callout 挂起的请求。`proxy_continue_response` 仍是接受型 no-op |
| `proxy_get_shared_data` / `proxy_set_shared_data` | ✅ | 插件运行时 KV + CAS——见 [shared data](#shared-data-与定时器) |
| `proxy_set_tick_period_milliseconds` | ✅ | 启动本插件实例的 tick 任务；`0` 停止。周期下限 100ms |
| `proxy_get_property` / `proxy_set_property` | ✅（基础子集） | 可读键：`request.path`、`request.method`、`request.host`（当前 authority，保留显式端口）、`source.address`、`plugin_name`（固定为 `Wasm`）、`response.code`（仅响应阶段）。`proxy_set_property` 仅写入当前阶段的内存属性表 |
| `proxy_get_buffer_bytes` | ✅ | `VmConfiguration`、`PluginConfiguration`、`HttpCallResponseBody`（callout 回调内）、`HttpRequestBody`（请求 body 钩子内的**完整缓冲 body**——见[请求 body 整体缓冲模式](#请求-body-整体缓冲模式)）、`HttpResponseBody`（响应 body 钩子内的**当前 chunk 窗口**） |
| `proxy_set_buffer_bytes` | ✅（仅请求 body） | 在完整请求 body 钩子内替换、插入、追加或删除 `HttpRequestBody` 字节。响应 body 写入返回 `STATUS_UNIMPLEMENTED`（12） |
| `proxy_get_log_level` | ✅ | 返回 `Trace`（0），即 `proxy_log` 接受的最低日志级别。只读钩子也能查询该值，写日志仍受阶段限制。 |
| `proxy_log` | ✅ | Guest 文本仅在当前 hook 的有界内存诊断中暂存，随后丢弃；访问日志只记录有界行数，绝不记录 guest 控制的原文 |
| `proxy_get_current_time_nanoseconds` | ✅ | 系统时钟 |
| `proxy_get_configuration`（0.1 遗留） | ✅ | 返回与 `PluginConfiguration` buffer 相同的字节 |
| `proxy_set_effective_context` / `proxy_done` / `proxy_continue_response` | 接受型 no-op | 返回 `STATUS_OK`，不做任何事 |
| SDK 标准声明但 Edgion 未实现的调用（gRPC callout、shared queue、foreign function、guest metrics） | ⚠️ | SDK 即使不使用也可能声明，因此其精确标准签名可通过加载。兼容性报告会标为 `known_unsupported_trap` 并给出 warning；一旦调用就会 trap，并进入[失败语义](#失败语义) |
| 其余全部 | ❌ | 模块加载时由兼容性检查拒绝；即使 guest 从不调用，真正未知的 import 也不会被接受 |

### ABI 版本检查

完成来源完整性校验后、交给 Wasmtime 编译前，host 会解析 core Wasm 模块并检查 ABI 标记、import 与已识别的 hook export：

- `proxy_abi_version_0_2_0` / `proxy_abi_version_0_2_1`——接受。
- 任何不支持的标记，或同时导出多个 ABI 标记——**加载错误**。
- 完全没有标记——WARN 后放行（兼容手写测试模块与非标 guest）。
- 每个 import 都必须是来自 `env` 模块的 function，名称必须存在于当前 host 的精确 profile 中，参数和返回值类型必须精确匹配。
- 标准 Proxy-Wasm hook 名称必须是 function export，且精确匹配 SDK ABI 签名。其他任何 `proxy_on_*` export 都会按未知或拼写错误的 hook 拒绝；不相关的自定义 export 仍允许。WebAssembly component、畸形模块、非 function import、错误 import 模块、未知 import 与签名不匹配都会在 JIT 编译前被拒绝。
- 64MiB 来源字节上限与结构复杂度限制相互独立。完整校验前，分析器会拒绝以下任一情况：会建立 validator 索引的 core section（type、import、function、table、memory、tag、global、export、element、data）条目合计超过 100,000 项；import/export inventory 合计超过 50,000 项；import/export 名称字节合计超过 4MiB；function type 签名单元合计超过 100,000；或报告需要实例化的签名单元超过 100,000。展开后的 local 每个 function 最多 100,000 个、每个模块合计最多 1,000,000 个；单个 function 编码 body 上限为 256KiB，以限制 validator 对单个 function 的展开工作。此时返回 `analysis_limit_exceeded`；不会截断报告后仍声称兼容。

兼容性失败统一使用一条有界的通用加载错误；网关不会把攻击者可控的 import/export 名称或 parser 细节复制到请求可见的失败文本。

兼容性报告中的 `compatible: true` 表示**通过当前 host profile 的静态分析**，不表示每项已声明功能都已实现，也不表示每个导出的 hook 都会被调用。请同时检查 import 与 hook 的 `support` 字段和 warning 列表。`known_unsupported_trap` import 可以保持未调用，但调用时会 trap。SDK 经常默认导出的标准 hook 若标为 `known_not_invoked`（包括请求 trailer、queue-ready、gRPC 回调、foreign-function 回调及 stream 回调），可以通过加载，但 Edgion 永远不会调用；响应 trailer 仅在显式启用的伴随回调中实现，并产生条件支持 warning。`accepted_noop` 也会警告，不代表支持上下文切换、延迟完成或响应恢复。

## 配置参考

```yaml
type: Wasm
config:
  artifactRefs: [{name: auth-v2}]
  pluginConfig:
    json:
      add_header: x-wasm-added
  failOpen: false
  timeoutMs: 100
```

| 参数 | 类型 | 默认值 | 说明 |
|-----------|------|---------|-------------|
| `artifactRefs` | Array | — | 必填。按优先级引用 1 至 4 个不同的 WasmArtifact。 |
| `pluginConfig` | 原始字节对象 | — | 传给 `proxy_on_configure` 的不透明字节，经 `PluginConfiguration` buffer 可读。见[Guest 配置字节](#guest-配置字节)。 |
| `vmConfig` | 原始字节对象 | — | 传给 `proxy_on_vm_start` 的不透明字节，经 `VmConfiguration` buffer 可读。见[Guest 配置字节](#guest-配置字节)。 |
| `failOpen` | Boolean | `false` | 加载失败 / trap / 超时 / body 访问失败 / callout 不恢复时的行为——见[失败语义](#失败语义)。 |
| `timeoutMs` | Integer | `100` | 每次钩子调用的墙钟预算（epoch 中断）。范围 `1..=10000`。body chunk 钩子按 `timeoutMs / 10` 执行。 |
| `instancePoolSize` | Integer | `8` | 每个网关进程中，插件的每个已加载模块代次最多保留多少个空闲实例。范围 `1..=64`。 |
| `calloutAllowlist` | String 列表 | `[]` | guest 可通过 `proxy_http_call` 访问的 origin（`scheme://host[:port]`）。**空 = 禁用 callout**（dispatch 返回 guest 可观测的宿主错误）。规范化后精确匹配。 |
| `response` | Object | 全部关闭 | 通过 `headers`、`body`、`trailers` 选择最终上游响应回调。 |
| `requestHooks` | Boolean | `true` | 执行 HTTP 请求头和请求体钩子；仅响应模式设为 false，并至少启用一个响应钩子。 |
| `calloutTimeoutMs` | Integer | `5000` | 每个 callout 的 guest 超时上限（guest 传 0 时的生效值）。范围 `1..=10000`。 |

### Guest 配置字节

`pluginConfig` 与 `vmConfig` 各自必须且只能使用以下一种对象形态：

```yaml
pluginConfig:
  string: "plain UTF-8"
vmConfig:
  base64: "/wA=" # 可表达包括非 UTF-8 在内的任意字节
```

结构化数据使用 `{json: <value>}`。它允许任意 JSON value，包括 object、array、
string、number、boolean 与 null。Edgion 将解析后的 value 编码为紧凑 UTF-8 JSON，
并递归排序 object key。guest 收到的正是这组 canonical 字节；
原始空白、key 顺序与 number 写法不会保留。

三种形态严格互斥。缺少 selector、同时设置多个 selector、未知字段、旧式裸 string、
非 canonical 的 Standard padded base64，以及解码后超过 64KiB 的值都会被拒绝。
字段缺省与显式 empty 的语义不同；不同形态若产生相同字节，guest 收到的配置等价，
但分别配置的插件条目仍拥有独立运行时。

## 分版本发布 HTTP 制品

这是不兼容升级。同步升级 Controller 和启用 Wasm 的 Gateway，回滚时同步恢复配置与二进制。将插件的 `source` 和 `sha256` 移到制品的 `spec.data.config` 下。旧制品的 `url`、`urlSecretRef` 和 `fetch` 移入 `source`。插件只用 `artifactRefs` 选择制品，省略命名空间时默认使用插件的命名空间。执行策略仍由插件管理。

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  namespace: apps
  name: auth-v2
spec:
  visibility: Namespace
  data:
    type: WasmArtifact
    config:
      source:
        url: https://artifacts.example.com/wasm/auth-v2.wasm
      sha256: "3b9ab01e317198d9a4db07491a98cfbf3a28c39adf178089323fedd5809846ac"
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  namespace: apps
  name: auth
spec:
  requestPlugins:
    - type: Wasm
      config:
        artifactRefs:
          - name: auth-v2
          - name: auth-v1
        pluginConfig:
          json:
            audience: orders-api
        failOpen: false
```

**私有制品下载**。有权读取 EdgionConfigData 的用户可以通过源配置 GET 和 LIST 看到完整的 `url`。使用签名地址时，将上例的 `url` 整行替换为以下引用，保留与 `source` 同级的 `sha256`。

```yaml
        urlSecretRef:
          name: wasm-download
          key: url
```

将完整 HTTPS 地址存入 Secret 的指定键，末尾不要带换行符。`url` 和 `urlSecretRef` 必须二选一。Secret 默认与制品同命名空间，跨命名空间时需要用 ReferenceGrant 授权制品所属的 EdgionConfigData。Secret 写入者可以改变接收下载凭据的服务器，请严格限制写权限，并在签名到期前更新 Secret。缺失、无权读取或格式错误的地址会阻止加载。迁移时请清理 last-applied 注解中的旧地址，并轮换曾经暴露的签名。使用请求头鉴权时可配置 `source.fetch.authHeaderSecretRef`。

将摘要替换为文件实际的 64 位十六进制 SHA-256。示例假设 `auth-v1` 已存在。URL 必须是绝对 HTTP(S) 地址，不能包含用户信息或片段。配置认证或 TLS 时必须用 HTTPS。Secret 和 CA 引用以制品为准。写入制品相当于发布可执行代码，请限制写权限。默认仅限同命名空间访问，跨命名空间可用 ReferenceGrant 授权。`Cluster` 允许所有命名空间引用。`WasmArtifact` 会拒绝包含不受支持字段 `spec.active` 的配置。

1. 先用新名称创建制品。即使没有引用，每台 Gateway 也会预热。使用 Bearer 令牌逐台查询 `GET /api/v1/wasm/status?kind=artifact&namespace=apps&name=auth-v2`，确认状态为 `Ready`。
2. 发布示例中的两个引用。逐台查询 `GET /api/v1/wasm/status?kind=plugin&namespace=apps&name=auth`，检查每个策略视图的条目序号、引用状态和 `selected`。制品编译后，各插件还需独立初始化。首次迁移不会自动回退到旧的本地来源。
3. 所有实例都选中新版本后，移除旧引用。确认无需回滚且没有其他消费者后删除旧资源。远程文件会保留。需要回滚时可将旧版本排在前面。

新请求按顺序跳过未就绪或无权限的版本。无可用版本时遵循 `failOpen`，默认返回 500。请求一旦选定版本，响应和清理都沿用该版本，执行失败不会重放。同名更新会立即撤下旧版本。

`gateway.wasm_limits.max_artifacts` 默认 32，范围 1 至 256，重启后生效。下载中、驻留和仍有请求引用的退役制品均占用名额。单次下载上限 64 MiB。容量不足、传输错误和 5xx 会在 30 秒后后台重试。遇到 4xx、摘要不符、编译或初始化失败时需修正输入。

## 来源形态选型

在 `EdgionConfigData.spec.data` 中设置 `type: WasmArtifact`。下表字段属于 `config`，五种来源必须且只能选一种。

| 字段 | 类型 | 默认值 | 说明 |
|---|---|---|---|
| `source.file` | String | — | 在每台 Gateway 的 `work_dir/wasm/` 下放置相同的普通文件。使用相对路径，禁止绝对路径、`.`、`..` 和符号链接。 |
| `source.urlSecretRef` | Object | — | 保存完整 HTTPS 地址的 Secret 引用，要求 `sha256`。 |
| `source.inline` | String (base64) | — | base64 编码、内嵌在资源里的字节码。**仅作为开发/测试便利**——解码后硬上限 1MiB（超出为校验错误）。见[来源形态选型](#来源形态选型)。 |
| `source.url` | String | — | 网关拉取字节码的 `http://` / `https://` URL。**必须配 `sha256`。** 连接行为可通过 `source.fetch` 调整。 |
| `source.fetch` | Object | — | HTTP(S) 来源的可选拉取强化（与 `file`/`inline`/`oci` 同用为校验错误）：TLS、认证、超时、重试。 |
| `source.fetch.tls` | Object | — | 共享 `TlsConfig` 结构：自定义 CA（`validation.caCertificateRefs`）和/或 mTLS 客户端身份（`clientCertificateRef`）。Controller 会解析 Secret 和 ConfigMap CA 引用（跨 namespace 时需要 kind 匹配的 `ReferenceGrant`）；ConfigMap 缺失时报告 `ResolvedRefs=False/ConfigMapNotFound`。 |
| `source.fetch.authHeaderSecretRef` | Object | — | `{name, namespace?, key}`：Secret 的 `key`（默认 `authorization`）保存拉取时发送的完整 `Authorization` 头值（如 `Bearer <token>`）。设置了引用但 Secret 尚未解析时，加载**失败**而不是静默匿名拉取。 |
| `source.fetch.timeoutMs` | Integer | `10000` | 单次尝试超时。范围 `1..=60000`。 |
| `source.fetch.retry` | Object | — | `{attempts, backoffMs}`——含首次的总尝试数（`1..=10`，默认 3）与逐次翻倍的基础退避（默认 500，上限 30000）。策略固定：传输错误与 `5xx` 重试；**`4xx` 永不重试**。 |
| `source.oci` | Object | — | 从 OCI 镜像仓库拉取模块：`{image, pullPolicy?, pullSecretRef?}`。见[`source.oci`——从 OCI 镜像仓库拉取](#sourceoci从-oci-镜像仓库拉取)。 |
| `sha256` | String (64 hex) | — | 原始字节码的 SHA-256，编译前校验。`file` / `inline` / `oci` 可选；两种 HTTP(S) 来源均**必填**。 |

| 形态 | 定位 | 大小上限 | 分发路径 |
|---|---|---|---|
| `inline` | **开发/测试便利**，不是生产分发机制 | 解码后 1MiB（硬上限）；另受 K8s 对象/etcd 限制 | 随 CR 进 etcd；每次 conf_sync 全量携带 |
| `file` | 打进网关镜像或 initContainer 挂载的模块 | 64MiB 硬上限 | 镜像构建 / volume 挂载 |
| `url` / `urlSecretRef` | **生产推荐**——内部制品库（Nexus、Artifactory） | 64MiB 硬上限 | 网关直拉，配合 `source.fetch` 的 TLS/认证/重试与强制 `sha256` |
| `oci` | **生产推荐**——对齐 Istio 的 OCI 镜像分发 | blob 与解压后模块均为 64MiB 硬上限 | 网关直接从 OCI 镜像仓库拉取，配合有界内存缓存 |

### 排查制品升级停滞

先检查 Controller。Secret 缺失或授权不足时，所属 EdgionConfigData 可能出现 `ResolvedRefs=False`。查看资源条件，并用 `edgion_controller_resource_abnormal{kind="EdgionConfigData",err=~".*ResolvedRefs.*"}` 查询有容量上限的异常快照。资源恢复或删除后，下一轮快照会移除该异常。

在每台 Gateway 上用 `increase(edgion_gateway_wasm_refresh_failures_total[15m]) > 0` 告警。每台只有一条序列，OCI Always 清单探测失败或替换准备失败时，每次尝试计一次，无消费者时也生效。首次加载由已有模块加载指标覆盖。标签未变化、任务已取消或单个插件实例初始化失败均不增加计数。

旧版仍能服务时，制品可以保持 `Ready`。在上文需要鉴权的制品状态接口查看 `refreshFailed` 和 `refreshFailures`。确认当前服务标签健康或成功替换后，失败标记清除。再次探测到同一份已拒绝的制品时，保留标记且不重复计数。运行时制品槽位被替换或删除后，局部计数重置，进程总数继续累计。

请求 PluginLog 脱敏示例为 `wasm fallback=apps/auth-v1`，只显示实际选中的已授权制品。保留旧实例时使用 `retained`，同时发生回退和保留时使用 `fallback-retained`。切换版本不会改变在途请求的决策。正常命中首选时不增加日志。没有可用候选时只记一条失败消息，例如 `wasm unavailable:fail-close`。

### `source.oci`——从 OCI 镜像仓库拉取

```yaml
source:
  oci:
    image: registry.internal/wasm/header-demo:1.2.0   # 或 ...@sha256:<digest>
    pullPolicy: IfNotPresent                          # 可选：IfNotPresent | Always
    pullSecretRef:                                    # 可选，私有仓库使用
      name: registry-creds                            # kubernetes.io/dockerconfigjson 类型 Secret
```

| 字段 | 说明 |
|---|---|
| `image` | `registry/repo:tag` 或 `registry/repo@sha256:<digest>`。registry host 部分必填。 |
| `pullPolicy` | 不设置时遵循 Kubernetes 惯例：`latest` 或缺省 tag 为 `Always`，其余为 `IfNotPresent`。digest 引用永远视为已固定。`Always` 最多每 60s 重新解析一次 tag 对应的 digest，且仅在 digest 变化时才重新加载。 |
| `pullSecretRef` | 引用 `kubernetes.io/dockerconfigjson` Secret。跨命名空间时，ReferenceGrant 的来源是 EdgionConfigData。凭据必须匹配目标仓库，缺失时拒绝拉取。 |

为每个并发的 `Always` 刷新预留额外的 `max_artifacts` 名额和实例容量。若 A 正在服务，B 编译成功但初始化失败，加载修复后的 C 可能需要第三个名额。在途请求保留旧版本时也会占用名额。首次镜像编译或校验失败后，Gateway 继续检查 tag，摘要变化后重试。

支持的镜像形态（对齐 Istio）：媒体类型为
`application/vnd.module.wasm.content.layer.v1+wasm` 的层（由 `oras` 推送），或
一个包含 `plugin.wasm` 的单个 tar+gzip 层（普通 `docker build` 即可产出）。
OCI 来源的 `sha256` 仍是可选项——digest 链路本身已覆盖传输完整性——若设置，
会像其他来源一样对最终 wasm 字节做校验。

只有仓库地址、镜像路径和实际凭据都相同的拉取才共享缓存。匿名拉取单独隔离。通过摘要校验的 manifest 与 blob 按内容摘要缓存在进程内存中。默认保留预算为
256 MiB、最多 256 个条目；容量不足时按 LRU 淘汰，闲置 24 小时过期，后台每
60 秒清理一次。将 `wasm_oci_cache_max_bytes` 或 `wasm_oci_cache_max_entries`
设为 `0` 可禁用缓存保留。预算不足时可以跳过缓存，不影响有效模块的本次加载。

OCI 不再使用磁盘缓存或缓存目录配置。网关重启后需要重新下载制品，包括按
摘要固定的镜像。旧版本留下的缓存文件不会被读取或自动删除。最后一个 OCI
制品移除时会清空制品缓存；正在使用的编译模块及在途请求持有的模块引用不受影响。

字节预算统计载荷的实际分配容量，包括已从缓存淘汰、但仍被加载任务引用的字节。
它不是全部 Wasm 或进程内存的上限：最多四条 OCI 加载流水线还可持有受大小限制的
下载及解压缓冲区，编译结果、VM 实例和 guest 内存另有生命周期。缓存命中共享
原始字节，不复制整个载荷。manifest、blob、解压模块和令牌响应的大小上限分别
保持为 4 MiB、64 MiB、64 MiB 和 64 KiB。

相关网关配置字段为 `wasm_oci_cache_max_bytes`、`wasm_oci_cache_max_entries`、
`wasm_oci_cache_ttl_secs`、`wasm_oci_cache_purge_interval_secs`、
`wasm_oci_pull_timeout_secs` 和 `wasm_oci_pull_attempts`。条目上限超过 65,536
会被拒绝；TTL 或清理周期为零时在启动阶段调整为一秒。拉取超时及重试次数
独立于缓存容量限制。

限制（v1）：镜像仓库必须提供可公开验证的 TLS 证书（本地测试用的 loopback
仓库可使用明文 HTTP）；不支持镜像仓库镜像（registry mirror）。对于静态部署，
`source.file` 搭配 initContainer（或 Kubernetes 的 `image` volume source）
仍是 kubelet 原生的替代方案——`source.oci` 面向需要不重启 Pod 就热加载的
动态下发插件场景。

### url + 拉取强化（生产示例）

```yaml
spec:
  data:
    type: WasmArtifact
    config:
      source:
        url: "https://artifacts.internal/wasm/header-demo-1.2.0.wasm"
        fetch:
          tls:
            enabled: true
            validation:
              caCertificateRefs:
                - { kind: Secret, name: artifact-repo-ca }
          authHeaderSecretRef:
            name: artifact-repo-token
            key: authorization        # Secret 值形如 "Bearer eyJ..."
          timeoutMs: 10000
          retry: { attempts: 3, backoffMs: 500 }
      sha256: "3b9ab01e317198d9a4db07491a98cfbf3a28c39adf178089323fedd5809846ac"
```

说明：

- 重试仅针对传输错误与 `5xx`；`401`/`403`/`404` 立即失败（认证错误重试无意义，且会刷爆制品库日志）。
- 解析出的 `Authorization` 值在 admin `/configclient` 输出中显示为 `[redacted]`。

## HTTP callout（Pause/恢复）

`proxy_http_call`（官方 proxy-wasm SDK 实际导入的名字；host 同时兼容旧的 `proxy_dispatch_http_call` 拼写）允许 guest 在请求中途调用外部 HTTP 服务——proxy-wasm 生态最主流的插件形态（外部鉴权、风控评分、审计）。流程：

1. guest 在 `on_http_request_headers` 里 dispatch 一或多个 callout，返回 `Action::Pause`。
2. 网关在请求挂起期间（异步、不占 guest CPU 预算）执行这些 callout。
3. 每个结果经 `proxy_on_http_call_response` 投递；guest 读取 `HttpCallResponseHeaders` / `HttpCallResponseBody`，然后要么恢复请求（`resume_http_request` / `proxy_continue_request`），要么直接应答（`send_http_response` / `proxy_send_local_response`）。

语义与护栏：

- **寻址**：`upstream` 参数是目标 **origin URL**（`https://auth.internal:8443`），不是 Envoy 的 cluster 名。dispatch 的 header map 里的 `:path`、`:method`、`:authority` 伪头驱动外呼请求（`:authority` 作为 `Host` 发送）。
- 每次 callout 最多接受 1,024 对请求头，伪头也计入，同名请求头按出现次数计数。数量检查失败时，dispatch 同步返回 `BAD_ARGUMENT`（2），本次 callout 不会入队。
- **允许列表**：origin 必须（规范化后）精确匹配 `calloutAllowlist` 的某一项。没有允许列表 = 没有 callout。被拒绝的 dispatch 同步返回 `INTERNAL_FAILURE`。
- **请求 + tick 阶段**：响应头/body 阶段发起 dispatch 返回 `UNIMPLEMENTED`。`on_tick` 内的 callout 使用所属插件的授权，回调投递到 root context，见[定时器](#shared-data-与定时器)。
请求头 callout 要求返回 Action::Pause，且目标 origin 已由 calloutAllowlist 授权。dispatch 后返回 Continue 会按 failOpen 处理并丢弃实例。body/响应阶段不能 dispatch；tick 使用所属插件的授权。
- 同轮登记的外呼可并发执行，VM 按结果就绪顺序逐个回调，插件用 token 识别响应。若第二次操作依赖第一次的结果，请在第一次回调中登记。恢复请求或返回本地响应后，宿主会取消其余等待；已经发出的外呼可能已抵达对端。
- 要正常恢复请求，请等待所有已登记 token 的回调。在仍有 token 未交付时恢复请求，会触发配置的 `failOpen` 策略并丢弃 VM。插件已生成的本地应答会保留。
- 每个请求头阶段或每次 tick 最多登记 8 次外呼，分至多 4 轮执行。单次响应体上限为 256 KiB。同轮外呼从同一时刻开始计时，guest 超时为零时使用 `calloutTimeoutMs`，否则取两者较小值。请求的路由或 gRPC 截止时间约束所有轮次，过期后不再进入回调。
- **callout 失败**（连接错误、超时、响应体超限）：回调以 **0 个 header** 触发（proxy-wasm 惯例），guest 自行决定失败行为。宿主绝不因 callout 失败而 trap guest。
- **guest 不恢复**：所有 callout 完成后 guest 既没 continue 也没本地应答 → 宿主按 `failOpen` 处理（reason `no-resume`）。
- **epoch 预算**：`timeoutMs` 只约束每次 *guest* 钩子调用；callout 的网络等待发生在 guest 调用之间，不消耗 guest CPU 预算。

### callout 与 ExtProc 的分工

两者都是接入外部决策服务，方向不同：

- **ExtProc**（推模式）：网关把每个请求各阶段推给常驻外部处理器（gRPC）。外部服务拥有逻辑、需要看到全部流量时选它。
- **Wasm callout**（拉模式）：guest 逻辑内嵌网关，按需外呼。插件自己决定*是否/何时*咨询外部服务时（如先查缓存、未命中再校验 token）选它。

## 两种 body 模式，静态选择

Edgion 支持两种、有意区分开的 wasm body 行为：

| | 请求 body 整体缓冲模式 | 响应 body 观测 |
|---|---|---|
| 钩子 | `proxy_on_request_body` | `proxy_on_response_body` |
| 所在条目阶段 | `requestPlugins`（与 header 钩子同一条目） | `requestPlugins` 中启用 `response.body` |
| `body_size` | **完整 body** 长度 | **当前 chunk** 长度 |
| `proxy_get_buffer_bytes` 返回 | **完整缓冲 body** | 仅**当前 chunk** |
| 能否拒绝请求 | ✅（`proxy_send_local_response`） | ❌（响应头已发出） |
| 能否改写 body | ✅（`proxy_set_buffer_bytes`） | ❌ |
| 如何选择 | 静态：编译出的 guest 模块导出了 `proxy_on_request_body`；可选的 `body:` 块用于添加执行前 body 策略 | 启用 `response.body` 且 guest 模块导出 `proxy_on_response_body` |

是否捕获完整请求体取决于请求钩子导出和条目策略。响应体每次只交付当前块。回调返回 `Pause` 不能开启完整响应体缓冲。

### 请求 body 整体缓冲模式

Wasm 条目列在 `requestPlugins` 下、启用请求钩子且 guest 导出了 `proxy_on_request_body` 时，就会进入完整请求体模式。没有 `body:` 块时，`proxy_on_request_headers` 返回 `Continue`（即没有已经拒绝或 trap）之后，网关才会懒捕获完整的请求 body。随后网关调用 `proxy_on_request_body` **恰好一次**：`body_size` 为完整 body 的长度、`end_of_stream = true`，`proxy_get_buffer_bytes(HttpRequestBody, 0, body_size)` 返回完整内容。guest 可以检视完整 body——用于请求体 WAF、敏感信息扫描或签名校验——像在 header 钩子里一样通过 `proxy_send_local_response` 拒绝请求，或通过 `proxy_set_buffer_bytes(HttpRequestBody, start, size, bytes)` 改写请求。

需要注意的现状与限制：

- **通过可选的 `body:` 添加策略门控。** 导出的钩子会开启请求捕获；`body:` 则在 Wasm 请求头钩子之前添加通用门控。它的 `maxBodySize` 是叠加在网关物理上限之上的**单插件策略限制**，不是缓冲区分配大小：超过限制时，默认的 `onReadFailure: failClose` 返回 `413`，而 `failOpen` 会跳过整个 Wasm 条目。`conditions` 决定是否执行这层前置门控策略；条件要求跳过时，内部 Wasm 仍会因为导出的钩子而稍后捕获 body。如果 guest 没有导出 `proxy_on_request_body`，配置 `body:` 仍会在请求头钩子之前捕获，但不会运行 body 钩子。
- **上限**：缓冲受已解析的 `EdgionGatewayConfig.spec.requestBody` 策略约束，不是某个插件专属的分配值。
- **共享且有界的捕获。** 该模式复用其他完整请求体插件使用的请求级 body 存储。捕获是懒执行的，受网关物理上限约束，超过内存阈值后会溢写磁盘，并向 guest 暴露此前插件产生的当前不可变 body 版本。网关物理上限和不符合缓冲条件的请求始终 fail-close。
- **编辑占用的内存。** 只读钩子共享已捕获的正文。首次编辑及后续扩容均受网关请求体内存预算约束。预算不足时，即使启用了 `failOpen`，网关也会返回 HTTP 503，并丢弃本次正文回调暂存的正文和请求头修改。
- **严格的范围语义。** `[start, start + size)` 必须完全包含在当前暂存 body 内。长度为零的范围表示插入；`start == body length` 且 `size == 0` 表示追加；替换字节为空表示删除所选范围。无效范围返回 `BAD_ARGUMENT`，超过物理 body 上限返回 `INTERNAL_FAILURE`。
- **有界的修改工作量。** 每次请求 body 钩子的累计修改工作量上限，为已解析网关物理 body 上限的两倍。每个操作计入替换字节；如果操作改变长度，还会计入必须搬移的尾部字节。该预算允许正常的范围修改，以及在任意已配置 body 上限下最多两次等长完整重写，同时阻止反复整体重写或在开头循环插入/删除放大 CPU 和内存带宽消耗；物理上限较小时，该预算也会同比缩小。超过预算的操作返回 `INTERNAL_FAILURE`，且不会改变暂存 body。 如果编辑需要扩容已有的可写缓冲区，复制到新缓冲区的前缀也计入工作量。因此，连续的小幅追加可能会在达到正文大小上限前耗尽修改工作量。
- **SDK 错误行为。** host 返回上述 ABI 状态时不会主动 trap guest，但部分高级 proxy-wasm SDK helper（包括 Rust 的 `set_http_request_body`）会在 host 调用返回非 OK 状态时 panic；使用此类 helper 时应在 guest 内先校验范围和输出大小。
- **原子发布。** 同一钩子内的所有成功写入先更新私有暂存区；被拒绝的 host 调用不会由该次调用改变暂存区。继续转发的钩子返回后，网关才把最终字节一次性发布到共享请求 body 存储；trap 或发布失败不会暴露发布到一半的 body。本地响应已经终止代理请求，因此跳过发布。后续插件、请求镜像、重试和上游重放均读取已提交的同一代 body；上游 framing 按最终长度重新计算。
- **捕获时机取决于是否配置 `body:`。** 配置后，通用门控会先捕获并应用策略，再运行任何 Wasm 钩子；未配置时，先运行请求头钩子，只有干净的 `Continue` 才继续懒捕获并运行 body 钩子。两条路径中的 body 钩子看到的是同一个完整请求版本。未导出 `proxy_on_request_body` 的 guest 会完全跳过 body 阶段。

请求 body guest 的最小形态：

```rust
use proxy_wasm::traits::{Context, HttpContext};
use proxy_wasm::types::Action;

impl HttpContext for BodyScanner {
    fn on_http_request_headers(&mut self, _n: usize, _eos: bool) -> Action {
        Action::Continue // 放行到 body 钩子
    }

    // 只会被调用一次，拿到的是完整请求 body（Edgion 已经帮你缓冲好了——
    // 不需要经典的 `if !end_of_stream { Pause }` 那套动作）。
    fn on_http_request_body(&mut self, body_size: usize, _end_of_stream: bool) -> Action {
        if let Some(body) = self.get_http_request_body(0, body_size) {
            if body.windows(6).any(|w| w == b"secret") {
                self.send_http_response(403, vec![], Some(b"request body denied"));
            }
        }
        Action::Continue
    }
}
```

### 响应 body 观测（只读）

在 Wasm 条目上设置 `response.body: true`，每个上游响应块都会在同一个 HTTP 上下文中交给插件，主响应保持流式传输。

> ### ⚠️ 按 chunk 而非整体——移植 guest 前必读
>
> `body_size` 是**当前 chunk** 的长度，`proxy_get_buffer_bytes(HttpResponseBody, …)` **只返回该 chunk**，body 从不跨 chunk 累积。
>
> **后果**：一个按动态缓冲范式写的 guest——
> ```rust
> if !end_of_stream { return Action::Pause; }             // 期望宿主缓冲
> let body = self.get_http_response_body(0, body_size)?;  // 以为拿到完整 body
> ```
> 若插件在非末尾块返回 `Pause`，Gateway 会递增 `edgion_wasm_body_pause_unsupported_total{module}`，记录请求诊断并停止该绑定的后续观测。响应继续转发。

在每 chunk 模型下正确的用法：

- 运行摘要、累计字节数等有界增量状态可放在 HTTP 上下文。即便字节码相同，各条目仍分别持有绑定。
- **严格只读**：不能改写 body 或短路已开始的响应。附属 body/trailer frame 还拒绝日志和 Pause；有界状态仅用于观察，不能用于响应拦截。
- 每个 chunk 在缩减的 CPU 预算（`timeoutMs / 10`，下限 10ms）下执行，慢 guest 拖不垮长流；body 钩子 trap **绝不断流**（实例被丢弃，流继续，与 `failOpen` 无关）。
- 当模块未导出 `proxy_on_response_body` 时，宿主跳过 guest 响应体回调。

## Shared data 与定时器

### Shared data

`proxy_get_shared_data` / `proxy_set_shared_data` 提供带 proxy-wasm CAS 语义的插件运行时 KV（每 key 单调递增的 CAS 令牌；`set` 携带非零期望 CAS 且不匹配时返回 `CasMismatch`；CAS 0 无条件写；空值删除 key）。

- **作用域：单个网关进程内的一个配置插件实例。** 该实例的池化 VM 和 tick 跨请求共享数据。通用插件层会在同一配置代次中复用同一条目的插件实例；不同条目和重建后的配置代次各自拥有独立 store，即使字节码与配置完全相同。集群级协调使用 `rate_limit_redis`。
- **授权隔离：** tick 只使用所属插件的 allowlist；其他条目无法读取其 shared data，也不能为它增加可访问地址。
- 上限：单值 64KiB，每模块总量 4MiB。超限写入返回 `BAD_ARGUMENT`。总量按 key + value 字节**外加每条目约 128B 固定开销**记账（近似真实内存占用），因此海量小 key 场景可用的逻辑空间相应减少——该上限约束的是实际内存，而不只是负载字节。
- 生命周期：加载代次的最后一个持有者释放后回收，包括尚未结束的请求租约（见[插件运行时生命周期](#插件运行时生命周期)）。插件重建或 OCI 模块刷新从空 store 开始；新旧 store 可以短暂并存。

### 定时器（`on_tick`）

定时器使用独立持久 VM，成功 tick 之间保留 root 字段。该实例与请求 VM 分离，只通过显式 shared KV 共享状态；trap 会导致定时器 VM 被替换。周期下限仍为 100ms，退休会取消任务，同步执行受钩子截止时间约束。

典型模式：`on_tick` 发 callout 拉取最新规则集写进 shared data，请求钩子读取（限流规则热刷新、风控名单同步、配置轮询）。

#### `on_tick` 内的 callout

`on_tick` 可以像请求阶段一样 dispatch HTTP callout，差异在于：

- **没有 Pause/恢复**：`proxy_on_tick` 没有 Action 返回值；钩子期间排队的 callout 在钩子返回后立即执行，每个结果经 `proxy_on_http_call_response` 投递到 **root context**（与实例同生命周期——不涉及任何请求级上下文）。
- **插件独立授权。** tick 使用本插件实例的 `calloutAllowlist` 和 `calloutTimeoutMs`。空 allowlist 禁用本插件的 tick 外呼；使用相同字节码的其他插件既不能授予权限，也不会产生冲突。
- tick 与请求外呼使用相同的同轮调度、登记次数、响应体上限及插件超时。

## 失败语义

所有失败模式共用同一个 `failOpen` 决策：

| Reason | 触发条件 | PluginLog |
|---|---|---|
| `load` | 模块下载、解码、兼容性检查或编译失败，`sha256` 不匹配，或实例初始化失败（`on_vm_start`/`on_configure` 返回 false）。 | `wasm unavailable:fail-open` / `fail-close` |
| `acquire` | 请求时实例池无法产出可用 VM（如 pooling allocator 槽位耗尽）。 | `wasm acquire:…` |
| `trap` | guest panic、`unreachable`、CPU 预算超限，或在钩子（含 callout 回调与上下文关闭）中出错。 | `wasm trap:…` |
| `callout` | callout 解析结构性失败（如 guest 回调在投递中 trap）。 | `wasm callout:…` |
| `no-resume` | guest 因 callout 挂起，但全部完成后既未恢复也未应答。 | `wasm no-resume:…` |
| `body read` | 完整请求 body 在允许捕获后读取失败。阶段拒绝和捕获存储失败仍无条件 fail-close。 | `wasm body read:…` |
| `body mutation` | 发布 guest 最终暂存的请求 body 失败；其 body 与请求 header 操作都不会部分提交。 | `wasm body mutation:…` |

- **`failOpen: false`**（默认）——请求以 `500` + `wasm plugin error` 短路。
- **`failOpen: true`**——记录失败，插件链继续。

### trap 污染与恢复

trap（或其他故障）的 VM 实例会被**污染**：直接丢弃而不回池，释放其槽位。下一个请求从缓存的编译模块重新实例化（便宜——只有 `Module::new` 昂贵）。guest panic 绝不会 crash、挂起或损害网关进程。

### 超时

每次钩子调用由 `timeoutMs` 经 wasmtime **epoch 中断**约束：后台 ticker 每 10ms 递增引擎 epoch，deadline 在*每次* guest 调用（header 钩子、callout 回调、body chunk、tick）开始时重新武装。有效粒度约 10-20ms。callout 的网络等待发生在 guest 调用之间，不占 guest 预算。

### 宿主侧资源上限

`timeoutMs` 约束的是执行*时间*，而非宿主*内存*。另有两道上限约束单次钩子能在宿主侧分配的内存，防止有 bug 或恶意的 guest 把进程推向 OOM（OOM 会波及无关的路由与租户——`failOpen` 无法从全进程内存耗尽中恢复）：

- **每阶段 ABI 保留预算**——guest 在单次钩子内通过反复 ABI 调用累积的宿主保留量（排队的 header 操作、`proxy_log` 日志行、`proxy_set_property` 条目）上限为 **32 MiB / 20 万次操作**。超预算后后续 ABI 调用返回错误状态且**不做任何部分变更**；这些累积器在钩子返回时清空。合法的 header/日志/属性用量远低于此。
- **guest 线性内存上限**——guest 内存增长上限 **128 MiB**（表 2 万项），远高于任何真实 proxy-wasm 工作集；可通过 `gateway.wasm_limits` 设置更低的部署上限。这同时约束了 guest 传给宿主调用的任何单个值的大小。

此外，**每阶段 header 写入上限**为 **1,024** 次（见宿主调用表），使 guest 的 header 写入低于网关 header 表可能失败的规模。整表回写请求头的 guest 在客户端发送超过 1,024 个 header 时会失败，而 HTTP/2 允许这样做。在 `failOpen: true` 下，该 guest 对这个请求的修改随之被跳过，因此不要依赖这类 guest 来清除与安全相关的 header。

## 插件运行时生命周期

制品负责后台下载、校验、编译和 OCI 刷新。多个插件可共享编译结果。每个插件条目独立管理实例池、共享数据、定时器和外呼权限。请求选择首个就绪且有权使用的版本，并持有到请求结束。

- 同一制品的摘要、下载位置、引用与安全策略不变时，仅轮换有效的签名查询参数或鉴权凭据会保留已就绪的模块。删除 Secret 或撤销授权后，新请求改选下一项。无可用项时按 `failOpen` 处理。
- OCI `Always` 刷新失败时保留仍获授权的可用版本。新版本初始化成功后接管请求。移除插件会释放其运行状态，制品仍可预热。
- **容量规划。** 所有运行时使用共享引擎的 pooling allocator。容量需覆盖全部插件条目及短暂并存的新旧代次；`edgion_wasm_modules_loaded` 统计存活的编译运行时代次。

## 指标

`module` 标签区分制品来源。签名地址应放入 Secret，私有来源标签不携带真实 URL。`edgion_wasm_modules_loaded` 为进程级指标。

| 指标 | 类型 | Labels | 含义 |
|---|---|---|---|
| `edgion_wasm_module_load_total` | counter | `result=ok\|error` | 统计制品准备结果。容量不足和 OCI 替换失败计入 `error`。仅检查清单摘要与插件实例初始化不计入。 |
| `edgion_wasm_module_compile_duration_ms` | histogram | | `Module::new` 耗时 |
| `edgion_wasm_module_released_total` | counter | | 最后一个持有者退出后释放的加载运行时代次数 |
| `edgion_wasm_instance_instantiate_total` | counter | | 新实例化（池 miss） |
| `edgion_wasm_instance_discard_total` | counter | `reason=poisoned\|over_capacity` | 未回池而被丢弃的实例 |
| `edgion_wasm_pool_size` | gauge | | 该来源标签最后上报的池内实例数，不汇总独立运行时 |
| `edgion_wasm_hook_duration_ms` | histogram | `phase` | guest 钩子耗时（`request_headers`、`request_body`、`response_headers`、`response_body`、`http_call_response`、`tick`） |
| `edgion_wasm_trap_total` | counter | `phase` | trap / 协议违规 |
| `edgion_wasm_fail_mode_total` | counter | `reason`、`mode=open\|close` | fail-mode 决策 |
| `edgion_wasm_callout_total` | counter | `result=ok\|error\|denied\|over_limit` | 所属插件授权下的 callout 结果 |
| `edgion_wasm_modules_loaded` | gauge | | 存活的编译运行时代次数，包括初始化中及旧租约仍持有的代次 |
| `edgion_wasm_shared_data_bytes` | gauge | `module` | 同一模块标签下所有存活 store 的 shared-data 字节总和，包括同时存活的新旧代及不同配置变体；计入 key、value 和每条目约 128B 开销。4MiB 上限针对单个 store，汇总值可以超过它。最后一个 store 释放后归零，零值序列之后可按配置的空闲超时被淘汰。 |
| `edgion_wasm_body_pause_unsupported_total` | counter | `module` | guest 在响应体观测时返回 Pause。该绑定停止观测，响应继续转发。 |

trap 风暴表现为 `edgion_wasm_trap_total` 与 `edgion_wasm_instance_discard_total{reason="poisoned"}` 同步上涨。

## `PluginLog` 格式

- `wasm ok ops=N logs=M`——成功；应用了 `N` 个 header 操作，本次回调中计入 `M` 行 guest 日志。
- `wasm ok ops=N pause-ignored`——guest 返回 `Pause` 但既没 dispatch callout 也没发本地响应；请求继续。
- `wasm callouts=N leftover=M`——请求阶段解析了 `N` 个 callout（`M` 个被轮次上限丢弃）。
请求头 callout 要求返回 Action::Pause，且目标 origin 已由 calloutAllowlist 授权。dispatch 后返回 Continue 会按 failOpen 处理并丢弃实例。body/响应阶段不能 dispatch；tick 使用所属插件的授权。
- `wasm local <status>`——guest 发送了本地响应。统计 `wasm local 403` 条目即可汇总插件返回的 403 次数。需要按规则分组时，插件可以在本地响应头中写入可公开的非敏感规则 ID，再由运维配置 `AccessLogExtern`，通过 `from: respHeader` 采集实际写入的响应头。默认脱敏模式会把自定义头的值显示为 `***`；要区分不同规则，请把这个公开头的名称加入 `EdgionGatewayConfig.spec.accessLogExtern.unmaskedKeys.respHeader`。客户端也会收到这个响应头。
- `wasm <reason>:fail-open` / `wasm <reason>:fail-close`——上文失败原因之一。

## 剩余限制

- **请求 body 整体缓冲模式由导出的钩子选择**：共享运行时会在网关物理上限约束下懒捕获完整请求。可选的 `body:` 块用于添加执行前条件、单插件 `maxBodySize` 和 `onReadFailure` 处理，而不是捕获开关。见[请求 body 整体缓冲模式](#请求-body-整体缓冲模式)。
- **响应侧没有整体缓冲模式**：主上游响应始终保持流式传输。Wasm 响应 body 观测仅按 chunk、只读——不能改写 body，不能在 body 阶段短路，`Action::Pause` 无法兑现——因此按标准整体缓冲范式写的 guest 只会看到当前 chunk。见[响应 body 观测](#响应-body-观测只读)一节的警告。
- **仅支持请求 body 改写**：`proxy_set_buffer_bytes(HttpRequestBody, ...)` 仅在完整请求 body 钩子内有效。响应 body 写入仍返回 `STATUS_UNIMPLEMENTED`，其他阶段返回明确的 ABI 错误。
- **静态选模式，非动态 Pause/Continue**：不同于 Envoy，插件拿到哪种 body 模式在模块加载时就由编译出的 guest 导出了哪些钩子决定，而不是由 guest 每次请求返回的 `Action` 决定。见[两种 body 模式，静态选择](#两种-body-模式静态选择)。
- **无 gRPC callout**（`proxy_dispatch_grpc_call`）：调用即 trap。
- 请求头 dispatch 必须返回 Pause，否则按 failOpen 处理并丢弃执行实例。body/响应阶段不能 dispatch；tick callout 仍使用插件自身的授权。
- **无 shared queue、foreign function、guest 自定义 metrics**：调用即 trap。
- 每个激活的 Wasm 条目与它的响应钩子共用一个 HTTP 上下文。
- **`source.oci` v1 限制**：镜像仓库必须提供可公开验证的 TLS 证书（本地测试用的 loopback 仓库可使用明文 HTTP）；不支持镜像仓库镜像（registry mirror）。见[`source.oci`——从 OCI 镜像仓库拉取](#sourceoci从-oci-镜像仓库拉取)。

## 编写 guest

建议从固定版本的 Rust 参考 guest 开始。语言拥有 Proxy-Wasm SDK 不代表其编译产物或运行语义匹配 Edgion；须按命名档位验证具体 SDK、编译器与 target 组合：

- 源码：`edgion-tests/wasm/header-demo/src/lib.rs`
- 使用官方 [`proxy-wasm` Rust SDK](https://crates.io/crates/proxy-wasm) v0.2 构建。
- `Cargo.toml`：`crate-type = ["cdylib"]`、`proxy-wasm = "0.2"`、自带 `[workspace]` 表（不进主 Edgion workspace，因为它只面向 `wasm32-unknown-unknown` 构建）。
- 构建：`rustup target add wasm32-unknown-unknown`，然后 `./edgion-tests/wasm/build.sh`——release 编译并把产物拷到 `edgion-tests/wasm/artifacts/header_demo.wasm`。

guest 的最小形态（摘自参考模块）：

```rust
use proxy_wasm::traits::{Context, HttpContext};
use proxy_wasm::types::Action;

proxy_wasm::main! {{
    proxy_wasm::set_http_context(|_context_id, _root_context_id| -> Box<dyn HttpContext> {
        Box::new(MyPlugin)
    });
}}

struct MyPlugin;
impl Context for MyPlugin {}

impl HttpContext for MyPlugin {
    fn on_http_request_headers(&mut self, _num_headers: usize, _end_of_stream: bool) -> Action {
        self.set_http_request_header("x-wasm-added", Some("yes"));
        Action::Continue
    }

    fn on_http_response_headers(&mut self, _num_headers: usize, _end_of_stream: bool) -> Action {
        self.set_http_response_header("x-wasm-resp", Some("yes"));
        Action::Continue
    }
}
```

外部鉴权 callout guest 形如：

```rust
impl HttpContext for AuthPlugin {
    fn on_http_request_headers(&mut self, _n: usize, _eos: bool) -> Action {
        self.dispatch_http_call(
            "https://auth.internal:8443",       // origin — must be in calloutAllowlist
            vec![(":method", "GET"), (":path", "/verify"), (":authority", "auth.internal")],
            None, vec![], Duration::from_millis(500),
        ).unwrap();
        Action::Pause
    }
}

impl Context for AuthPlugin {
    fn on_http_call_response(&mut self, _token: u32, num_headers: usize, _body: usize, _trailers: usize) {
        if num_headers > 0 && self.get_http_call_response_header(":status").as_deref() == Some("200") {
            self.resume_http_request();
        } else {
            self.send_http_response(403, vec![], Some(b"denied"));
        }
    }
}
```

参考 guest 实现的完整契约（含 panic、本地响应测试路径）与产物重建方法见 `edgion-tests/wasm/README.md`。参考 guest 同时演练了完整请求 body 模式（`on_http_request_body`）和按 chunk 的响应 body 观测（`on_http_response_body`）。

## FAQ

### Q：支持哪些 proxy-wasm ABI 版本？

`0.2.0` 与 `0.2.1`（Rust/C++ SDK 导出的 `proxy_abi_version_0_2_x`）。不支持或混合的标记集合会使兼容性检查失败；完全没有标记时，只要 import 与 hook 均兼容，模块会在 WARN 后加载。

### Q：我的 callout 从未被执行？

请求头 callout 要求返回 Action::Pause，且目标 origin 已由 calloutAllowlist 授权。dispatch 后返回 Continue 会按 failOpen 处理并丢弃实例。body/响应阶段不能 dispatch；tick 使用所属插件的授权。

### Q：我的请求意外返回了 `500`，而不是运行 `proxy_on_request_body`？

确认 `Wasm` 条目位于 `requestPlugins`，并且编译出的 guest 确实导出了 `proxy_on_request_body`。然后检查网关物理上限和请求是否允许缓冲（gRPC 和携带 body 的升级请求会被拒绝）。如果条目配置了 `body:`，还应检查其 `conditions`、`maxBodySize` 和 `onReadFailure`：fail-close 的限制或读取失败会拒绝请求，fail-open 的策略失败会跳过整个条目；准入拒绝和网关物理上限绝不会 fail-open。

### Q：guest 模块在响应阶段不生效？

从 `upstreamResponseFilterPlugins` 或 `upstreamResponseBodyFilterPlugins` 迁移仅响应条目时，将条目移至 `requestPlugins`，设置 `requestHooks: false` 并分别开启 `response.headers` 或 `response.body`。依赖独立状态的实例应分别配置。迁移后，条件在请求到达该条目时只判断一次，请复核依赖后续头部或上下文变更的条件。响应头回调移至最终上游异步阶段，多个插件改写同名头时应核对顺序。仅响应条目配置请求 `body:` 策略时，系统会报告该策略不适用，并跳过 `body.conditions` 中的 Secret 引用。条目级 `conditions` 仍要求其引用的凭据解析成功。

### Q：controller 拒绝了我的 EdgionPlugins 资源？

常见原因：`source` 的 `file`/`inline`/`url`/`urlSecretRef`/`oci` 设置了零个或多个；`source.url` 未配 `sha256`；`sha256` 不是 64 位十六进制；`source.inline` 不是合法 base64 或解码超过 1MiB；非 HTTP(S) 来源使用 `source.fetch`；`source.oci.image` 不是合法的 `registry/repo:tag` 或 `registry/repo@sha256:<digest>` 引用；`calloutAllowlist` 条目不是干净的 `scheme://host[:port]` origin；`timeoutMs`/`calloutTimeoutMs` 超出 `1..=10000`；`instancePoolSize` 超出 `1..=64`。

### Q：我覆写了磁盘上的 `.wasm` 文件，但网关还在跑旧构建？

就地覆盖文件不会触发重载。使用新文件名和新制品名，确认各 Gateway 就绪后再更新 `artifactRefs`。

### Q：两个请求之间能共享状态吗？

能——用 `proxy_{get,set}_shared_data`，同一个配置插件实例的所有池化 VM 在**单个网关进程内**共享。分别配置的条目不共享这些状态。它不跨网关副本复制；集群级协调仍属于 `rate_limit_redis`。

## 相关链接

- [ExtProc 插件](./ext-proc.md)——gRPC 推模式方案（见 [callout 与 ExtProc 的分工](#callout-与-extproc-的分工)）
- [Filters 总览](../README.md)

## 响应头策略

响应 map 操作及本地回复头遵循此策略。整体替换仅替换可编辑字段，保留受保护字段；允许的重复 `Set-Cookie` 值仍分别保留。被拒绝的操作沿用现有尽力执行方式。

[响应头策略](../gateway-api/response-header-modifier.md#response-header-policy).
