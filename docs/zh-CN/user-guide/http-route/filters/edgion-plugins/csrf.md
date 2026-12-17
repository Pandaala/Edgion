# CSRF 插件

> **🔌 Edgion 扩展**
> 
> CSRF 是 `EdgionPlugins` CRD 提供的安全防护插件，不属于标准 Gateway API。

## 什么是 CSRF？

CSRF (Cross-Site Request Forgery，跨站请求伪造) 是一种攻击方式，攻击者诱导用户在已登录的网站上执行非预期的操作。

**攻击示例**：
1. 用户登录了银行网站 `bank.com`
2. 用户访问恶意网站 `evil.com`
3. `evil.com` 发送请求到 `bank.com/transfer?to=attacker&amount=1000`
4. 由于用户已登录，银行执行了转账操作

**CSRF 插件的保护机制**：
- 插件签发带签名的随机令牌，令牌不绑定登录会话。
- GET、HEAD 和 OPTIONS 会复用有效的令牌 Cookie。仅在 Cookie 缺失、过期、损坏或签名不再有效时签发新令牌。
- POST、PUT、DELETE 等请求必须在请求头和 Cookie 中提供相同的有效令牌。

复用不会延长有效期，因此后台 GET 不会覆盖其他标签页已读入请求头的有效令牌。首次访问时，先等待一次 GET 完成再并发请求。令牌过期或密钥轮换后，先访问只读 GET 端点，再从 Cookie 读取新值。

插件不检查 `Origin` 或 `Sec-Fetch-Site`。请限制可携带凭据的跨域来源，避免不受信任的子域写入同名 Cookie。

## 快速开始

### 最简单的配置

首先，创建存储签名密钥的 Kubernetes Secret：

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: csrf-signing-key
  namespace: default
type: Opaque
data:
  # base64 编码的签名密钥
  # 生成命令：openssl rand -base64 32 | tr -d '\n' | base64
  key: <base64-encoded-signing-key>
```

然后在插件配置中引用：

```yaml
filters:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: default
```

### 工作流程

1. **客户端首次访问（GET）**：
   ```bash
   curl https://api.example.com/api/data
   # 响应包含: Set-Cookie: apisix-csrf-token=<token>
   ```

2. **客户端提交表单（POST）**：
   ```bash
   curl -X POST https://api.example.com/api/submit \
     -H "apisix-csrf-token: <token>" \
     -H "Cookie: apisix-csrf-token=<token>" \
     -d "data=value"
   # 请求成功
   ```

---

## 配置参数

| 参数 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `secretRef` | Object | 无 | **必填**。引用一个 Kubernetes Secret，其 `key` 数据条目存储 CSRF 签名密钥。 |
| `expires` | Integer | `7200` (2小时) | Token 过期时间（秒），必须大于零。建议与会话过期时间一致。 |
| `name` | String | `"apisix-csrf-token"` | 同时用于 cookie 和请求 header 的 Token 名称。必须是 1–256 字节的有效 HTTP token，且任何大小写形式都不能为 `cookie`。 |
| `cookieSecure` | Boolean | `true` | 仅在签发时生效。变更此设置不会更新已有 Cookie 的属性。如需立即让旧令牌失效，请同时轮换签名密钥。是否为 token cookie 设置 `Secure` 属性。客户端通过 HTTPS 访问 Edgion 时保持 `true`。对于 HTTP-only 部署模型（上游 LB/sidecar 终结 TLS、mesh 内部纯 HTTP、本地开发）设为 `false`——否则浏览器会丢弃 HTTP 上收到的 `Secure` cookie，导致每个修改型请求都因 `no csrf cookie` 失败 |

---

## 可选的请求来源校验

省略 `originPolicy` 时只校验令牌。配置 `originPolicy: {}` 即启用严格同源校验。前后端分离时，可在请求插件中显式允许前端的完整来源。

```yaml
requestPlugins:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
      originPolicy:
        allowedOrigins:
          - https://app.example.com
        allowMissingOrigin: false
