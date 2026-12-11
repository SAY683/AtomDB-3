use crate::api_v2;
use crate::setting::database_config::{Database, Service};
use crate::setting::local_config::{SUPER_DLR_URL, SUPER_URL};
use crate::sql_url::{OrmEX, Url};
use actix_web::dev::Server;
use actix_web::http::header;
use actix_web::{middleware::Logger, web, App, HttpRequest, HttpResponse, HttpServer, Responder};
use bevy_reflect::Reflect;
use once_cell::sync::OnceCell;
use rbatis::RBatis;
use sea_orm::ConnectionTrait;
use serde::Serialize;
use uuid::Uuid;
use Error::ThreadEvents;
use Static::alex::Overmaster;
use Static::base::FutureEx;
use Static::{Alexia, Events, LOCAL_DB};

///# 全局数据库连接池（单例，应用生命周期内复用）
static GLOBAL_DB: OnceCell<RBatis> = OnceCell::new();

pub async fn get_global_db() -> Events<&'static RBatis> {
    match GLOBAL_DB.get() {
        Some(rb) => Ok(rb),
        None => {
            let rb = SUPER_URL.load().postgres.connect_bdc().await?;
            GLOBAL_DB
                .set(rb)
                .map_err(|_| ThreadEvents::UnknownError(anyhow::anyhow!("DB 连接池已初始化")))?;
            Ok(GLOBAL_DB.get().unwrap())
        }
    }
}

///# Sea-ORM 连接池（用于处理中文文本查询，绕过 rbatis 的参数绑定问题）
static SQL_POOL: OnceCell<sea_orm::DatabaseConnection> = OnceCell::new();

pub async fn get_sql_pool() -> Events<&'static sea_orm::DatabaseConnection> {
    match SQL_POOL.get() {
        Some(pool) => Ok(pool),
        None => {
            let url = SUPER_URL.load().postgres.build_url();
            let pool = sea_orm::Database::connect(&url).await.map_err(|e| {
                ThreadEvents::UnknownError(anyhow::anyhow!("SeaORM 连接失败: {}", e))
            })?;
            SQL_POOL
                .set(pool)
                .map_err(|_| ThreadEvents::UnknownError(anyhow::anyhow!("SQL 池已初始化")))?;
            Ok(SQL_POOL.get().unwrap())
        }
    }
}

///# 使用 Sea-ORM 执行文本查询（绕过 rbatis 中文参数绑定问题）
async fn query_text<T, F>(sql: &str, params: Vec<sea_orm::Value>, mapper: F) -> Events<Vec<T>>
where
    F: Fn(&sea_orm::QueryResult) -> Result<T, ThreadEvents>,
{
    let pool = get_sql_pool().await?;
    let stmt = sea_orm::Statement::from_sql_and_values(sea_orm::DbBackend::Postgres, sql, params);
    let results = pool
        .query_all(stmt)
        .await
        .map_err(|e| ThreadEvents::UnknownError(anyhow::anyhow!("查询失败: {}", e)))?;
    results.iter().map(|r| mapper(r)).collect()
}

// ======================== 请求日志 ========================

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 生成请求ID并记录日志
fn log_request(method: &str, path: &str, status: u16, duration_ms: u64, req_id: u64) {
    eprintln!(
        "#{} [AtomDB] {} {} → {} ({}ms)",
        req_id, method, path, status, duration_ms
    );
}

// ======================== JSON 统一响应封装 ========================
fn json_ok<T: Serialize>(data: T) -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({"success": true, "data": data}))
}

fn json_err(status: actix_web::http::StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::build(status).json(serde_json::json!({
        "success": false,
        "error": msg
    }))
}

// ======================== Websocket 占位 ========================

#[derive(Copy, Clone, Reflect, Debug)]
pub struct Websocket;

