# 未知配置字段检测

`EdgionPlugins`、`EdgionStreamPlugins`、`EdgionConfigData` 的类型化变体，以及 `LinkSys`
的类型化 provider 配置，都把配置放在 CRD 中保留未知字段的节点下。其结果是：Kubernetes API server 不会裁剪掉这些 `config` 块中拼写错误的
键，Controller 的 Rust 反序列化就成了唯一还存在的关口。如果没有专门的检查，无法识别的键会
被静默丢弃：`deny:` 被误写成 `denys:`，会让某个 `IpRestriction` 条目的 deny 列表变成空、
`Accepted: True`，而任何地方都不会提示这条规则从未被加载。对于安全相关的插件来说，这是
fail-open（失败即放行），而不是无害的空操作。

对于 `EdgionConfigData`，检测器覆盖 `KeyList`、`IpList`、`RequestAccessUrlAllowList`、
`Selector` 类型化 payload。ClusterRegionSetting 的未知字段会在反序列化时被拒绝。类型化策略数据内部的凭据与认证子结构仍然是
严格的安全边界。`data.type: Misc` 是文档明确声明的自由格式逃生口，因此
`Misc.config` 下的任意键不会被报告。Kubernetes 会保留 `spec` 直属的未知键，但会裁剪
与 `spec.data.config`、`spec.data.type` 同级的未知键。FileSystem、etcd 和 Admin 入口可以报告这些同级键。

更新已有配置前，请删除 `spec.active`。Kubernetes 会拒绝该字段及 Controller 专用的
`spec.currentStatus`。选择档位时，请设置 `Selector` 的 `spec.data.config.active`。
禁用资源时，请设置 `spec.enable: false`。如果引用的 Selector 被禁用，Canary 会回退到基础档位，
RequestAccessPolicy 会拒绝请求。

对 `WasmArtifact`、`WafPolicy`、`WafRuleBundle` 和 `ProxyProtocolTrust`，Admin API 会拒绝含有
`spec.active` 的写入请求，返回 HTTP 400 并保留原配置。FileSystem 和 etcd 会报告该非法字段，
阻止使用这份输入。`WasmArtifact` 还会拒绝 `spec` 直属的其他未知键。

对于 `LinkSys`，检测器覆盖 `redis`、`etcd`、`elasticsearch`、`kafka`、`webhook` 和
`httpdns` 六种类型化 provider 配置。声明为 map 或任意 JSON 的字段，其内部仍是开放边界；
检测器不会把已知 JSON 兼容字段的内容误当成 LinkSys schema，但仍会报告它旁边的未知同级键。

本文档是这个检测器的运维指南。

## 明确表态

普通受支持配置中的未知非凭据字段属于提示性诊断：`UnknownConfigFields` 报告这些字段，
不改变 `Accepted` 或阻止同步。凭据子结构仍然严格校验。安全敏感的 ConfigData 类型
（`ProxyProtocolTrust`、`WafRuleBundle`、`WafPolicy`）会拒绝未知配置字段。
如需准入检查，可在 apply 前调用 `POST /api/v1/validate/{kind}`。

如果已知 HTTP 插件的 `config` 无法解码，例如 `LdapAuth` 的 `ldapPort` 填成了文本，
Admin API 的 POST 和 PUT 会返回 HTTP 400，保留已有资源及其生效配置。即使 Controller
在 Kubernetes 模式下没有加载本地 CRD 校验器，只读校验接口也会通过 `validationErrors`
报告这类错误。向 Kubernetes API 提交清单时，由集群实际安装的 CRD 执行结构校验。
如果文件系统、etcd 或 Kubernetes 中已经存有这类配置，Controller 仍能读取这份
`EdgionPlugins` 及同一列表中的其他资源，并在问题资源上报告
`Accepted=False`，指出阶段和从零开始的条目下标。即使禁用了该条目，Gateway 也会拒绝
使用这条无效插件链的流量。请在提交的清单中修正对应条目后重新应用。

未知扩展**类型**的语义不同。LinkSys 的 `spec.type` 和 EdgionConfigData 的
`spec.data.type` 是开放的 CRD 字符串，但当前二进制不支持的类型会报告
`Accepted=False/Invalid`。类型化解码器丢弃其名称和配置，同步无效标记以撤下旧客户端或
数据索引。ConfigData overlay 使用 base 回退；严格信任策略和必需的 WAF 引用继续判为无效。
无效标记保留空的 `config: {}`。Admin 写入会持久化该标记，因此修正类型或升级 Edgion 后，
还需要重新应用原始配置才能恢复。嵌套枚举和已知配置的校验保持不变。

## 直接写入文件或 etcd 的 YAML

对 `EdgionPlugins`、`EdgionStreamPlugins`、`EdgionConfigData` 和 `LinkSys`，
请在每一层使用唯一的字符串键，包括准备让 Controller 忽略的扩展字段。
如果扩展用列表或映射作键（例如 `? [a, b]`），Controller 可能仍会加载资源，
但会跳过整份文档的未知字段检测。此时日志会出现 `unknown_fields_json_convert_skip`。

这种扩展还会影响同一文档中其他字段的解析。

- 扩展在 `metadata` 之前时，注解 `{1_6: first, '1_6': second}` 可能只保留后值。
  在任一位置，扩展都可能使不同的键 `1_6` 和 `16` 被误判为重复，导致文件启动扫描跳过该资源。
- 对于 `EdgionConfigData` 的 `Misc` 数据，`spec.data.config.id` 中的裸整数
  `18446744073709551617` 可能被舍入为 `18446744073709551616`。需要精确保留的大整数标识符请写成字符串，如 `'18446744073709551617'`。