```

- `allowedOrigins` 默认为空列表。仅接受 HTTP(S) 来源，可指定端口。不能包含路径、结尾斜杠、用户信息、通配符或正则表达式。校验时比较协议、主机名和有效端口，主机名忽略大小写。HTTPS 默认端口为 443，HTTP 为 80。
- 对 GET、HEAD 和 OPTIONS 以外的方法，网关先检查入口请求的 `Origin`，仅当它缺失时才从绝对地址 `Referer` 提取来源。若 Origin 为 `null`、所用字段格式非法或重复、`Sec-Fetch-Site` 与来源矛盾或来源未获授权，网关会在令牌校验前返回 **403**。
- 两个来源头都缺失时，`Sec-Fetch-Site: same-origin` 可作为同源证据。`same-site` 和 `cross-site` 必须提供明确获准的跨源来源。兄弟子域名也属于跨源。若该字段缺失或值为 `none`，只有设置 `allowMissingOrigin: true` 才能继续，默认值为 `false`。
- 来源通过校验后，仍需提供匹配且签名有效的令牌头和 Cookie。令牌校验失败返回 **401**。启用策略时不能把 Origin、Referer 或 Sec-Fetch-Site 用作令牌名。

启用前请核对跨源前端和非浏览器客户端。仅在确实缺少来源信息的客户端路由上允许缺失。删除配置块并热更新后恢复仅校验令牌的行为。来源白名单不会改变 CORS、令牌获取方式或浏览器的 Cookie 规则，CSRF Cookie 仍使用 `SameSite=Lax`。

在前置代理终止 TLS 时，使用 `EdgionGatewayConfig.spec.forwardedHeaders.trustedIpRefs` 授权直连代理，并让代理覆盖 X-Forwarded-Proto、X-Forwarded-Host 和 X-Forwarded-Port 三个字段。否则网关使用入口协议、主机和显式端口或监听端口。后续插件改写请求头不会改变已保存的来源和目标。方法和令牌仍按 CSRF 插件执行时的值校验。

## 常见配置场景

### 1. 基础配置（推荐）

```yaml
filters:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: production
      expires: 7200  # 2 hours
```

### 2. 自定义 Token 名称

```yaml
filters:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: production
      name: "x-csrf-token"  # 自定义名称
      expires: 3600  # 1 hour
```

### 3. 长期有效 Token

```yaml
filters:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: production
      expires: 86400  # 24 hours
```

⚠️ **注意**：expires 时间越长，token 被盗用的风险越高。

---

## 客户端集成

### HTML 表单

```html
<!DOCTYPE html>
<html>
<head>
  <title>Submit Form</title>
</head>
<body>
  <form id="myForm" action="https://api.example.com/api/submit" method="POST">
    <input type="text" name="username" />
    <button type="submit">Submit</button>
  </form>

  <script>
    // 从 cookie 中读取 token
    function getCookie(name) {
      const value = `; ${document.cookie}`;
      const parts = value.split(`; ${name}=`);
      if (parts.length === 2) return parts.pop().split(';').shift();
    }

    // 提交表单时添加 CSRF token 头
    document.getElementById('myForm').addEventListener('submit', function(e) {
      e.preventDefault();
      
      const token = getCookie('apisix-csrf-token');
      const formData = new FormData(this);
      
      fetch(this.action, {
        method: 'POST',
        headers: {
          'apisix-csrf-token': token  // 添加 token 到 header
        },
        body: formData,
        credentials: 'include'  // 发送 cookie
      }).then(response => {
        console.log('Success:', response);
      });
    });
  </script>
</body>
</html>
```

### JavaScript (Fetch API)

```javascript
// 1. 首次加载页面，获取 CSRF token
async function initCsrfToken() {
  await fetch('https://api.example.com/api/init', {
    credentials: 'include'  // 允许 cookie
  });
  // 服务器会在响应中设置 csrf token cookie
}

