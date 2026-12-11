# AtomDB

**AtomDB 是一个面向本地文件管理的 Rust 实验项目：文件内容落在本地 `cacache`，元数据由 PostgreSQL 管理，并通过 Actix Web API 与内嵌 VFS 面板进行操作。**它尝试把大文件内容与可查询目录信息分层存放，让文件上传、目录组织和数据访问共享一套清晰的本地工作流。

项目重点展示 Rust 异步服务和存储边界的工程实践：由 PostgreSQL 保存目录与节点关系，由 `cacache` 保存文件字节；通过虚拟文件系统统一文件、目录和链接的管理；用短期随机令牌保护 HTTP API，并提供浏览器管理面板和命令行启动流程。

> **项目定位：实验性、本地优先的文件存储与管理工具。**它不是通用 SQL 数据库、分布式存储，也未实现 PostgreSQL、MySQL/MariaDB 与 Redis 之间的双向复制。跨 PostgreSQL 与本地缓存没有事务保证，请勿将其视为已有生产级容错能力的服务。

## 设计思路

AtomDB 将文件字节与目录元数据分开管理：

```text
文件内容 ──> 本地 cacache
目录与节点元数据 ──> PostgreSQL
                         └── Redis（可选的元数据缓存导出）
```

Web 层以 VFS 节点统一组织文件和目录，并通过 REST API 与浏览器面板进行管理。登录由管理员口令验证，后续请求使用有时效且可撤销的随机访问令牌；存储层之间仍缺少跨系统事务，因此一致性和故障恢复是当前明确的工程边界。

## 当前能力

- 基于 `cacache` 的本地文件内容存储；PostgreSQL 保存 `database`、`service` 和 VFS 元数据。
- 启动时检查所需 PostgreSQL 表，并在交互模式下询问是否创建缺失表。
- Actix Web 服务及内嵌文件管理器：文件/目录列表、上传、下载、重命名、移动、文件复制、删除和批量操作。
- 通过命令行菜单摄取本地目录，并登记文件元数据。
- Redis 是可选集成，用于导出 `database` / `service` 元数据缓存；并非 PostgreSQL 的替代品或双向同步层。
- V2 API 先通过 `ATOMDB_ADMIN_PASSWORD` 登录，再使用短期随机 `X-API-Key` 令牌；读令牌只读、写令牌可读写。管理面板页面可以访问，但未登录时不会加载数据或启用写入操作。

> `api_keys` 表是未接入 API 的遗留结构，不提供可用的独立 API key 管理接口。登录会签发 8 小时有效的随机会话令牌；目录递归复制尚未支持。

## 界面预览

![AtomDB 管理面板](docs/images/atomdb-dashboard.png)

## 快速开始

### 前置条件

- Rust nightly toolchain（工作区仍使用若干 `#![feature(...)]`，仓库尚未锁定 nightly 版本）。
- 可访问的 PostgreSQL 数据库。
- Redis 仅在需要缓存导出时配置。

从仓库根目录构建，程序的数据路径相对于当前工作目录解析：

```powershell
cargo build --workspace --locked
```

创建 `Bin/atom.toml` 并填入本机数据库连接信息（该文件被 `.gitignore` 忽略，不要提交凭据），至少需要 PostgreSQL 段。参考结构见[运维指南](docs/运维指南.md)。设置管理密码后启动：

```powershell
$env:ATOMDB_ADMIN_PASSWORD = '请替换为长且唯一的口令'
cargo run -p V3
```

默认 Web 监听地址为 `127.0.0.1:8964`，管理面板为 `http://127.0.0.1:8964/atomic`。初次启动若发现所需表缺失，会在交互模式下询问是否创建。若绑定到非回环接口，务必放在可信 TLS 反向代理和网络访问控制之后；服务本身提供 HTTP，不应直接暴露到公网。

无头模式：

```powershell
$env:ATOMDB_HEADLESS = 'true'
cargo run -p V3
```

无头启动不会绕过数据库自检；表缺失时仍需先完成 schema 初始化。

## 项目结构

| 路径 | 职责 |
| --- | --- |
| `src/main.rs`、`src/build.rs` | 程序入口、启动协调、交互菜单 |
| `src/Install/src/` | PostgreSQL 配置、文件存储、Redis、Web 路由、V1/V2 API 与嵌入面板 |
| `src/Static/src/` | 任务聚合、并发与运行时路径 |
| `src/View/src/` | 终端 UI 和输入组件 |
| `src/Error/src/` | 共享错误类型 |
| `Bin/` | 运行配置模板与 XML 文件 |
| `docs/` | 运维、架构与 API 参考 |

架构、数据路径、端点和已知限制详见[架构与 API 参考](docs/架构与API参考.md)；配置、启动和排错详见[运维指南](docs/运维指南.md)。

## 开发与验证

```powershell
cargo fmt --all -- --check
cargo check --workspace --locked
cargo test --workspace --locked
```

当前测试覆盖有限；`src/test.rs` 是运行期 PostgreSQL 表检查模块，不是测试套件。依赖清单包含通配版本，使用已提交的 `Cargo.lock` 与 `--locked` 保持解析结果稳定。

## 许可

仓库目前未声明开源许可证；在许可证补齐前，不应假设代码可自由复制、修改或再发布。
