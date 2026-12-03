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
沿用独立的 `graphqlQueries` 配置。当前每个 Gateway 进程最多保留 64 个
条目，由该进程所有已启用的规则共享。

完整 HTTPRoute 挂载示例和物理配额见[英文配置指南](../../../../../en/user-guide/http-route/filters/edgion-plugins/response-cache.md)。
