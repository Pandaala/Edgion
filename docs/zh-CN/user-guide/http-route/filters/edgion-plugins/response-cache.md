# ResponseCache 响应缓存

业务通过具体 HTTPRoute 规则的 `filters[].extensionRef` 引用包含
`ResponseCache` 的 EdgionPlugins。只有匹配并执行了该规则的请求才会启用缓存。
全局插件、Gateway 插件和进程的内存配置都不能代替业务开启缓存。

### 让不同客户端共享公开目录

下面是 EdgionPlugins 的 `spec` 示例。将它挂到公开目录的 GET 规则上。
业务需要保证：同一目标和同一组声明的请求头值，对所有匿名客户端都会
返回相同内容。按客户端 IP 定价、按隐藏会话或实验组返回不同内容的接口
不适合这样配置。

```yaml
requestPlugins:
  - type: ResponseCache
    config:
      sharePublicGet: true
      maxTtl: 60s
      vary:
        - type: header
          name: Accept-Language
```

`vary` 最多接受 16 个明确的非敏感请求头名称，配置中填写 `*` 会被拒绝。
源站必须返回一个有效的 `Date` 字段和一个 `Cache-Control` 字段。后者需要包含
`public`，并至少声明 `max-age` 或 `s-maxage` 之一，每项指令只出现一次。
带其他指令或 `Expires` 字段的响应会绕过缓存。

例如，当源站返回 `Cache-Control: public, max-age=10, s-maxage=30` 和
`Vary: Accept-Language` 时，来自不同 IP 的匿名英文请求可以复用同一份
目录。法语请求、不同查询串或其他规则分别处理。共享缓存优先使用
`s-maxage`，同时受源站当前响应年龄和路由 `maxTtl` 限制。未声明的
`Vary`、`Vary: *`、`private`、`no-store`、带 `Set-Cookie` 的响应
都不会写入公开缓存。

每个请求仍执行自己的访问控制与配额检查。带凭据的请求、包含认证或 DSL 插件的请求链
均绕过公开 GET 共享。TLS 连接启用客户端证书验证时，即使证书可选，也会绕过共享。`sharePublicGet` 默认
关闭，此时 GET 保留按客户端地址和有效请求头区分的行为。GraphQL POST
沿用独立的 `graphqlQueries` 配置。

### 每个 Gateway 进程的缓存容量

首次访问或条目过期时，同一进程中符合缓存条件的同键请求可以等待一次回源完成。
每次填充最多允许 32 个请求等待，每个请求只等一次，最长 250 毫秒，同时受自身请求截止时间限制。
填充成功后，等待者按已有缓存命中流程读取响应。如果响应无法缓存、等待超时或协调容量已满，
仍有剩余时间的请求可以独立回源。

在 Gateway 本地配置中设置字节数，重启后生效。例如，内存限制为 10 GiB 的 Pod
可以给缓存分配 2 GiB 的上限：

```yaml
response_cache:
  total_bytes: 2147483648
```

默认 128 MiB，最小 16 MiB。每个副本按需分配，同一进程内主动启用缓存的路由共用
这份额度。能缓存多少条取决于对象大小。单个响应最多保留 1 MiB 正文和 16 KiB
元数据，索引、正在写入以及仍被读者持有的内存也占用额度。空间紧张时，每次写入最多
检查 32 个最近最少使用的条目。如果淘汰它们也腾不出足够空间，就跳过本次写入。
因此，当小对象占满缓存时，一个较大的响应可能持续回源。客户端仍正常接收响应。
使用旧版预发布配置时，请删除条目数、分片和单项缓冲限制等旧字段，只保留 `total_bytes`。

Gateway 重新同步或重新入队时，如果流量配置相同（例如只更新监听器的挂载路由数量、
运维注解或证书 Secret 的版本号），
进程会继续使用已有响应，原过期时间仍然有效，正在写入的响应也可以正常完成。
数据面观察到 Gateway 新增、删除或 UID 变化，更换回源客户端证书，以及发布路由或插件配置，
都会让进程里的旧条目失效，并阻止旧请求写入缓存。

完整 HTTPRoute 挂载示例和物理配额见[英文配置指南](../../../../../en/user-guide/http-route/filters/edgion-plugins/response-cache.md)。
