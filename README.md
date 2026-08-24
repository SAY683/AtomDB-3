# AtomDB

AtomDB（包名 `V3`）是一个自研的本地磁盘数据库。它把本地磁盘作为内容寻址的数据存储（CAStore），用 PostgreSQL 记录数据目录，并通过 Redis 把目录元数据导出给下游应用消费，同时内置了一套 Web 管理面板来做可视化的文件管理。

## 是什么

简单说，AtomDB 想解决的问题是：应用往往离不开常规数据库，而真正的文件/大对象又散落在磁盘上。AtomDB 把这两者结合起来——文件本体以内容哈希的形式落到本地`cacache`存储，元数据（`database` / `service` 两层）写入 PostgreSQL，再按需同步到 Redis，让应用可以用统一的数据库视角访问本地数据。

## 界面预览

内嵌的 Web 管理面板（虚拟文件系统文件管理器）运行效果：

![AtomDB 管理面板](docs/images/atomdb-dashboard.png)

## 相关文档

- 启动、配置、表结构、API 与排错 → **[运维与操作指南](docs/运维指南.md)**

## 当前已实现的能力

- **内容寻址本地磁盘存储**：基于 `cacache`，支持 Hash / Map / Cache 三种存取模式，文件按内容哈希落盘并校验完整性。
- **PostgreSQL 元数据目录**：建表 `database`、`service`、`file_node`、`file_symlink`、`api_keys`，通过 rbatis 提供 ORM CRUD。
- **启动自检与建表**：启动时自动检查必需表是否存在，缺失时提示一键重建。
- **目录写入（摄取）**：遍历指定目录，把每个文件哈希写入本地存储，并在 PostgreSQL 登记一条 `database` + `service` 元数据。
- **Redis 目录缓存导出**：把库/服务目录序列化后写入 Redis（可配置 TTL，`time=0` 表示长期保留）。
- **Web 管理面板 + REST API**（actix-web）：
  - **v1**（`/api/v1/*`）：数据库 CRUD、文件上传/删除/下载（按文件名或 UUID）、健康检查、Redis 缓存读取。
  - **v2**（`/api/v2/*`）：一套带鉴权的**虚拟文件系统（VFS）**——目录树、节点增删改查、移动/复制/重命名、拖拽上传、拟态链接（symlink）及其环检测，以及 API 密钥管理。
  - 鉴权方式：请求头携带 `X-API-Key: <密码>:<read|write>`，密码来自环境变量 `ATOMDB_ADMIN_PASSWORD`（默认 `admin`）。
- **浏览器文件管理器**：内嵌单页 `dashboard.html`，支持目录树、多选批量操作、拖拽/整目录上传、下载等。

## 架构

工作区按四个 crate 拆分：

| crate | 作用 |
| --- | --- |
| `Error` | 全局错误类型 `ThreadEvents`（thiserror），统一各依赖的错误转换 |
| `Static` | 异步事件/并发内核：`Alexia` 特质、`FutureEx` 任务抽象、`Overmaster` 信号控制、并发的 `Aggregation`/并行迭代等 |
| `View` | 终端/控制台 UI 工具：表格输出（comfy-table）、菜单与密码输入（dialoguer）、进度条（indicatif） |
| `Install` | 应用层：配置加载、SQL 地址构建、磁盘/Redis 存取、actix-web 服务与 API |

入口在 `src/main.rs`：`Burden::run(Burden::aggregation())` 通过 `Burden::event()` 并行启动三条链路——`init`（日志 + 数据库自检 + 交互菜单）、`view`（启动 Web）、`cache`（Redis 同步），由 `Overmaster` 的 condvar 控制以确保 Web/Redis 在数据库初始化完成后再启动。

**技术选型**：
- 异步运行时：tokio（`#[tokio::main]`）
- Web：actix-web + actix-cors，内嵌 HTML 面板
- 数据库 ORM：rbatis（主）+ sea-orm（处理中文参数绑定查询）+ tokio-postgres（原生连接）
- 缓存：deadpool-redis / redis
- 本地存储：cacache / ssri

## 配置

程序从 `Bin/` 目录加载三份配置：

- **`Bin/atom.toml`** —— 数据库连接信息（`[postgres]` / `[mysql]` / `[redis]` / `[mariadb]` 四段）。含真实账号密码，**已被 .gitignore 忽略，不入库**，需本地自行填写。
- **`Bin/atomic.toml`** —— Web 服务设置：绑定端口 `port`、是否显示控制台界面 `view`、APL 配置文件名 `apl`、Web 根路径 `path`、是否自动打开浏览器 `auto`、Redis 缓存 TTL `time`。
- **`Bin/Atom.xml`** —— 通用 APL（应用配置）文件，摄录文件时作为服务日志一并写入。

## 运行

```bash
cargo build            # 或 cargo build --release
./target/debug/V3.exe  # 以工作目录为根运行
```

- 先配置好 `Bin/atom.toml` 并保证 PostgreSQL 可连接。
- 启动后进入交互菜单：**写入**（摄取目录）、**网页**（打印并用浏览器打开管理面板）、**缓存**（Redis 同步）、**结束**（退出）。
- 设置环境变量 `ATOMDB_HEADLESS=true`（或检测到非交互终端）时，会跳过菜单直接启动 Web 服务，方便脚本化/部署场景。
