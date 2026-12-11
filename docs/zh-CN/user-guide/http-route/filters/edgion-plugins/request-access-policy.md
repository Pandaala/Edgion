# 请求访问策略

`RequestAccessPolicy` 是纯七层请求插件，可以挂载到 Gateway，也可以通过 `ExtensionRef` 只挂载到某条 HTTPRoute。

## 策略模型

配置包含多个命名 profile，并通过 `defaultProfile` 指定默认项。可选的 `activeProfileRef` 引用 Selector 类型的 `EdgionConfigData`；Selector 不可用属于硬失败，请求会被拒绝。

每个 profile 包含 `requiredRuleGroups`，所有 group 都必须通过（AND）。每个 group 内的 `anyOfRules` 只需有一条完整规则通过（OR），而且同一 group 可以混合三种规则：

- `directPeerIp`：先匹配当前 TCP 连接的直接上一跳，再检查补充 `conditions` 集合。
- `remoteIp`：先匹配 RealIp 解析出的客户端地址，再检查补充 `conditions` 集合。
- `url`：先匹配 path，再匹配精确 host 和补充 `conditions` 集合。

IP 规则只接受 `ipRefs`，IP/CIDR 写在 IpList 的 `items[].cidrs`。Gateway 统一编译每份 IpList，并从同一次调度的快照借用 matcher。主 IP 规则只做正向成员匹配，主规则的 `negate` 字段即使是 `false` 或 `null` 也会拒绝；补充的共享 IP Condition 仍可设置否定。`configRefs` 引用强类型 `RequestAccessUrlAllowList`。不可用的可选 IP 列表会被逐项跳过。坏 CIDR 由 IpList 自己报告，导入 URL 引用的问题仍会产生插件的 `PartiallyInvalid` 告警。IpList 内容更新直接影响保留的运行时；授权、URL 导入和凭据更新仍通过 requeue 处理。如果所有可选 RAP IP 引用都不可用，其成功并集为空：主成员匹配为假，带否定的补充 IP Condition 为真，但补充条件仍受正向主规则约束。

可选的补充 `conditions` 字段使用与插件 `run` / `skip` 相同的有界 ConditionSet：
顶层可以是 `allOf`，也可以是由直接 Condition 和一层 `allOf` 分组组成的 `anyOf`。
主 IP/URL matcher 与整个补充集合按 AND 组合；省略 `conditions` 表示没有补充门控。
语法与共享 Condition 变体详见 [插件条件](./conditions.md)。Secret/HMAC 在 Controller 解析，
管理配置输出中的敏感值会被脱敏。`hmacAuth.validateRequestBody` 在此处和
RequestRestriction 中合法，条目级条件会拒绝它。

`RequestAccessUrlAllowList` ConfigData 的每个 item 也有自己可选的 `conditions` 集合。
Controller 会把整个表达式复制到对应 URL 候选，并只为该候选求值。仅包含
`configRefs` 的 URL 规则不能再配置一层外部补充集合，因为每个被引用候选各自拥有条件。

### HMAC 条件

`hmacAuth` 条件复用独立 `HmacAuth` 插件的凭据加载和签名校验，但只负责匹配。它支持 `secretGroups`、`algorithms`、`clockSkew`、`enforceHeaders`、`validateRequestBody`、`minSecretLength`、`secretField` 和 `usernameField`。`anonymous`、`realm`、`authFailureDelayMs`、`hideCredentials`、`upstreamHeaderFields` 等独立插件行为字段会被拒绝。

```yaml
conditions:
  allOf:
    - type: hmacAuth
      secretGroups:
        - name: vendors
          secretRefs:
            - name: vendor-hmac-credentials
      algorithms: [hmac-sha256]
      enforceHeaders: [date, "@request-target"]
      validateRequestBody: true
```

签名缺失或无效、凭据未知、请求体摘要不匹配时，该条件判定为不匹配，同一 `anyOfRules` group 中的其他规则仍可继续授权。请求体捕获或存储失败可能导致没有可继续转发的请求体，因此会通过网关统一的 body 错误响应终止整个策略，不会回退到同组其他规则。策略条件不会注入凭据 metadata header。

补充集合也能表达候选分支，而不改变 profile/group 策略结构：

```yaml
conditions:
  anyOf:
    - type: mtlsMatch
      field: san
      sanType: URI
      values: ["spiffe://vendors/trusted"]
    - name: signed-fallback
      allOf:
        - type: secretMatch
          key: { type: header, name: X-Origin-Token }
          secretRef: { name: vendor-token }
          secretKey: token
        - type: keyExist
          key: { type: header, name: X-Request-Id }
```

## 示例

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: dev-access
  namespace: edgion-system
spec:
  requestPlugins:
    - type: RequestAccessPolicy
      config:
        defaultProfile: lockdown
        status: 403
        profiles:
          lockdown:
            requiredRuleGroups:
              - name: trusted-previous-hop
                anyOfRules:
                  - name: internal-peer
                    type: directPeerIp
                    config:
                      ipRefs: [{ name: internal-networks }]
                  - name: authenticated-cdn
                    type: directPeerIp
                    config:
                      ipRefs: [{ name: cloudflare-networks }]
                      conditions:
                        allOf:
                          - type: secretMatch
                            key: { type: header, name: X-Origin-Token }
                            secretRef: { name: cloudflare-origin-token }
                            secretKey: token
              - name: allowed-client
                anyOfRules:
                  - name: internal-client
                    type: remoteIp
                    config:
                      ipRefs: [{ name: internal-networks }]
                  - name: vendor-callback
                    type: url
                    config:
                      hosts: [callbacks.example.com]
                      paths:
                        - type: PathPrefix
                          value: /callbacks/:vendor
                      conditions:
                        allOf:
                          - type: remoteIpMatch
                            ipRefs: [{ name: vendor-networks }]
```

`Exact` 和 `PathPrefix` 支持路由风格的 `:参数` 路径段，并统一编译到 profile 级 radix tree。`hosts` 按请求 authority 中的主机名精确匹配，支持 HTTP/2 `:authority`。匹配时去掉端口和末尾 DNS 点，忽略大小写。通配主机名会被拒绝。

插件固定 fail-close。每个 required group 都必须找到一条成功的完整规则；配置错误或 profile 选择失败都会拒绝请求。