impl Alexia<Websocket> for Websocket {
    fn event() -> Vec<FutureEx<'static, Overmaster, Events<Websocket>>> {
        vec![
            FutureEx::AsyncTraitSimple(Box::pin(async {
                web().await?.await?;
                Ok(Websocket)
            })),
            FutureEx::AsyncTraitSimple(Box::pin(async { Ok(Websocket) })),
        ]
    }
}

// ======================== 服务启动 ========================

pub async fn web() -> Events<Server> {
    // 初始化全局连接池
    let rb = get_global_db().await?;
    let conn = rb.acquire().await?;
    let databases = Database::select_by_map(&conn, rbs::value! {}).await?;
    drop(conn);

    let max_payload = 100 * 1024 * 1024; // 100MB

    let mut sup = HttpServer::new(move || {
        App::new()
            .wrap(Logger::new("%r %s %Dms"))
            .app_data(web::PayloadConfig::new(max_payload))
            // V2 API 路由（虚拟文件系统 + 认证）
            .configure(api_v2::configure)
            // 页面路由
            .route("/", web::get().to(dashboard))
            .route(SUPER_DLR_URL.load().path.as_str(), web::get().to(dashboard))
            // API v1 — 查询
            .route("/api/v1/databases", web::get().to(api_list_databases))
            .route(
                "/api/v1/databases/{uuid}",
                web::get().to(api_database_detail),
            )
            // API v1 — 增删改
            .route("/api/v1/databases", web::post().to(api_create_database))
            .route(
                "/api/v1/databases/{uuid}",
                web::put().to(api_update_database),
            )
            .route(
                "/api/v1/databases/{uuid}",
                web::delete().to(api_delete_database),
            )
            // API v1 — 文件上传/删除
            .route("/api/v1/upload", web::post().to(api_upload_file))
            .route("/api/v1/files/{uuid}", web::delete().to(api_delete_file))
            // 系统
            .route("/health", web::get().to(health))
            // 下载（按UUID和按名称）
            .route("/dl/by-uuid/{uuid}", web::get().to(download_by_uuid))
            .route("/dl/{filename}", web::get().to(download))
    });

    let mut bound_ports = std::collections::HashSet::new();
    for db in &databases {
        if bound_ports.insert(db.port.clone()) {
            sup = sup.bind(&db.port)?;
        }
    }
    let primary_port = SUPER_DLR_URL.load().port.to_string();
    if bound_ports.insert(primary_port.clone()) {
        sup = sup.bind(primary_port)?;
    }
    Ok(sup.run())
}

// ======================== 健康检查 ========================

async fn health() -> impl Responder {
    let db_ok = GLOBAL_DB.get().is_some();
    let status = if db_ok { "healthy" } else { "degraded" };
    json_ok(serde_json::json!({
        "status": status,
        "database": db_ok,
        "version": env!("CARGO_PKG_VERSION"),
        "service": "AtomDB"
    }))
}

// ======================== 管理仪表板 ========================

static DASHBOARD_HTML: &str = include_str!("dashboard.html");

async fn dashboard() -> impl Responder {
    HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "text/html; charset=utf-8"))
        .body(DASHBOARD_HTML)
}

// ======================== API: 数据库列表 ========================

#[derive(Serialize)]
struct DbSummary {
    uuid: String,
    name: String,
    hash: String,
    port: String,
    mode: Option<String>,
    logs: Option<String>,
    cache: Option<String>,
}