删除复杂键或改用字符串键，再用 `POST /api/v1/validate/{kind}` 检查原始 YAML。
该接口对含上述复杂键的文档返回 HTTP 400。仅调整扩展字段的位置无法避免所有问题。

## 发现结果出现在哪里

运维人员可以在四个地方看到发现的问题：

1. **一条 `warn!` 日志**，在资源被 apply 的那一刻由 Controller 打出，携带该资源的
   namespace/name 以及有界的无法识别键路径摘要：最多 20 条具体路径并附带省略标记，且每条
   路径最多 512 字节。
2. **资源自身的 `UnknownConfigFields` 状态条件**：

   ```yaml
   status:
     conditions:
       - type: UnknownConfigFields
         status: "True"
         reason: UnknownFieldsDetected
         message: "requestPlugins[0].config.denys"
   ```

   `kubectl describe` 会像展示其他条件一样展示它。它**不会**影响 `Accepted`（其含义仍然是
   "资源有效且已同步"），也**不会**计入 `edgion_controller_resource_abnormal` 指标——运维
   人员的拼写错误不属于资源健康异常。修正键之后，下一次 apply 会自动移除这个条件；它不会
   停留在过期的 `True` 状态。

3. **`GET /api/v1/diagnostics/unknown-fields`**——覆盖 Controller 当前持有的每一个
   `EdgionPlugins`、`EdgionStreamPlugins`、`EdgionConfigData` 和 `LinkSys` 资源的全局汇总视图：

   ```json
   {
     "success": true,
     "data": {
       "total": 2,
       "truncated": false,
       "items": [
         {
           "kind": "EdgionPlugins",
           "namespace": "default",
           "name": "auth-chain",
           "paths": ["requestPlugins[0].config.denys"]
         }
       ]
     }
   }
   ```

   需要标准的 Admin API bearer token。`total` 是在 100 条响应上限之前的真实计数；触及上限
   时 `truncated: true`。

4. **Admin API 写入响应中的 `warnings`**——当你通过 Admin API `POST`/`PUT` 一个
   `EdgionPlugins`、`EdgionStreamPlugins`、`EdgionConfigData` 或 `LinkSys` 文档，且其中含有无法识别的键时，响应会立即携带
   它：

   ```json
   {
     "success": true,
     "data": "EdgionPlugins created",
     "warnings": ["requestPlugins[0].config.denys"]
   }
   ```

   这是唯一没有"第二次机会"在别处上报发现的入口：Admin API 写入路径会先做一次类型化的
   round-trip 再持久化，这会在文档写入存储**之前**就把无法识别的键剥离掉。文件系统 loader、
   etcd loader，以及 Kubernetes watcher 都会在各自的入口上捕获同一类发现，但如果你是通过
   Admin API 写入的，这条响应就是唯一能看到发现结果的地方。写入本身依然会成功
   （`success: true`）——这与上面"只警告、不阻断"的立场一致，属于提示性信息。

## 搭建自己的阻断关卡

`POST /api/v1/validate/{kind}` 提供了针对一份文档（按你实际将要 apply 的样子）的同步、无副
作用的判定结果——不会持久化任何东西，也不会推进 resourceVersion：

```
POST /api/v1/validate/EdgionPlugins
<文档内容，YAML 或 JSON，与实际 apply 时一致>

{
  "success": true,
  "data": {
    "ok": false,
    "unknownFieldCheck": "performed",
    "unknownFields": ["requestPlugins[0].config.denys"],
    "schemaErrors": [],
    "validationErrors": []
  }
}
```

`unknownFieldCheck` 对 `EdgionPlugins`、`EdgionStreamPlugins`、`EdgionConfigData` 和 `LinkSys` 是
`"performed"`，其余所有类型都是 `"unsupported"`。请务必检查
这个字段，不要想当然地认为空的 `unknownFields` 就意味着"检查过、没发现问题"：对于
`unsupported` 的类型，它的含义是"根本没有检查"。把这个接口接入你想用来实现阻断的任何关卡
——`ValidatingAdmissionWebhook`、GitOps 流水线里的 CI 步骤，或是你自己工具里
`kubectl apply` 之前的检查。

## 相关文档

- [EdgionPlugins —— HTTP 插件](https://github.com/Pandaala/Edgion/blob/main/skills/02-features/03-resources/13-edgion-plugins.md)
  与 [EdgionStreamPlugins —— Stream 插件](https://github.com/Pandaala/Edgion/blob/main/skills/02-features/03-resources/14-edgion-stream-plugins.md)
  ——`UnknownConfigFields` 条件的上下文说明。
- [EdgionConfigData](https://github.com/Pandaala/Edgion/blob/main/skills/01-architecture/05-resources/15-edgion-config-data.md)
  ——类型化变体、开放的 `Misc` 边界与 Controller 处理流程。
- [LinkSys](https://github.com/Pandaala/Edgion/blob/main/skills/02-features/03-resources/18-link-sys.md)
  ——provider schema、开放边界与状态行为。
- [Admin API —— diagnostics 与 validate 接口](https://github.com/Pandaala/Edgion/blob/main/skills/01-architecture/01-controller/02-admin-api.md)
  ——完整的接口参考。
- [插件策略（允许清单 / 拒绝清单）](./plugin-policy.md)——EdgionGatewayConfig 中的 GatewayClass 作用域执行控制；
  这是实际执行的策略，与未知字段的提示性状态不同。