// 2. 从 cookie 读取 token
function getCsrfToken() {
  const value = `; ${document.cookie}`;
  const parts = value.split('; apisix-csrf-token=');
  if (parts.length === 2) {
    return parts.pop().split(';').shift();
  }
  return null;
}

// 3. 发送 POST 请求
async function submitData(data) {
  const token = getCsrfToken();
  
  const response = await fetch('https://api.example.com/api/submit', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      'apisix-csrf-token': token  // 添加 token
    },
    body: JSON.stringify(data),
    credentials: 'include'  // 发送 cookie
  });
  
  return response.json();
}

// 使用示例
(async () => {
  await initCsrfToken();
  await submitData({ username: 'admin' });
})();
```

### React 示例

```javascript
import React, { useState, useEffect } from 'react';
import axios from 'axios';

// 配置 axios 自动发送 cookie
axios.defaults.withCredentials = true;

function App() {
  const [csrfToken, setCsrfToken] = useState('');

  useEffect(() => {
    // 获取 CSRF token
    axios.get('https://api.example.com/api/init').then(() => {
      const token = getCsrfToken();
      setCsrfToken(token);
      
      // 设置 axios 默认 header
      axios.defaults.headers.common['apisix-csrf-token'] = token;
    });
  }, []);

  const handleSubmit = async (e) => {
    e.preventDefault();
    
    // axios 会自动带上 cookie 和 header
    const response = await axios.post('/api/submit', {
      username: 'admin'
    });
    
    console.log('Success:', response.data);
  };

  return (
    <form onSubmit={handleSubmit}>
      <input type="text" name="username" />
      <button type="submit">Submit</button>
    </form>
  );
}

function getCsrfToken() {
  const value = `; ${document.cookie}`;
  const parts = value.split('; apisix-csrf-token=');
  return parts.length === 2 ? parts.pop().split(';').shift() : null;
}

export default App;
```

### Vue.js 示例

```javascript
import axios from 'axios';

// 全局配置
axios.defaults.withCredentials = true;

// 请求拦截器：自动添加 CSRF token
axios.interceptors.request.use(config => {
  const token = getCsrfToken();
  if (token) {
    config.headers['apisix-csrf-token'] = token;
  }
  return config;
});

function getCsrfToken() {
  const value = `; ${document.cookie}`;
  const parts = value.split('; apisix-csrf-token=');
  return parts.length === 2 ? parts.pop().split(';').shift() : null;
}