async fn api_list_databases(req: HttpRequest) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, false) {
        return response;
    }
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };
    let databases = match Database::select_by_map(&conn, rbs::value! {}).await {
        Ok(d) => d,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", e),
            )
        }
    };
    drop(conn);

    // 尝试从 Redis 批量读取缓存（使用 MGET 减少 RTT）
    let redis_data: std::collections::HashMap<String, serde_json::Value> = {
        let mut map = std::collections::HashMap::new();
        if let Ok(client) = SUPER_URL.load().redis.redis_connection_async().await {
            if let Ok(mut conn) = client.get_connection() {
                let keys: Vec<&str> = databases.iter().map(|d| d.uuid.as_str()).collect();
                if !keys.is_empty() {
                    if let Ok(vals) = redis::cmd("MGET")
                        .arg(&keys)
                        .query::<Vec<Option<String>>>(&mut conn)
                    {
                        for (i, val_opt) in vals.into_iter().enumerate() {
                            if let Some(val) = val_opt {
                                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&val) {
                                    map.insert(databases[i].uuid.clone(), json);
                                }
                            }
                        }
                    }
                }
            }
        }
        map
    };

    let list: Vec<DbSummary> = databases
        .into_iter()
        .map(|d| {
            let cached = redis_data.get(&d.uuid);
            let (mode_str, logs_opt) = match cached {
                Some(v) => (
                    v.get("mode")
                        .and_then(|m| m.as_str().map(String::from))
                        .unwrap_or_default(),
                    v.get("logs").and_then(|l| l.as_str().map(String::from)),
                ),
                None => (String::new(), None),
            };

            DbSummary {
                uuid: d.uuid,
                name: d.name,
                hash: d.hash,
                port: d.port,
                mode: Some(mode_str),
                logs: logs_opt,
                cache: if cached.is_some() {
                    Some("hit".into())
                } else {
                    None
                },
            }
        })
        .collect();

    json_ok(list)
}

// ======================== API: 数据库详情 ========================

async fn api_database_detail(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, false) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };

    let databases = match Database::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(d) => d,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", e),
            )
        }
    };

    let db = match databases.into_iter().next() {
        Some(d) => d,
        None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "数据库未找到"),
    };

    let services = Service::select_by_map(&conn, rbs::value! {"uuid": &uuid})
        .await
        .unwrap_or_default();
    drop(conn);

    let svc: Vec<serde_json::Value> = services
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "name": s.name,
                "mode": s.mode,
                "logs": s.logs,
            })
        })
        .collect();

    json_ok(serde_json::json!({
        "uuid": db.uuid,
        "name": db.name,
        "hash": db.hash,
        "port": db.port,
        "services": svc
    }))
}

// ======================== 文件下载 ========================

async fn download(req: HttpRequest, filename: web::Path<String>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, false) {
        return response;
    }
    let raw = filename.into_inner();
    // 防 CRLF 注入 + 路径穿越：只剔除危险字符（CR、LF、空、路径分隔符），保留中文等合法字符
    let filename: String = raw
        .chars()
        .filter(|c| {
            !c.is_control()
                && *c != '/'
                && *c != '\\'
                && *c != ':'
                && *c != '<'
                && *c != '>'
                && *c != '|'
                && *c != '"'
                && *c != '?'
        })
        .collect();
    if filename.is_empty() || filename.contains("..") {
        return json_err(
            actix_web::http::StatusCode::BAD_REQUEST,
            "文件名包含非法字符",
        );
    }
    match download_file(&filename).await {
        Ok(data) => HttpResponse::Ok()
            .insert_header((header::CONTENT_TYPE, "application/octet-stream"))
            .insert_header((
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", filename),
            ))
            .body(data),
        Err(e) => {
            eprintln!("下载失败 [{}]: {:?}", filename, e);
            json_err(
                actix_web::http::StatusCode::NOT_FOUND,
                &format!("文件 \"{}\" 未找到", filename),
            )
        }
    }
}

