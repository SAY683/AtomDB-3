# AtomDB 架构与 API 参考

本文概述当前源码的执行结构与 HTTP 行为。它不表示所有接口都经过集成测试；仓库尚无 PostgreSQL 集成测试套件。

## 架构

### Cargo 工作区

| crate | 职责 |
| --- | --- |
| 根 package `V3` | 二进制入口和启动流程 |
| `Error` | 共享错误类型 |
| `Static` | `FutureEx`、`Alexia`、`Aggregation`、`Overmaster` 等任务/并发抽象 |
| `View` | 终端提示、表格和进度 UI |
| `Install` | 配置、PostgreSQL、cacache、Redis、Actix Web 和嵌入面板 |

### 启动流

`src/main.rs` 调用 `Burden::run(Burden::aggregation())`；`src/build.rs` 启动初始化、Web 服务和 Redis 同步任务。初始化执行日志设置和 PostgreSQL schema 存在性检查。两个依赖初始化的任务使用 `Overmaster::Subject` 条件变量等待就绪标志。交互菜单提供目录摄取、打开面板、Redis 同步和退出；`ATOMDB_HEADLESS=true` 跳过菜单。

schema 自检只识别所需表是否存在，不会迁移已存在的旧结构。无头启动不会自动接受建表提示。

### 数据路径

```text
上传文件 / 目录摄取
    ├── 文件字节 ──> cacache（当前工作目录下 Data/）
    └── 节点、名称、父目录、hash、size ──> PostgreSQL
                                       └── 可选 Redis 元数据导出
```

PostgreSQL 表：

| 表 | 用途 |
| --- | --- |
| `database` | 旧版摄取及 V1 文件记录 |
| `service` | 与 `database` 记录关联的服务元数据 |
| `file_node` | V2 虚拟文件节点和父目录关系 |
| `file_symlink` | V2 文件节点到目标节点的链接关系 |
| `api_keys` | 未接入路由的遗留表结构；不用于当前登录或 API 令牌校验 |

### Web 层

Actix Web 在 `src/Install/src/web.rs` 注册路由，面板 HTML 从 `src/Install/src/dashboard.html` 编译进二进制。修改面板后必须重新构建、部署二进制。HTTP 服务不实现 TLS；缺省配置使用回环地址。应用还会按 `database.port` 元数据绑定额外地址；重复地址会去重，配置或数据中的地址不应被视为可信输入。

## HTTP API

除健康检查外，V1/V2 数据 API 均要求 `X-API-Key`；登录由管理员口令验证后签发随机令牌。读令牌可读取，写令牌可读取并变更。令牌默认有效期 8 小时，登出会撤销该会话的读写令牌；服务重启后，进程内令牌全部失效。管理员口令未配置或为空时，登录和受保护的数据 API 拒绝访问。管理面板页面本身可公开访问，但未登录时不会加载数据或启用写入操作。

### 登录与健康

| 方法 | 路径 | 鉴权 | 说明 |
| --- | --- | --- | --- |
| POST | `/api/v2/auth/login` | 无 | Body `{"password":"..."}`；验证成功返回随机读写令牌，有效期 8 小时。 |
| POST | `/api/v2/auth/logout` | X-API-Key | 撤销该访问令牌对应会话的读写令牌。 |
| GET | `/health` | 无 | 基本服务状态；它不是完整数据库探测。 |

匿名 token 读取端点已移除。面板在用户显式登录后将写令牌保存在当前页面内存中；刷新页面或登出会清除令牌，并由登出端点撤销会话。

### V2 虚拟文件系统

以下路径都以 `/api/v2` 为前缀。读令牌只可读取，写令牌可读取并变更。

| 方法 | 路径 | 权限 | 用途 |
| --- | --- | --- | --- |
| GET | `/files` | read | 列出根目录节点 |
| GET | `/files/{uuid}` | read | 查询目录子项或节点信息 |
| POST | `/files/upload?name=...&parent=...` | write | 上传原始请求体；名称以 `/` 结尾时创建目录；允许零字节文件 |
| GET | `/files/{uuid}/download` | read | 下载文件；解析 VFS 链接目标 |
| PUT | `/files/{uuid}` | write | 重命名，或通过 `parent_uuid` 更新父目录 |
| PUT | `/files/{uuid}/content` | write | 覆盖文件内容 |
| POST | `/files/{uuid}/move` | write | 移动节点，`parent_uuid` 为空字符串表示根目录；可选 `name` |
| POST | `/files/{uuid}/copy` | write | 复制文件；目录复制明确返回未实现 |
| DELETE | `/files/{uuid}` | write | 删除节点及后代并尝试清理 cacache 项 |
| POST | `/files/batch/move` | write | Body `{"uuids":[...],"target_parent":""}` |
| POST | `/files/batch/copy` | write | 批量复制文件；目录项返回未实现 |
| POST | `/files/batch/delete` | write | 批量递归删除节点 |
| POST | `/files/symlink` | write | 创建文件节点链接；Body 包含 `name`、`target_uuid`、可选 `parent_uuid` |

