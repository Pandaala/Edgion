# Edgion 日志系统架构

本文档介绍 Edgion 的统一日志系统架构，包括 Access Log、SSL Log、TCP Log 和 UDP Log 的设计与实现。

## 概览

Edgion 提供了统一的日志基础设施，支持四种日志类型：
- **Access Log**：记录所有 HTTP/HTTPS/gRPC 请求（默认启用）
- **SSL Log**：记录所有 TLS 握手和证书回调事件（默认启用）
- **TCP Log**：记录所有 TCP 连接和数据传输（默认禁用）
- **UDP Log**：记录所有 UDP 会话和数据传输（默认禁用）

### 核心特性

- **统一配置**：所有日志类型使用相同的配置模式（enabled + output + rotation）
- **批处理写入**：减少系统调用，提升性能
- **日志轮转**：按时间或大小自动轮转
- **多种输出**：本地文件、Elasticsearch、Kafka 和 OTLP/gRPC
- **基于健康状态的 fallback**：可配置一个备用 sink。使用外部采集器[恢复本地访问日志](../ops-guide/observability/access-log.md#恢复降级日志文件)。
- **Metrics 集成**：记录丢弃日志数量
- **灵活控制**：每种日志可独立启用/禁用

## 架构设计

### 整体架构

```mermaid
graph TB
    subgraph Gateway[Edgion Gateway]
        HttpReq[HTTP/gRPC Request]
        TlsCallback[TLS Callback]
        TcpConn[TCP Connection]
        UdpSession[UDP Session]
    end
    
    subgraph LogSystem[Unified Logging System]
        AccessLogger[Access Logger async]
        SslLogger[SSL Logger sync]
        TcpLogger[TCP Logger async]
        UdpLogger[UDP Logger async]
        
        subgraph Infrastructure[Shared Infrastructure]
            LoggerFactory[Logger Factory]
            LocalFileWriter[LocalFileWriter]
            BatchWriter[Batch Writer Thread]
            Rotator[Log Rotator]
        end
    end
    
    subgraph Output[Output Files]
        AccessLog[edgion_access.log enabled]
        SslLog[ssl.log enabled]
        TcpLog[tcp.log disabled]
        UdpLog[udp.log disabled]
        Metrics[Prometheus Metrics]
    end
    
    HttpReq -->|async| AccessLogger
    TlsCallback -->|sync| SslLogger
    TcpConn -->|async| TcpLogger
    UdpSession -->|async| UdpLogger
    
    LoggerFactory -.->|create| AccessLogger
    LoggerFactory -.->|create| SslLogger
    LoggerFactory -.->|create| TcpLogger
    LoggerFactory -.->|create| UdpLogger
    
    AccessLogger -->|tokio channel| LocalFileWriter
    SslLogger -->|unbounded channel| LocalFileWriter
    TcpLogger -->|tokio channel| LocalFileWriter
    UdpLogger -->|tokio channel| LocalFileWriter
    
    LocalFileWriter -->|sync channel| BatchWriter
    BatchWriter -->|batch write| AccessLog
    BatchWriter -->|batch write| SslLog
    BatchWriter -->|batch write| TcpLog
    BatchWriter -->|batch write| UdpLog
    BatchWriter -->|check| Rotator
    
    LocalFileWriter -.->|dropped count| Metrics
```

### 日志类型对比

| 日志类型 | 默认状态 | API 类型 | 用途 | 典型场景 |
|---------|---------|---------|------|---------|
| **Access Log** | ✅ Enabled | Async | HTTP/gRPC 流量分析 | 请求追踪、性能分析、审计 |
| **SSL Log** | ✅ Enabled | Sync | TLS 握手诊断 | 证书问题排查、mTLS 调试 |
| **TCP Log** | ❌ Disabled | Async | TCP 连接分析 | 低级网络调试、连接问题排查 |
| **UDP Log** | ❌ Disabled | Async | UDP 会话分析 | DNS/QUIC 等 UDP 协议调试 |

**默认启用策略**：
- Access Log 和 SSL Log 默认启用，因为它们对于生产环境的可观测性至关重要
- TCP Log 和 UDP Log 默认禁用，因为它们是低级协议日志，仅在需要深度网络调试时启用

### 关键特性

#### 1. 非阻塞保证

- **Access/TCP/UDP Log**：使用 async API，不阻塞 tokio runtime
- **SSL Log**：使用 unbounded channel 桥接，保证 TLS callback 永不阻塞（TLS callback 必须是同步的）

```rust
// SSL Log - 同步 API，内部使用 unbounded channel
#[inline]
pub fn log_ssl(entry: &SslLogEntry) {
    if let Some(logger) = SSL_LOGGER.get() {
        // UnboundedSender::send() 永不阻塞
        let _ = logger.tx.send(entry.to_json());
    }
}
```

#### 2. 批处理写入

LocalFileWriter 实现批处理写入逻辑：

```rust
// 阻塞等待第一条日志
while let Ok(first_line) = rx.recv() {
    // write_log_line 仅在写成功时累加 size；写失败时记录 dropped 指标
    // 并在一段连续错误的首次记录一条 error 日志。
    write_log_line(&mut file, &first_line, &mut current_size, &mut consecutive_write_errors, log_type);

    // 批量处理剩余日志（最多 999 条，总共 1000 条）
    for _ in 0..999 {
        match rx.try_recv() {
            Ok(line) => {
                write_log_line(&mut file, &line, &mut current_size, &mut consecutive_write_errors, log_type);
            }
            Err(_) => break,
        }
    }
    
    // 一次性 flush
    file.flush();
}
```

**性能优势**：
- 减少约 1000 倍的 `write()` 系统调用
- 减少约 1000 倍的 `flush()` 系统调用
- 显著降低 I/O 压力

#### 3. 日志轮转

支持三种轮转策略：

| 策略 | 说明 | 适用场景 |
|------|------|----------|
| `Size` | 按文件大小轮转 | 高流量场景，避免单文件过大 |
| `Daily` | 每日轮转（午夜） | 按日归档，便于分析 |
| `Hourly` | 每小时轮转 | 高频归档，便于实时分析 |
| `Never` | 不轮转 | 开发测试环境 |

轮转文件命名规则：
- **时间轮转**：`edgion_access.log.2025-01-05` 或 `edgion_access.log.2025-01-05-14`
- **大小轮转**：`edgion_access.log.1`, `edgion_access.log.2`, `edgion_access.log.3`

自动清理旧文件，保留最近 N 个（可配置 `max_files`）。

#### 4. Metrics 集成

日志行在两种情况下计为丢弃，并记录到同一指标：发送队列满（下方 `send`），或后台线程写盘失败（磁盘满、权限被收回、文件被外部删除）。写盘失败还会输出一条 `tracing::error!`（对连续错误做去抖，仅记首条），并且不再累加追踪的文件 size，从而避免触发过早的 size 轮转。

```rust
async fn send(&self, data: String) -> Result<()> {
    if let Some(sender) = &self.sender {
        if sender.try_send(data).is_err() {
            // 记录丢弃指标
            global_metrics().access_log_dropped();
        }
    }
    Ok(())
}
```

可通过 Prometheus 监控 `access_log_dropped` 指标，及时发现问题。

#### 5. 日志脱敏（默认关闭）

通过 `access_log_sensitive` 配置统一控制敏感字段输出方式，三档全局开关 + 默认 `off`：

| 模式 | 行为 |
|------|------|
| `off`（默认） | 敏感字段以明文输出，与历史行为完全一致；运行时仅一次原子读，可视为零成本 |
| `replace` | 整个值替换为 `replace_with`（默认 `***`） |
| `wrap` | 在原值两端附加 `wrap_prefix` / `wrap_suffix`（默认 `<E>...</E>`），便于下游识别脱敏区段 |

**保护范围**：
- access log 字段：`direct_peer_ip` / `remote_ip` / `path` / `x_forwarded_for` / `sni` / 客户端证书 `subject`、`sans`、`cn`
- plugin log：通过 `sensitive(...)` 标注的参数；DSL `log_warn` / `log_error` 的用户参数
- ssl.log：mTLS 白名单校验失败错误中的客户端证书字段

详细配置参见 [Gateway 配置 → access_log_sensitive](../ops-guide/configuration/gateway-config.md#access_log_sensitive)。

## 模块详解

### Access Logger

**位置**：`edgion-gateway/src/observe/access_log/`

**架构**：

```rust
pub struct AccessLogger {
    senders: Vec<Box<dyn DataSender<String>>>,
}
```

- 支持多个输出目标（当前使用第一个健康的 sender）
- 插件化设计，便于扩展新的输出类型

**初始化流程**：

1. 读取配置 `AccessLogConfig`
2. 根据 `StringOutput` 类型创建相应的 `DataSender`
3. 调用 `sender.init()` 初始化（创建文件、连接数据库等）
4. 注册到全局 `AccessLogger`

### SSL Logger

**位置**：`edgion-gateway/src/observe/logs/ssl_log.rs`

**架构**：

```rust
pub struct SslLogger {
    // 使用 unbounded channel 桥接异步 LocalFileWriter
    tx: mpsc::UnboundedSender<String>,
}
```

**设计要点**：

1. **同步 API**：`log_ssl()` 是同步函数，可在 TLS callback 中安全调用
2. **异步桥接**：内部使用 tokio unbounded channel 转发到异步 `LocalFileWriter`
3. **向后兼容**：保留 `SslLogEntry` 结构体，API 不变

**初始化流程**：

```rust
// 1. 创建 LocalFileWriter
let writer = LocalFileWriter::new(ssl_cfg);

// 2. 初始化 SSL Logger（内部启动 tokio task）
init_ssl_logger(writer).await?;

// 3. 在 TLS callback 中使用
log_ssl(&entry);  // 同步调用，永不阻塞
```

### TCP Logger

**位置**：`edgion-gateway/src/observe/logs/tcp_log.rs`

**架构**：

```rust
static TCP_LOGGER: OnceLock<Arc<AccessLogger>> = OnceLock::new();

pub struct TcpLogEntry<'a> {
    pub ts: i64,
    pub listener_port: u16,
    pub direct_peer_ip: &'a str,
    pub direct_peer_port: u16,
    pub remote_ip: &'a str,
    pub upstream_addr: Option<&'a str>,
    pub duration_ms: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub status: &'static str,
    pub connection_established: bool,
    // Bounded fail-close / policy-deny reason; present only on denied connections.
    pub deny_reason: Option<&'static str>,
}
```

**使用方式**：

```rust
// 在 TCP 连接结束时记录
let log_entry = TcpLogEntry::from_context(&tcp_context);
log_tcp(&log_entry).await;
```

**记录时机**：
- 每个被接受的连接在结束时都会记录,无论成败 —— 失败连接与被 stream 插件拒绝的连接同样会记录（`connection_established` 区分是否真正连上了上游）
- 记录完整的连接生命周期信息：建立、数据传输、关闭

**日志内容**：
- 客户端信息（地址、端口）
- 上游信息（地址、端口）
- 连接时长
- 字节传输统计（发送/接收）
- 连接状态（Success, UpstreamConnectionFailed, ReadError, WriteError 等）
- 拒绝原因（`deny_reason`，仅当 stream 插件拒绝连接时出现;有界标签,无动态内容）

### UDP Logger

**位置**：`edgion-gateway/src/observe/logs/udp_log.rs`

**架构**：

```rust
static UDP_LOGGER: OnceLock<Arc<AccessLogger>> = OnceLock::new();

pub struct UdpLogEntry {
    pub ts: i64,
    pub listener_port: u16,
    pub direct_peer_ip: String,
    pub direct_peer_port: u16,
    pub upstream_addr: Option<String>,
    pub session_duration_ms: u64,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}
```

**使用方式**：

```rust
// 在 UDP session 超时清理时记录
let log_entry = UdpLogEntry::new(
    listener_port,
    direct_peer_ip,
    direct_peer_port,
    upstream_addr,
    session_start,
).with_stats(packets_sent, packets_received, bytes_sent, bytes_received);

log_udp(&log_entry).await;
```

**记录时机**：
- Session 超时（默认 60 秒无活动）时自动记录
- 记录整个 session 的统计信息

**日志内容**：
- 客户端信息（地址、端口）
- 上游信息（地址、端口）
- Session 时长
- 包传输统计（发送/接收包数）
- 字节传输统计（发送/接收字节数）

**Session 管理**：
- 每个客户端地址维护独立的 session
- 使用原子变量（`AtomicU64`）进行线程安全的统计更新
- 后台任务定期清理超时 session 并记录日志

### LocalFileWriter

**位置**：`edgion-gateway/src/link_sys/providers/local_file/`

**职责**：
- 管理日志文件的打开、写入、关闭
- 实现批处理写入
- 实现日志轮转
- 记录 metrics

**配置**：

```rust
pub struct LocalFileWriterConfig {
    pub path: String,              // 相对路径（相对于 work_dir）
    pub queue_size: Option<usize>, // 队列大小，默认 cores * 10000
    pub rotation: RotationConfig,  // 轮转配置
}

pub struct RotationConfig {
    pub strategy: RotationStrategy,      // 轮转策略
    pub max_files: usize,                // 保留文件数
    pub check_interval_secs: u64,        // 检查间隔
}
```

**关键方法**：

- `init()` - 初始化，创建目录和后台线程
- `send()` - 发送日志（非阻塞）
- `healthy()` - 检查健康状态

## 配置示例

### Access Log 配置

```yaml
access_log:
  output:
    localFile:
      path: logs/edgion_access.log
      queue_size: 100000  # 可选，默认 cores * 10000
      rotation:
        strategy: daily  # 或 hourly, never, { Size: 104857600 }
        max_files: 10
        check_interval_secs: 30
```

### SSL Log 配置

```yaml
ssl_log:
  enabled: true
  output:
    localFile:
      path: logs/ssl.log
      queue_size: 100000
      rotation:
        strategy: { Size: 104857600 }  # 100MB per file
        max_files: 10
        check_interval_secs: 30
```

### TCP Log 配置

```yaml
tcp_log:
  enabled: false  # 默认禁用，按需启用
  output:
    localFile:
      path: logs/tcp.log
      queue_size: 50000
      rotation:
        strategy: daily  # 推荐按日轮转
        max_files: 10
        check_interval_secs: 30
```

### UDP Log 配置

```yaml
udp_log:
  enabled: false  # 默认禁用，按需启用
  output:
    localFile:
      path: logs/udp.log
      queue_size: 50000
      rotation:
        strategy: daily  # 推荐按日轮转
        max_files: 10
        check_interval_secs: 30
```

### 统一配置模式

所有日志类型都遵循相同的配置结构：

```yaml
<log_type>:
  enabled: true/false  # 启用/禁用日志
  output:
    localFile:
      path: "logs/<log_type>.log"
      queue_size: <optional>
      rotation:
        strategy: "daily" | "hourly" | "never" | { Size: <bytes> }
        max_files: <number>
        check_interval_secs: <seconds>
```

**配置优先级**：
1. `enabled` 标志（false 则不初始化）
2. `output` 配置（`localFile`、`es`、`kafka` 或 `otlp`；SSL callback 日志仅支持 LocalFile）
3. `queue_size`（可选，默认 cores * 10000）
4. `rotation`（可选，默认 100MB 按大小轮转）

## 日志格式示例

所有日志都以 JSON 格式输出，每行一条记录。以下是各类日志的格式示例：

### Access Log（HTTP/gRPC）

```json
{
  "ts": 1704470400123,
  "request_info": {
    "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736",
    "method": "GET",
    "path": "/api/v1/users",
    "status": 200,
    "host": "example.com",
    "user_agent": "curl/7.88.0"
  },
  "match_info": [{
    "rsc": { "kind": "HTTPRoute", "ns": "default", "name": "user-api" },
    "rule_id": 0,
    "match_id": 0
  }],
  "backend_context": {
    "upstreams": [{
      "ip": "10.0.1.5",
      "port": 8080,
      "response_time_ms": 45
    }]
  },
  "diagnostics": [],
  "plugin_logs": [],
  "conn_est": true
}
```

### SSL Log（TLS 握手）

```json
{
  "ts": 1704470400456,
  "sni": "example.com",
  "cert": "default/example-cert",
  "mtls": false
}
```

**错误示例**：
```json
{
  "ts": 1704470400789,
  "sni": "unknown.com",
  "error": "Certificate not found for SNI: unknown.com"
}
```

### TCP Log（TCP 连接）

```json
{
  "ts": 1704470401000,
  "listener_port": 9000,
  "direct_peer_ip": "192.168.1.100",
  "direct_peer_port": 54321,
  "remote_ip": "192.168.1.100",
  "upstream_addr": "10.0.1.10:8000",
  "duration_ms": 5432,
  "bytes_sent": 1024000,
  "bytes_received": 2048000,
  "status": "Success",
  "connection_established": true
}
```

**连接失败示例**：
```json
{
  "ts": 1704470402000,
  "listener_port": 9000,
  "direct_peer_ip": "192.168.1.101",
  "direct_peer_port": 54322,
  "remote_ip": "192.168.1.101",
  "upstream_addr": null,
  "duration_ms": 10,
  "bytes_sent": 0,
  "bytes_received": 0,
  "status": "UpstreamConnectionFailed",
  "connection_established": false
}
```

### UDP Log（UDP 会话）

```json
{
  "ts": 1704470403000,
  "listener_port": 53,
  "direct_peer_ip": "192.168.1.200",
  "direct_peer_port": 12345,
  "upstream_addr": "8.8.8.8:53",
  "session_duration_ms": 60000,
  "packets_sent": 25,
  "packets_received": 25,
  "bytes_sent": 1280,
  "bytes_received": 2560
}
```

**说明**：
- `ts`：Unix 时间戳（毫秒）
- 所有字段使用 camelCase 命名
- 可选字段在为空时不会序列化（`skip_serializing_if`）
- 所有日志都是单行 JSON，便于解析和处理

## Metrics 监控

每种日志类型都有独立的 dropped 指标，同时统计队列满丢弃和后台写盘失败：

| Metric 名称 | 说明 | 触发条件 |
|------------|------|---------|
| `edgion_access_log_dropped_total` | Access 日志丢弃数 | Access 日志队列满或写盘失败 |
| `edgion_ssl_log_dropped_total` | SSL 日志丢弃数 | SSL 日志队列满或写盘失败 |
| `edgion_tcp_log_dropped_total` | TCP 日志丢弃数 | TCP 日志队列满或写盘失败 |
| `edgion_udp_log_dropped_total` | UDP 日志丢弃数 | UDP 日志队列满或写盘失败 |

**监控示例**：

```promql
# 查看最近 5 分钟各类日志的丢弃速率
rate(edgion_access_log_dropped_total[5m])
rate(edgion_ssl_log_dropped_total[5m])
rate(edgion_tcp_log_dropped_total[5m])
rate(edgion_udp_log_dropped_total[5m])

# 设置告警（任何日志丢弃都应该告警）
sum(rate(edgion_*_log_dropped_total[5m])) > 0
```

## 性能考虑

### 队列大小

默认队列大小 = `CPU 核心数 * 10000`

- **4 核**：40000 条日志
- **8 核**：80000 条日志
- **16 核**：160000 条日志

根据流量调整 `queue_size`：
- **高流量**（10K+ RPS）：增大到 200000+
- **低流量**（<1K RPS）：默认值足够
- **调试模式**：可减小到 10000

### 内存占用

估算公式：
```
内存 ≈ queue_size * avg_log_size
```

示例：
- 队列大小：100000
- 平均日志：200 字节
- 内存占用：≈ 20MB

### 批处理效果

| 场景 | 无批处理 | 批处理（1000） | 提升 |
|------|---------|---------------|------|
| RPS | 10000 | 10000 | - |
| write/s | 10000 | 10 | 1000x |
| CPU | 15% | 2% | 7.5x |

## 扩展新的输出类型

### 1. 实现 LinkSys provider 与 DataSender 适配器

```rust
use async_trait::async_trait;
use crate::link_sys::DataSender;

pub struct ExampleLogSender {
    key: String,
}

#[async_trait]
impl DataSender<String> for ExampleLogSender {
    async fn init(&mut self) -> Result<()> {
        Ok(()) // 持久连接由 LinkSysStore 管理。
    }
    
    fn healthy(&self) -> bool {
        get_example_client(&self.key).is_some_and(|client| client.healthy())
    }
    
    async fn send(&self, data: String) -> Result<()> {
        get_example_client(&self.key)
            .ok_or_else(|| anyhow!("example LinkSys client is unavailable"))?
            .send(data)
            .await
    }
    
    fn name(&self) -> &str {
        &self.key
    }
}
```

### 2. 添加配置类型

```rust
// edgion-resources/src/output.rs
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StringOutput {
    LocalFile(LocalFileWriterCfg),
    Es { link_sys_ref: LinkSysRef },
    Kafka { link_sys_ref: LinkSysRef, topic: String },
    Otlp { link_sys_ref: LinkSysRef },
    Example { link_sys_ref: LinkSysRef }, // 新增
}
```

### 3. 更新初始化逻辑

```rust
// edgion-gateway/src/observe/logs/logger_factory.rs
match &config.output {
    StringOutput::LocalFile(cfg) => { /* ... */ }
    StringOutput::Es { link_sys_ref } => { /* 现有 ES 适配器 */ }
    StringOutput::Kafka { link_sys_ref, topic } => { /* 现有 Kafka 适配器 */ }
    StringOutput::Otlp { link_sys_ref } => { /* 现有 OTLP 适配器 */ }
    StringOutput::Example { link_sys_ref } => {
        let sender = ExampleLogSender::new(link_sys_ref.clone());
        logger.register(Box::new(sender));
    }
}
```

## 故障排查

### 日志丢失

**症状**：日志文件中缺少某些请求记录

**原因**：
1. 队列满，日志被丢弃
2. 磁盘空间不足
3. 文件权限问题

**排查**：
1. 检查 metrics：`access_log_dropped` 是否增长
2. 检查磁盘空间：`df -h`
3. 检查文件权限：`ls -la logs/`
4. 增大 `queue_size` 配置

### 日志延迟

**症状**：日志写入延迟较大

**原因**：
1. 批处理导致的正常延迟（最多 1 秒）
2. 磁盘 I/O 慢
3. 队列积压

**排查**：
1. 检查磁盘 I/O：`iostat -x 1`
2. 检查队列深度（需添加 metrics）
3. 调整 `check_interval_secs` 减少轮转检查频率

### SSL 日志为空

**症状**：`ssl.log` 文件不存在或为空

**原因**：
1. `ssl_log.enabled = false`
2. 没有 TLS 流量
3. TLS 配置错误

**排查**：
1. 检查配置：`cat config/edgion-gateway.yaml | grep ssl_log`
2. 检查启动日志：`grep "SSL logger initialized" logs/*.log`
3. 使用 `curl -k https://...` 测试 TLS

## 相关文件

### 核心实现

- `edgion-gateway/src/observe/access_log/` - Access Log 实现
- `edgion-gateway/src/observe/logs/ssl_log.rs` - SSL Log 实现
- `edgion-gateway/src/link_sys/providers/local_file/` - LocalFileWriter 实现
- `edgion-gateway/src/link_sys/runtime/data_sender.rs` - DataSender trait 定义

### 配置

- `edgion-gateway/src/cli/config.rs` - Gateway 配置结构
- `edgion-resources/src/output.rs` - 日志输出配置类型
- `config/edgion-gateway.yaml` - 配置示例

### 用户文档

- `docs/zh-CN/ops-guide/observability/access-log.md` - Access Log 运维指南
- `docs/zh-CN/ops-guide/gateway/tls/edgion-tls.md` - TLS 配置指南（包含 SSL Log 说明）

## 最佳实践

### 生产环境

1. **启用日志轮转**
   ```yaml
   access_log:
     output:
       localFile:
         rotation:
           strategy: { Size: 104857600 }  # 100MB
           max_files: 30  # 保留 30 个文件（约 3GB）
   ```

2. **适当的队列大小**
   ```yaml
   access_log:
     output:
       localFile:
         queue_size: 200000  # 高流量场景
   ```

3. **监控 metrics**
   - 配置 Prometheus 抓取 `/metrics`
   - 设置告警：`access_log_dropped > 0`

4. **定期归档**
   - 使用 logrotate 或自定义脚本
   - 压缩旧日志：`gzip logs/*.log.*`
   - 上传到对象存储

### 开发环境

1. **禁用日志轮转**
   ```yaml
   access_log:
     output:
       localFile:
         rotation:
           strategy: never
   ```

2. **减小队列大小**
   ```yaml
   access_log:
     output:
       localFile:
         queue_size: 10000
   ```

3. **启用 SSL 日志**
   ```yaml
   ssl_log:
     enabled: true  # 调试 TLS 问题
   ```

## 后续可选方向

- 自定义日志格式与采样
- 日志压缩
- 远程 syslog

---

**最后更新**：2026-09-14

## OTLP 共享所有权

`OtlpLogSender` 保存已校验的 LinkSys 键和来源日志类型 `LogType`，每次发送时
查询当前的 `OtlpLinkClient`。每个键对应的后台任务只有在空批次 Export 请求
于时限内成功后，才会发布新一代客户端。常规热更新失败时，健康的旧客户端继续
提供服务。每一代客户端都有独立的 TCP 健康探针。tonic 0.14 传输层使用共享的
DNS、出站策略和 TLS 机制。

每一代客户端都拥有一个有界队列和一个运行 `export_loop` 的 Tokio 任务。
发送端以非阻塞方式预留队列空间，成功后才调用 `build_record` 创建 SDK 日志记录。
导出任务按批发送，`timeoutMs` 限制每次 SDK 导出的完整耗时，包括读取响应体和
gRPC 尾部元数据。客户端退役时，清理任务最多等待 5 秒，让导出任务处理剩余记录。
如果超时，清理任务会中止导出任务并等待其退出。

共享日志初始化会抑制 `tonic::transport`、`rustls` 和 `h2` 的日志，
因为这些依赖可能输出 endpoint 身份或对端控制的错误文本，不受 `RUST_LOG` 放宽。
应使用二进制层拥有的安全 LinkSys 健康与状态诊断。
参见[运维配置](../ops-guide/infrastructure/connectors.md#otlpgrpc-连接器)。
