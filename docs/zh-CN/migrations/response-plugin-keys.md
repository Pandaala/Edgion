# 响应插件字段迁移指南

升级前，逐份修改清单中直接位于 `EdgionPlugins.spec` 下的三个字段。保留数组条目和顺序，不要改动 `requestPlugins`、`waf`、`accessLogExtern`、嵌套配置或脚本。

| 旧字段 | 新字段 |
|---|---|
| `upstreamResponseFilterPlugins` | `responseHeaderPlugins` |
| `upstreamResponseBodyFilterPlugins` | `responseBodyPlugins` |
| `upstreamResponsePlugins` | `asyncResponsePlugins` |

**旧字段没有兼容别名。** Admin API 可能在告警后丢弃未知字段，Kubernetes 也可能在 Controller 收到对象前裁剪它们。仅凭写入成功或 `Accepted=True` 无法确认插件已经生效。

## 准备与切换

1. 替换 CRD 前，将原始清单和线上对象导出到受保护的存储中。使用文件系统或 etcd 时，也要备份相应配置源。不要把配置内容写入日志。
2. 离线转换副本。如果同一字段的新旧名称同时存在，先人工解决冲突再应用。检查是否残留旧字段。在临时副本中把三个字段名改回去，逐个对比数组长度、条目顺序和完整内容。
3. 优先使用独立环境，配套部署同一版本的 CRD、Controller、Gateway 和 CLI。避免混合版本滚动升级。原地升级时，先排空流量，暂停自动同步和其他写入，基于冻结后的数据重新导出和转换，再停止旧版本读取配置。安装配套的 CRD 和组件，应用转换后的清单。
4. 恢复流量和写入前，读取已保存的对象及 Gateway 生效配置，核对三个数组。发起未命中缓存且能访问上游的请求，按实际配置验证响应头修改、脚本效果和限速。详见[插件组合与执行顺序](../user-guide/http-route/filters/plugin-composition.md)。

## 回退

保持流量和写入暂停，停止新版本读取配置，恢复原有 CRD 和配套组件，再应用备份的原始清单。重新核对配置和响应行为后恢复服务。通过新版 CRD 读取对象时可能已无法取回旧字段。