async fn download_file(filename: &str) -> Events<Vec<u8>> {
    // 使用 Sea-ORM 查询（正确支持中文参数绑定）
    let rows = query_text(
        "SELECT uuid FROM database WHERE name = $1",
        vec![sea_orm::Value::String(Some(Box::new(filename.to_owned())))],
        |r| {
            r.try_get::<String>("", "uuid")
                .map_err(|e| ThreadEvents::UnknownError(anyhow::anyhow!("列读取失败: {}", e)))
        },
    )
    .await?;

    let uuid = match rows.into_iter().next() {
        Some(u) => u,
        None => {
            // 降级: 全量拉取在 Rust 侧匹配（兼容旧数据）
            let rb = get_global_db().await?;
            let conn = rb.acquire().await?;
            let all = Database::select_by_map(&conn, rbs::value! {})
                .await
                .unwrap_or_default();
            let matched = all
                .iter()
                .find(|r| r.name == filename)
                .map(|r| r.uuid.clone());
            match matched {
                Some(u) => u,
                None => {
                    return Err(ThreadEvents::UnknownError(anyhow::anyhow!(
                        "文件 \"{}\" 未找到",
                        filename
                    )))
                }
            }
        }
    };

    // 从 cacache 读取文件数据
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let data = cacache::read(cache_dir, &uuid).await.map_err(|e| {
        ThreadEvents::UnknownError(anyhow::anyhow!("缓存读取失败 (uuid={}): {}", uuid, e))
    })?;
    Ok(data)
}

// ======================== API: 创建数据库 ========================

#[derive(serde::Deserialize)]
struct CreateDbRequest {
    name: String,
    hash: Option<String>,
    port: String,
}

async fn api_create_database(req: HttpRequest, body: web::Json<CreateDbRequest>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, true) {
        return response;
    }
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };
    let uuid = Uuid::new_v4().to_string();
    let db = Database {
        uuid: uuid.clone(),
        name: body.name.clone(),
        hash: body.hash.clone().unwrap_or_default(),
        port: body.port.clone(),
    };
    match Database::insert(&conn, &db).await {
        Ok(_) => json_ok(serde_json::json!({"uuid": uuid, "name": body.name})),
        Err(e) => json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("创建失败: {}", e),
        ),
    }
}

// ======================== API: 更新数据库 ========================

#[derive(serde::Deserialize)]
struct UpdateDbRequest {
    name: Option<String>,
    hash: Option<String>,
    port: Option<String>,
}

async fn api_update_database(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<UpdateDbRequest>,
) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, true) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };
    // 先用 select_by_map 检查记录是否存在
    let existing = match Database::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(d) => d,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", e),
            )
        }
    };
    if existing.is_empty() {
        return json_err(actix_web::http::StatusCode::NOT_FOUND, "数据库未找到");
    }
    let current = &existing[0];
    let new_name = body.name.clone().unwrap_or_else(|| current.name.clone());
    let new_hash = body.hash.clone().unwrap_or_else(|| current.hash.clone());
    let new_port = body.port.clone().unwrap_or_else(|| current.port.clone());

    // 使用参数化 UPDATE 避免 delete+insert 的非原子性问题
    let sql = "UPDATE database SET name = $1, hash = $2, port = $3 WHERE uuid = $4";
    match conn
        .exec(
            sql,
            vec![
                rbs::Value::String(new_name.clone()),
                rbs::Value::String(new_hash),
                rbs::Value::String(new_port),
                rbs::Value::String(uuid.clone()),
            ],
        )
        .await
    {
        Ok(r) if r.rows_affected > 0 => {
            json_ok(serde_json::json!({"uuid": uuid, "name": new_name}))
        }
        Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "数据库未找到"),
        Err(e) => json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("更新失败: {}", e),
        ),
    }
}

// ======================== API: 删除数据库 ========================

async fn api_delete_database(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, true) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };

    // 先删除 service 记录（外键关联）
    let _ = Service::delete_by_map(&conn, rbs::value! {"uuid": &uuid}).await;
    // 删除 database 记录，确认存在后再清理 cacache
    match Database::delete_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(r) if r.rows_affected > 0 => {
            // 从 cacache 删除（直接 API 避免 KVStore panic）
            let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
            if let Err(e) = cacache::remove(cache_dir, &uuid).await {
                eprintln!("[AtomDB] cacache 清理警告: {}", e);
            }
            json_ok(serde_json::json!({"deleted": uuid}))
        }
        Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "数据库未找到"),
        Err(e) => json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("删除失败: {}", e),
        ),
    }
}