// 组件中使用
export default {
  methods: {
    async submitForm() {
      await axios.post('/api/submit', {
        username: this.username
      });
    }
  }
}
```

---

## 安全最佳实践

### ✅ 推荐做法

1. **将签名密钥存储在 Kubernetes Secret 中**
   ```bash
   # 生成强随机密钥并创建 Secret
   kubectl create secret generic csrf-signing-key \
     --from-literal=key="$(openssl rand -base64 32)" \
     -n production
   ```

2. **通过 Secret 轮换签名密钥**
   - 每 30-90 天更新一次 Secret 的 `key` 数据条目
   - 更新后的配置到达 Gateway 后，旧 CSRF token 会失效；客户端必须重新获取 token
   - 如果 Secret 被删除或无法解析，插件会保持失败关闭，直到密钥重新可用
   - 使用 `kubectl create secret generic ... --dry-run=client -o yaml | kubectl apply -f -` 进行原地轮换

3. **用 RBAC 限制 Secret 访问权限**
   - 仅向需要访问的服务账号授予对签名密钥 Secret 的读权限
   - 通过 Kubernetes 审计日志审计 Secret 访问记录

4. **与会话管理配合**
   ```yaml
   expires: 7200  # 与会话过期时间一致
   ```

5. **使用 HTTPS**
   - CSRF token 通过 cookie 传输，必须使用 HTTPS
   - Cookie 设置了 `SameSite=Lax` 提供额外保护

### ❌ 避免做法

1. **不要在 Secret 中存储弱密钥内容**
   ```bash
   # ❌ 危险——密钥值过短或可预测
   kubectl create secret generic csrf-signing-key --from-literal=key="123456"
   ```

2. **不要暴露签名密钥**
   - 签名密钥存储在 Kubernetes Secret 中，只在服务端使用
   - 客户端只需要知道 CSRF token 值，不需要知道签名密钥

3. **不要禁用 CSRF 保护**
   ```yaml
   # ❌ 不要为了方便而移除 CSRF 插件
   ```

---

## 请求方法处理

| 方法 | CSRF 检查 | 行为 |
|------|-----------|------|
| `GET` | ❌ 跳过 | 缺少有效令牌时签发 Cookie |
| `HEAD` | ❌ 跳过 | 缺少有效令牌时签发 Cookie |
| `OPTIONS` | ❌ 跳过 | 缺少有效令牌时签发 Cookie |
| `POST` | ✅ 验证 | 必须提供有效 token |
| `PUT` | ✅ 验证 | 必须提供有效 token |
| `DELETE` | ✅ 验证 | 必须提供有效 token |
| `PATCH` | ✅ 验证 | 必须提供有效 token |

**CSRF 在插件执行时读取当前方法及 token 来源。** GET/HEAD/OPTIONS 必须对应真正的
只读操作；幂等不等于安全，POST 传输也可能承载只读查询。

### 方法改写与插件顺序

ProxyRewrite 或 DSL 改写方法后，CSRF 不会自动重新检查请求。
`GET -> Csrf -> 改写 POST -> 认证写操作` 不在保护保证内：CSRF 跳过 GET，
后续 POST 若携带认证 Cookie，就可能在未验证 token 的情况下执行写操作。

对于写操作，应先改写，再执行 CSRF，保留客户端真实的 token 请求头与 Cookie，
并确保后续插件不会引入未经保护的写操作。先创建前文的签名密钥 Secret，
再通过 HTTPRoute 的 ExtensionRef 引用以下资源：

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: protected-write
  namespace: default
spec:
  requestPlugins:
    - type: ProxyRewrite
      config:
        method: POST
        uri: /internal/action
    - type: Csrf
      config:
        secretRef:
          name: csrf-signing-key
```

GET 在此检查前变成 POST：缺少 token 返回 401；请求头和 Cookie 中的 token 匹配、
签名有效且未过期时允许继续。客户端应先从另一个真正只读的 GET 入口获取 token；
该入口使用相同签名密钥和 token 名称。不要在插件链中把 Cookie 复制为 token 请求头，
这会破坏双重提交校验。

普通请求插件依次执行：GatewayClass 全局插件（`globalPluginsRef`）、
Gateway 注解（`edgion.io/edgion-plugins`）、Route filters、选中的 BackendRef filters；
每条链内部按声明顺序执行。仅调整 Route 内顺序，无法让较早的 Global CSRF 覆盖
后续 Route 或 BackendRef 改写。应在相关改写后执行 CSRF，必要时放在 BackendRef 链内。
还需核对条件执行、token 来源变化及所有可选后端。这是操作员配置契约，
系统不会自动验证或拒绝所有危险组合。

对于 `POST -> 改写 GET -> Csrf`，CSRF 跳过校验；只有最终操作真正只读时才符合契约。
对于 `POST -> Csrf -> 改写 GET`，即使最终操作只读，CSRF 仍要求有效 token。
两种顺序都不能证明 GET 端点不会修改数据。

RestToGraphql 独立拒绝入口 GET mutation，包括前面的插件已将当前方法从 GET
改成 POST 的情况。入口 GET query 可以转成 POST GraphQL 传输并保持只读。
这属于该适配器的准入规则，不是通用 CSRF 最终方法检查；应核对实际操作和完整链路。

---

## 错误响应

### 错误 1：请求头中没有 token

```json
HTTP/1.1 401 Unauthorized
Content-Type: application/json

{
  "error_msg": "no csrf token in headers"
}
```

**原因**：POST 请求未包含 CSRF token header