父目录必须存在且为目录。目录不能移动到自身或自己的后代；节点名不得为空、为 `.`/`..` 或包含路径分隔符和控制字符。复制操作按文件实现，不递归复制目录。

### V1 旧版数据库元数据接口

V1 接口操作 `database`/`service` 记录，而不是 V2 VFS 节点；目前面板不调用这些接口。所有端点现在仍需对应的 V2 `X-API-Key`：

| 方法 | 路径 | 权限 | 用途 |
| --- | --- | --- | --- |
| GET | `/api/v1/databases` | read | 列表 |
| GET | `/api/v1/databases/{uuid}` | read | 详情 |
| POST | `/api/v1/databases` | write | 创建元数据记录 |
| PUT | `/api/v1/databases/{uuid}` | write | 更新记录 |
| DELETE | `/api/v1/databases/{uuid}` | write | 删除记录 |
| POST | `/api/v1/upload?name=...` | write | 向旧版存储路径上传 |
| DELETE | `/api/v1/files/{uuid}` | write | 删除旧版文件记录 |
| GET | `/dl/{filename}` | read | 按名称下载旧版文件 |
| GET | `/dl/by-uuid/{uuid}` | read | 按 UUID 下载旧版文件 |

## 安全边界

- 不存在可供生产使用的内建管理员密码；设置强且唯一的 `ATOMDB_ADMIN_PASSWORD`。
- 不要在公网直接暴露 HTTP 监听器。若需要远程管理，使用经认证的 VPN/内网、TLS 反向代理和网络访问控制。
- 登录口令和签发令牌均应仅通过回环连接或受信任的 HTTPS 通道传输。
- 全开放 CORS 已移除；不要为了绕过浏览器限制再添加任意来源策略。
- V1 与 V2 的数据端点均鉴权；`/health` 只公开少量状态信息。
- `api_keys` 表是未接入 API 的遗留结构；当前不存在创建、列出或撤销独立 API key 的管理路由。
- 缓存和 PostgreSQL 不共享事务。应备份 `Data/` 与 PostgreSQL，并在操作前确认备份可恢复。

## 已知限制与待评估优化

1. 数据库和 cacache 写入跨越多个存储系统，故障时可能留下部分状态；事务/补偿机制仍需设计。
2. 目录递归复制未支持；目录树列表目前没有分页，树加载和 UI 渲染在大目录下会较慢。
3. V1 下载按名称匹配时遇到重名记录可能不确定；V1 与 V2 使用不同元数据模型，宜明确迁移/退役策略。
4. 旧目录摄取的 Hash/Cache 模式、VFS 链接边界、并发上限和失败报告需单独验证。
5. Redis 同步是逐条服务记录读取的 N+1 查询，且读取路径存在同步 Redis 操作；大数据量下应评估异步客户端和批量查询。
6. 上传以 `Bytes` 接收且最高 100 MiB，完整请求缓存在内存；高并发部署需评估流式传输、配额和背压。
7. Cargo manifests 使用通配依赖版本，需规划依赖范围收敛与夜间工具链锁定。
8. VFS 的批量 API 当前逐项执行；失败可能发生在部分项目处理后，应完善事务和部分失败响应。
9. 登录端点当前没有失败次数限制或速率限制；远程部署需在可信反向代理层增加防护。
10. API 访问令牌存储在进程内，服务重启后全部失效；多实例部署需要共享会话存储。

## 测试现状

当前提交增加了访问令牌有效期、权限与会话撤销的纯 Rust 单元测试。`src/test.rs` 是启动时的 PostgreSQL 表存在性检查，不是自动化测试套件。VFS 删除、移动、文件传输及数据库缓存一致性仍需要隔离 PostgreSQL + 临时 cacache 的集成测试。
