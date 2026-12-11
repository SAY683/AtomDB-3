# AtomDB

AtomDB 是一个 Rust 2021 Cargo 工作区项目，当前由 PostgreSQL 管理元数据、本地 `cacache` 保存文件内容，并通过内嵌 Actix Web 管理面板提供虚拟文件系统（VFS）操作。`V3` 是 Cargo package 名称；产品与面板使用 AtomDB 名称。

> 当前代码主要面向本机/受信任网络中的实验性文件存储与管理。它不是独立 SQL 数据库，也未实现 MySQL、PostgreSQL、Redis 之间的双向复制。MySQL/MariaDB 配置类型及 `api_keys` 表不代表对应同步或独立 API key 鉴权已经可用。

## 当前能力

- 基于 `cacache` 的本地文件内容存储；PostgreSQL 保存 `database`、`service` 和 VFS 元数据。
- 启动时检查所需 PostgreSQL 表，并在交互模式下询问是否创建缺失表。
- Actix Web 服务及内嵌文件管理器：文件/目录列表、上传、下载、重命名、移动、文件复制、删除和批量操作。
- Redis 是可选集成，用于导出 `database` / `service` 元数据缓存；并非 PostgreSQL 的替代品或双向同步层。
- V2 API 先通过 `ATOMDB_ADMIN_PASSWORD` 登录，再使用短期随机 `X-API-Key` 令牌；未配置管理员口令时受保护接口拒绝请求。

> `api_keys` 表对应的独立 API key 管理目前未接入鉴权校验；数据库创建的 key 不能当作可用凭据。登录会签发 8 小时有效的随机会话令牌，目录递归复制尚未支持。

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