**解决方案**：
```javascript
fetch('/api/submit', {
  method: 'POST',
  headers: {
    'apisix-csrf-token': token  // 添加此行
  }
});
```

### 错误 2：Cookie 中没有 token

```json
HTTP/1.1 401 Unauthorized

{
  "error_msg": "no csrf cookie"
}
```

**原因**：
- 首次访问未通过 GET 请求获取 token
- Cookie 被清除或过期

**解决方案**：先访问一个 GET 端点获取 token

### 错误 3：Token 不匹配

```json
HTTP/1.1 401 Unauthorized

{
  "error_msg": "csrf token mismatch"
}
```

**原因**：Header 中的 token 与 Cookie 中的不一致

**解决方案**：确保从 cookie 读取的 token 值用于 header

### 错误 4：Token 签名验证失败

```json
HTTP/1.1 401 Unauthorized

{
  "error_msg": "Failed to verify the csrf token signature"
}
```

**原因**：
- Token 被篡改
- Token 已过期
- 服务端密钥已更换

**解决方案**：重新获取新的 token

---

## 故障排除

### 问题 1：本地开发跨域问题

**症状**：Cookie 无法设置，提示 SameSite 错误

**原因**：
- 前端 `http://localhost:3000`
- 后端 `http://localhost:8080`
- 不同端口被视为跨域

**解决方案**：
```yaml
# 配置 CORS 允许 credentials
filters:
  - type: Cors
    config:
      allowOrigins: "http://localhost:3000"
      allowCredentials: true  # 允许 cookie
  
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: default
```

### 问题 2：移动应用集成

**症状**：移动应用无法使用 cookie

**解决方案**：
- 方案 1：使用 WebView（支持 cookie）
- 方案 2：改用 JWT 认证（更适合移动端）

### 问题 3：Token 频繁过期

**原因**：expires 设置过短

**解决方案**：
```yaml
filters:
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
        namespace: default
      expires: 14400  # 延长到 4 小时
```

---

## 与其他插件配合

### 1. 与 CORS 配合

```yaml
filters:
  # 先处理 CORS
  - type: Cors
    config:
      allowOrigins: "https://app.example.com"
      allowCredentials: true  # 必须启用
      allowHeaders: "Content-Type,apisix-csrf-token"  # 允许 CSRF header
  
  # 再进行 CSRF 验证
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
```

**重要**：
- `allowCredentials: true` 是必需的（cookie 需要）
- `allowHeaders` 必须包含 CSRF token 名称

### 2. 与 Basic Auth 配合

```yaml
filters:
  # 先进行认证
  - type: BasicAuth
    config:
      secretRefs:
        - name: api-user
  
  # 再进行 CSRF 验证
  - type: Csrf
    config:
      secretRef:
        name: csrf-signing-key
```

---

## 完整示例

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: web-api
  namespace: default
spec:
  parentRefs:
    - name: my-gateway
  hostnames:
    - "api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: security-edgion_plugins
      backendRefs:
        - name: backend-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: security-edgion_plugins
  namespace: default
spec:
  requestPlugins:
    - type: Cors
      config:
        allowOrigins: "https://app.example.com"
        allowMethods: "GET,POST,PUT,DELETE"
        allowHeaders: "Content-Type,Authorization,apisix-csrf-token"
        allowCredentials: true
        maxAge: 86400
    - type: Csrf
      config:
        secretRef:
          name: csrf-signing-key
          namespace: default
        expires: 7200
        name: "apisix-csrf-token"
```

**测试**：
```bash
# 1. 获取 CSRF token (GET 请求)
curl -c cookies.txt https://api.example.com/api/users

# 2. 使用 token 提交数据 (POST 请求)
TOKEN=$(grep apisix-csrf-token cookies.txt | awk '{print $7}')
curl -X POST https://api.example.com/api/submit \
  -b cookies.txt \
  -H "apisix-csrf-token: $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"data":"value"}'
```

---

## 相关链接

- [Cors](./cors.md) — 跨域资源共享
- [BasicAuth](./basic-auth.md) — 基本认证