// ======================== API: 上传文件 ========================

async fn api_upload_file(
    req: HttpRequest,
    query: web::Query<std::collections::HashMap<String, String>>,
    body: web::Bytes,
) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, true) {
        return response;
    }
    let name = match query.get("name").filter(|name| !name.is_empty()) {
        Some(name) => name.clone(),
        None => return json_err(actix_web::http::StatusCode::BAD_REQUEST, "缺少 ?name= 参数"),
    };
    if name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
    {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
    }

    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };

    let uuid = Uuid::new_v4();
    let uuid_str = uuid.to_string();
    // 直接写入 cacache 避免 KVStore 的 .expect() panic
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let integrity = match cacache::write(cache_dir, &uuid_str, &body).await {
        Ok(i) => i,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("存储失败: {}", e),
            )
        }
    };
    let hash_str = integrity.to_string();
    let def_port = SUPER_DLR_URL.load().port.to_string();

    // 写入 PgSQL
    let db_rec = Database {
        uuid: uuid_str.clone(),
        name: name.clone(),
        hash: hash_str,
        port: def_port,
    };
    let svc_rec = Service {
        uuid: uuid_str.clone(),
        name: name.clone(),
        logs: Some(format!(
            "uploaded at {}",
            chrono::Utc::now().format("%Y-%m-%d %H:%M:%S")
        )),
        mode: "HASH".to_string(),
    };

    if let Err(e) = Database::insert(&conn, &db_rec).await {
        return json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("数据库记录创建失败: {}", e),
        );
    }
    if let Err(e) = Service::insert(&conn, &svc_rec).await {
        return json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("服务记录创建失败: {}", e),
        );
    }

    json_ok(serde_json::json!({
        "uuid": uuid_str,
        "name": name,
        "hash": integrity.to_string(),
        "size": body.len(),
    }))
}

// ======================== API: 删除文件 ========================

async fn api_delete_file(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, true) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_global_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 未就绪: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 连接失败: {}", e),
            )
        }
    };

    // 从 PgSQL 删除
    let _ = Service::delete_by_map(&conn, rbs::value! {"uuid": &uuid}).await;
    match Database::delete_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(r) if r.rows_affected > 0 => {
            // 从 cacache 删除（直接 API 避免 KVStore panic）
            let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
            if let Err(e) = cacache::remove(cache_dir, &uuid).await {
                eprintln!("[AtomDB] cacache 清理警告: {}", e);
            }
            json_ok(serde_json::json!({"deleted": uuid}))
        }
        Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "文件未找到"),
        Err(e) => json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("删除失败: {}", e),
        ),
    }
}

// ======================== 按 UUID 下载 ========================

async fn download_by_uuid(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    if let Err(response) = api_v2::authorize_request(&req, false) {
        return response;
    }
    let uuid = path.into_inner();
    // 验证 UUID 格式 (简单检查: 只允许 hex + 连字符)
    if !uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "无效的 UUID 格式");
    }
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    fn urlenc(s: &str) -> String {
        s.bytes().map(|b| format!("%{:02X}", b)).collect()
    }
    match cacache::read(cache_dir, &uuid).await {
        Ok(data) => HttpResponse::Ok()
            .insert_header((header::CONTENT_TYPE, "application/octet-stream"))
            .insert_header((
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename*=UTF-8''{}; filename=\"download\"",
                    urlenc(&uuid)
                ),
            ))
            .body(data),
        Err(e) => {
            eprintln!("UUID 下载失败 [{}]: {:?}", uuid, e);
            json_err(
                actix_web::http::StatusCode::NOT_FOUND,
                &format!("文件 {} 未找到", uuid),
            )
        }
    }
}

// ======================== 旧路由兼容 ========================

// 旧的 /{filename} 路由已被 /dl/{filename} 替代
