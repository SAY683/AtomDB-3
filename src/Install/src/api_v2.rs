//! # AtomDB V2 API — 虚拟文件系统 + 认证权限
//!
//! 认证方式: 登录后通过 `X-API-Key` 发送短期访问令牌。
//! - read:  仅读权限（列表、下载、查看）
//! - write: 读写权限（上传、修改、删除）
//!
//! 管理员密码必须通过环境变量 `ATOMDB_ADMIN_PASSWORD` 设置。

use crate::setting::database_config::{FileNode, FileSymlink};
use actix_web::http::header;
use actix_web::{web, HttpRequest, HttpResponse, Responder};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;
use Static::{Events, LOCAL_DB};

static ACCESS_TOKENS: std::sync::LazyLock<Mutex<HashMap<String, AccessToken>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
const TOKEN_TTL: Duration = Duration::from_secs(8 * 60 * 60);

// ======================== 全局状态 ========================

// 复用 web.rs 的全局连接池（避免创建第二个 RBatis 连接池）
async fn get_vfs_db() -> Events<&'static rbatis::RBatis> {
    crate::web::get_global_db().await
}

// ======================== 认证系统 ========================

fn admin_password() -> Option<String> {
    std::env::var("ATOMDB_ADMIN_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    Read,
    Write,
}

#[derive(Debug, PartialEq, Eq)]
enum AuthError {
    MissingKey,
    InvalidToken,
}

#[derive(Clone)]
struct AccessToken {
    permission: Permission,
    session_id: String,
    expires_at: Instant,
}

fn issue_tokens() -> (String, String) {
    let session_id = Uuid::new_v4().to_string();
    let token_read = Uuid::new_v4().to_string();
    let token_write = Uuid::new_v4().to_string();
    let expires_at = Instant::now() + TOKEN_TTL;
    let mut tokens = ACCESS_TOKENS.lock().expect("access token lock poisoned");
    tokens.retain(|_, token| token.expires_at > Instant::now());
    tokens.insert(
        token_read.clone(),
        AccessToken {
            permission: Permission::Read,
            session_id: session_id.clone(),
            expires_at,
        },
    );
    tokens.insert(
        token_write.clone(),
        AccessToken {
            permission: Permission::Write,
            session_id,
            expires_at,
        },
    );
    (token_read, token_write)
}

fn permission_from_key(
    key: &str,
    tokens: &HashMap<String, AccessToken>,
    now: Instant,
) -> Result<Permission, AuthError> {
    if key.is_empty() {
        return Err(AuthError::MissingKey);
    }
    tokens
        .get(key)
        .filter(|token| token.expires_at > now)
        .map(|token| token.permission)
        .ok_or(AuthError::InvalidToken)
}

fn revoke_session_tokens(tokens: &mut HashMap<String, AccessToken>, session_id: &str) {
    tokens.retain(|_, token| token.session_id != session_id);
}

fn revoke_session(key: &str) -> bool {
    let mut tokens = ACCESS_TOKENS.lock().expect("access token lock poisoned");
    let session_id = match tokens.get(key) {
        Some(token) if token.expires_at > Instant::now() => token.session_id.clone(),
        _ => return false,
    };
    revoke_session_tokens(&mut tokens, &session_id);
    true
}

fn check_auth(req: &HttpRequest) -> Result<Permission, HttpResponse> {
    if admin_password().is_none() {
        return Err(json_err(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            "服务器未配置 ATOMDB_ADMIN_PASSWORD",
        ));
    }
    let key = req
        .headers()
        .get("X-API-Key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let now = Instant::now();
    let mut tokens = ACCESS_TOKENS.lock().expect("access token lock poisoned");
    tokens.retain(|_, token| token.expires_at > now);
    match permission_from_key(key, &tokens, now) {
        Ok(permission) => Ok(permission),
        Err(AuthError::MissingKey) => Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "success": false, "error": "需要 X-API-Key 头"
        }))),
        Err(AuthError::InvalidToken) => Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "success": false, "error": "访问令牌无效或已过期"
        }))),
    }
}

pub fn authorize_request(req: &HttpRequest, write: bool) -> Result<(), HttpResponse> {
    let permission = check_auth(req)?;
    if write {
        require_write(&permission)?;
    }
    Ok(())
}

fn require_write(perm: &Permission) -> Result<(), HttpResponse> {
    match perm {
        Permission::Write => Ok(()),
        Permission::Read => Err(HttpResponse::Forbidden().json(serde_json::json!({
            "success": false, "error": "需要 write 权限"
        }))),
    }
}

fn json_ok<T: Serialize>(data: T) -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({"success": true, "data": data}))
}

fn json_err(status: actix_web::http::StatusCode, msg: &str) -> HttpResponse {
    HttpResponse::build(status).json(serde_json::json!({"success": false, "error": msg}))
}

// ======================== 路由注册 ========================

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/api/v2")
            // 认证
            .route("/auth/login", web::post().to(api_login))
            .route("/auth/logout", web::post().to(api_logout))
            // 文件操作（注意: 批量路由必须排在 {uuid} 参数路由之前，避免冲突）
            .route("/files", web::get().to(api_list_root))
            .route("/files/upload", web::post().to(api_upload_file))
            .route("/files/symlink", web::post().to(api_create_symlink))
            .route("/files/batch/move", web::post().to(api_batch_move))
            .route("/files/batch/copy", web::post().to(api_batch_copy))
            .route("/files/batch/delete", web::post().to(api_batch_delete))
            .route("/files/{uuid}", web::get().to(api_get_node))
            .route("/files/{uuid}/download", web::get().to(api_download_file))
            .route("/files/{uuid}", web::put().to(api_update_node))
            .route("/files/{uuid}/content", web::put().to(api_overwrite_file))
            .route("/files/{uuid}/move", web::post().to(api_move_node))
            .route("/files/{uuid}/copy", web::post().to(api_copy_node))
            .route("/files/{uuid}", web::delete().to(api_delete_node)),
    );
}

// ======================== 登录 / Token ========================

#[derive(serde::Deserialize)]
struct LoginReq {
    password: String,
}

async fn api_login(body: web::Json<LoginReq>) -> impl Responder {
    match admin_password() {
        None => json_err(
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
            "服务器未配置 ATOMDB_ADMIN_PASSWORD",
        ),
        Some(password) if body.password == password => {
            let (token_read, token_write) = issue_tokens();
            json_ok(serde_json::json!({
                "token_read": token_read,
                "token_write": token_write,
                "expires_in": TOKEN_TTL.as_secs(),
            }))
        }
        Some(_) => json_err(actix_web::http::StatusCode::UNAUTHORIZED, "密码错误"),
    }
}

async fn api_logout(req: HttpRequest) -> impl Responder {
    let key = req
        .headers()
        .get("X-API-Key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if revoke_session(key) {
        json_ok(serde_json::json!({"revoked": true}))
    } else {
        json_err(
            actix_web::http::StatusCode::UNAUTHORIZED,
            "访问令牌无效或已过期",
        )
    }
}

// ======================== 文件列表（根目录） ========================

async fn api_list_root(req: HttpRequest) -> impl Responder {
    let _perm = match check_auth(&req) {
        Ok(p) => p,
        Err(e) => return e,
    };
    list_children(None).await
}

// ======================== 获取节点/目录列表 ========================

async fn api_get_node(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    let _perm = match check_auth(&req) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let uuid = path.into_inner();
    get_node_detail(&uuid).await
}

async fn get_node_detail(uuid: &str) -> HttpResponse {
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", e),
            )
        }
    };

    let nodes = match FileNode::select_by_map(&conn, rbs::value! {"uuid": uuid}).await {
        Ok(n) => n,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", e),
            )
        }
    };
    let node = match nodes.into_iter().next() {
        Some(n) => n,
        None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
    };

    if node.is_dir {
        // 是目录: 返回子节点列表
        let children = match FileNode::select_by_map(&conn, rbs::value! {"parent_uuid": uuid}).await
        {
            Ok(children) => children,
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("查询目录内容失败: {}", error),
                )
            }
        };
        let items: Vec<serde_json::Value> = children
            .into_iter()
            .map(|child| node_to_json(&child))
            .collect();
        json_ok(serde_json::json!({
            "type": "directory",
            "uuid": node.uuid,
            "name": node.name,
            "children": items,
        }))
    } else {
        // 是文件
        let mut info = node_to_json(&node);

        // 检查是否为拟态链接
        let symlinks = FileSymlink::select_by_map(&conn, rbs::value! {"uuid": uuid})
            .await
            .unwrap_or_default();
        if let Some(sl) = symlinks.into_iter().next() {
            info.as_object_mut().map(|m| {
                m.insert("symlink".to_string(), serde_json::json!(true));
                m.insert("target_uuid".to_string(), serde_json::json!(sl.target_uuid));
            });
        }

        json_ok(info)
    }
}

fn node_to_json(n: &FileNode) -> serde_json::Value {
    serde_json::json!({
        "uuid": n.uuid,
        "name": n.name,
        "is_dir": n.is_dir,
        "file_size": n.file_size,
        "content_hash": n.content_hash,
        "parent_uuid": n.parent_uuid,
    })
}

fn valid_node_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
}

async fn validate_parent(
    conn: &dyn rbatis::executor::Executor,
    parent_uuid: Option<&str>,
    moving_uuid: Option<&str>,
) -> Result<(), HttpResponse> {
    let Some(parent_uuid) = parent_uuid.filter(|uuid| !uuid.is_empty()) else {
        return Ok(());
    };
    let parents = FileNode::select_by_map(conn, rbs::value! {"uuid": parent_uuid})
        .await
        .map_err(|error| {
            json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询父目录失败: {}", error),
            )
        })?;
    let parent = parents
        .into_iter()
        .next()
        .ok_or_else(|| json_err(actix_web::http::StatusCode::NOT_FOUND, "目标目录不存在"))?;
    if !parent.is_dir {
        return Err(json_err(
            actix_web::http::StatusCode::BAD_REQUEST,
            "目标节点不是目录",
        ));
    }

    if let Some(moving_uuid) = moving_uuid {
        let moving = FileNode::select_by_map(conn, rbs::value! {"uuid": moving_uuid})
            .await
            .map_err(|error| {
                json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("查询节点失败: {}", error),
                )
            })?
            .into_iter()
            .next()
            .ok_or_else(|| json_err(actix_web::http::StatusCode::NOT_FOUND, "节点不存在"))?;
        if moving.is_dir {
            let mut seen = std::collections::HashSet::new();
            let mut ancestor = Some(parent_uuid.to_owned());
            while let Some(uuid) = ancestor {
                if uuid == moving_uuid {
                    return Err(json_err(
                        actix_web::http::StatusCode::BAD_REQUEST,
                        "不能将目录移动到自身或其子目录",
                    ));
                }
                if !seen.insert(uuid.clone()) {
                    return Err(json_err(
                        actix_web::http::StatusCode::CONFLICT,
                        "目标目录的父级关系存在循环",
                    ));
                }
                ancestor = FileNode::select_by_map(conn, rbs::value! {"uuid": &uuid})
                    .await
                    .map_err(|error| {
                        json_err(
                            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                            &format!("检查目录关系失败: {}", error),
                        )
                    })?
                    .into_iter()
                    .next()
                    .and_then(|node| node.parent_uuid);
            }
        }
    }

    Ok(())
}

async fn collect_subtree_uuids(
    conn: &dyn rbatis::executor::Executor,
    root_uuid: &str,
) -> Result<Vec<String>, HttpResponse> {
    let mut seen = std::collections::HashSet::from([root_uuid.to_owned()]);
    let mut pending = vec![root_uuid.to_owned()];
    while let Some(parent_uuid) = pending.pop() {
        let children = FileNode::select_by_map(conn, rbs::value! {"parent_uuid": &parent_uuid})
            .await
            .map_err(|error| {
                json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("读取目录子节点失败: {}", error),
                )
            })?;
        for child in children {
            if seen.insert(child.uuid.clone()) {
                pending.push(child.uuid);
            }
        }
    }
    Ok(seen.into_iter().collect())
}

// ======================== 列表子目录 ========================

async fn list_children(parent_uuid: Option<&str>) -> HttpResponse {
    // 使用 SeaORM 执行带 NULL 安全的条件查询（绕过 rbatis 的 NULL 条件兼容问题）
    use sea_orm::ConnectionTrait;
    let pool = match crate::web::get_sql_pool().await {
        Ok(p) => p,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let sql = if parent_uuid.is_some() {
        "SELECT uuid, parent_uuid, name, is_dir, content_hash, file_size FROM file_node WHERE parent_uuid = $1 ORDER BY is_dir DESC, name ASC"
    } else {
        "SELECT uuid, parent_uuid, name, is_dir, content_hash, file_size FROM file_node WHERE parent_uuid IS NULL ORDER BY is_dir DESC, name ASC"
    };
    let stmt = match parent_uuid {
        Some(pid) => sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            sql,
            vec![sea_orm::Value::String(Some(Box::new(pid.to_owned())))],
        ),
        None => sea_orm::Statement::from_string(sea_orm::DbBackend::Postgres, sql.to_string()),
    };
    let results = match pool.query_all(stmt).await {
        Ok(r) => r,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", e),
            )
        }
    };
    let items: Vec<serde_json::Value> = results
        .iter()
        .filter_map(|r| {
            Some(serde_json::json!({
                "uuid": r.try_get::<String>("", "uuid").ok()?,
                "name": r.try_get::<String>("", "name").ok()?,
                "is_dir": r.try_get::<bool>("", "is_dir").ok()?,
                "parent_uuid": r.try_get::<Option<String>>("", "parent_uuid").ok()?,
                "file_size": r.try_get::<i64>("", "file_size").ok()?,
                "content_hash": r.try_get::<Option<String>>("", "content_hash").ok()?,
            }))
        })
        .collect();
    json_ok(items)
}

// ======================== 上传文件 ========================

async fn api_upload_file(req: HttpRequest, body: web::Bytes) -> impl Responder {
    let perm = match check_auth(&req) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if let Err(e) = require_write(&perm) {
        return e;
    }

    // 解析查询参数: name, parent(可选)
    let query =
        web::Query::<std::collections::HashMap<String, String>>::from_query(req.query_string())
            .unwrap_or_else(|_| web::Query(std::collections::HashMap::new()));
    let name = match query.get("name").filter(|n| !n.is_empty()) {
        Some(n) => n.clone(),
        None => return json_err(actix_web::http::StatusCode::BAD_REQUEST, "缺少 ?name= 参数"),
    };
    let parent_uuid = query.get("parent").filter(|p| !p.is_empty());

    let is_dir = name.ends_with('/');
    let node_name = if is_dir {
        name.trim_end_matches('/')
    } else {
        name.as_str()
    };
    if !valid_node_name(node_name) {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
    }

    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", e),
            )
        }
    };

    if let Err(response) = validate_parent(&conn, parent_uuid.map(String::as_str), None).await {
        return response;
    }
    let node_uuid = Uuid::new_v4().to_string();

    if is_dir {
        let node = FileNode {
            uuid: node_uuid.clone(),
            parent_uuid: parent_uuid.map(|s| s.to_string()),
            name: node_name.to_string(),
            is_dir: true,
            content_hash: None,
            file_size: 0,
        };
        match FileNode::insert(&conn, &node).await {
            Ok(_) => {
                json_ok(serde_json::json!({"uuid": node_uuid, "name": node_name, "is_dir": true}))
            }
            Err(e) => json_err(
                actix_web::http::StatusCode::CONFLICT,
                &format!("创建目录失败: {}", e),
            ),
        }
    } else {
        // 文件: 写入 cacache（直接使用 cacache API 避免 KVStore 的 .expect() panic）
        let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
        let integrity = match cacache::write(cache_dir, &node_uuid, body.as_ref()).await {
            Ok(i) => i,
            Err(e) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("存储失败: {}", e),
                )
            }
        };
        let size = body.len() as i64;

        let node = FileNode {
            uuid: node_uuid.clone(),
            parent_uuid: parent_uuid.map(|s| s.to_string()),
            name: node_name.to_string(),
            is_dir: false,
            content_hash: Some(integrity.to_string()),
            file_size: size,
        };
        match FileNode::insert(&conn, &node).await {
            Ok(_) => json_ok(serde_json::json!({
                "uuid": node_uuid, "name": node_name, "size": size, "hash": integrity.to_string()
            })),
            Err(e) => {
                let _ = cacache::remove(cache_dir, &node_uuid).await;
                json_err(
                    actix_web::http::StatusCode::CONFLICT,
                    &format!("上传失败: {}", e),
                )
            }
        }
    }
}

// ======================== 下载文件 ========================

async fn api_download_file(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    let _perm = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    let uuid = path.into_inner();
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let node = match FileNode::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(nodes) => match nodes.into_iter().next() {
            Some(node) => node,
            None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
        },
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询节点失败: {}", error),
            )
        }
    };
    if node.is_dir {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "不能下载目录");
    }
    let target_uuid = match resolve_symlink_target(&conn, &uuid).await {
        Some(target_uuid) => target_uuid,
        None => {
            return json_err(
                actix_web::http::StatusCode::CONFLICT,
                "拟态链接循环或目标不可用",
            )
        }
    };
    drop(conn);

    let cache_dir = LOCAL_DB.to_str().unwrap_or("Data");
    let data = match cacache::read(cache_dir, &target_uuid).await {
        Ok(data) => data,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::NOT_FOUND,
                &format!("数据未找到: {}", error),
            )
        }
    };
    fn urlenc(s: &str) -> String {
        s.bytes().map(|b| format!("%{:02X}", b)).collect()
    }
    HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "application/octet-stream"))
        .insert_header((
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename*=UTF-8''{}; filename=\"download\"",
                urlenc(&node.name)
            ),
        ))
        .body(data)
}

/// 递归解析拟态链接，返回最终的目标 UUID
async fn resolve_symlink_target(
    conn: &dyn rbatis::executor::Executor,
    uuid: &str,
) -> Option<String> {
    let mut visited = std::collections::HashSet::new();
    let mut current = uuid.to_string();
    loop {
        if !visited.insert(current.clone()) {
            return None;
        }
        let links = FileSymlink::select_by_map(conn, rbs::value! {"uuid": &current})
            .await
            .ok()?;
        match links.into_iter().next() {
            Some(link) => current = link.target_uuid,
            None => return Some(current),
        }
    }
}

// ======================== 更新节点（重命名/移动） ========================

#[derive(serde::Deserialize)]
struct UpdateNodeReq {
    name: Option<String>,
    parent_uuid: Option<String>,
}

async fn api_update_node(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<UpdateNodeReq>,
) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    if let Some(name) = body.name.as_deref() {
        if !valid_node_name(name) {
            return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
        }
    }
    if let Some(parent_uuid) = body.parent_uuid.as_deref() {
        let parent_uuid = if parent_uuid.is_empty() {
            None
        } else {
            Some(parent_uuid)
        };
        if let Err(response) = validate_parent(&conn, parent_uuid, Some(&uuid)).await {
            return response;
        }
        match conn.exec(
            "UPDATE file_node SET name = COALESCE($1, name), parent_uuid = $2, updated_at = NOW() WHERE uuid = $3",
            vec![
                body.name.as_ref().map(|name| rbs::Value::String(name.clone())).unwrap_or(rbs::Value::Null),
                parent_uuid.map(|uuid| rbs::Value::String(uuid.to_owned())).unwrap_or(rbs::Value::Null),
                rbs::Value::String(uuid.clone()),
            ],
        ).await {
            Ok(result) if result.rows_affected > 0 => json_ok(serde_json::json!({"uuid": uuid, "updated": true})),
            Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
            Err(error) => json_err(actix_web::http::StatusCode::CONFLICT, &format!("更新失败: {}", error)),
        }
    } else {
        match conn.exec(
            "UPDATE file_node SET name = COALESCE($1, name), updated_at = NOW() WHERE uuid = $2",
            vec![
                body.name.as_ref().map(|name| rbs::Value::String(name.clone())).unwrap_or(rbs::Value::Null),
                rbs::Value::String(uuid.clone()),
            ],
        ).await {
            Ok(result) if result.rows_affected > 0 => json_ok(serde_json::json!({"uuid": uuid, "updated": true})),
            Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
            Err(error) => json_err(actix_web::http::StatusCode::CONFLICT, &format!("更新失败: {}", error)),
        }
    }
}

// ======================== 覆盖文件内容 ========================

async fn api_overwrite_file(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Bytes,
) -> impl Responder {
    let perm = match check_auth(&req) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if let Err(e) = require_write(&perm) {
        return e;
    }
    let uuid = path.into_inner();

    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", e),
            )
        }
    };

    let nodes = match FileNode::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(nodes) => nodes,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询节点失败: {}", error),
            )
        }
    };
    if nodes.first().map_or(true, |node| node.is_dir) {
        return json_err(actix_web::http::StatusCode::NOT_FOUND, "文件未找到");
    }
    drop(conn);

    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let integrity = match cacache::write(cache_dir, &uuid, body.as_ref()).await {
        Ok(i) => i,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("存储失败: {}", e),
            )
        }
    };
    let size = body.len() as i64;

    // 更新数据库记录
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", e),
            )
        }
    };
    match conn.exec(
        "UPDATE file_node SET content_hash = $1, file_size = $2, updated_at = NOW() WHERE uuid = $3",
        vec![
            rbs::Value::String(integrity.to_string()),
            rbs::Value::I64(size),
            rbs::Value::String(uuid.clone()),
        ],
    ).await {
        Ok(result) if result.rows_affected > 0 => json_ok(serde_json::json!({"uuid": uuid, "size": size, "hash": integrity.to_string()})),
        Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "文件未找到"),
        Err(error) => json_err(actix_web::http::StatusCode::INTERNAL_SERVER_ERROR, &format!("更新失败: {}", error)),
    }
}

// ======================== 移动节点 ========================

#[derive(serde::Deserialize)]
struct MoveNodeReq {
    parent_uuid: String,
    name: Option<String>,
}

async fn api_move_node(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<MoveNodeReq>,
) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let node = match FileNode::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(nodes) => match nodes.into_iter().next() {
            Some(node) => node,
            None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
        },
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询节点失败: {}", error),
            )
        }
    };
    let parent_uuid = if body.parent_uuid.is_empty() {
        None
    } else {
        Some(body.parent_uuid.as_str())
    };
    if let Err(response) = validate_parent(&conn, parent_uuid, Some(&uuid)).await {
        return response;
    }
    if let Some(name) = body.name.as_deref() {
        if !valid_node_name(name) {
            return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
        }
    }
    let parent_value = parent_uuid
        .map(|uuid| rbs::Value::String(uuid.to_owned()))
        .unwrap_or(rbs::Value::Null);
    let name_value = body
        .name
        .as_ref()
        .map(|name| rbs::Value::String(name.clone()))
        .unwrap_or(rbs::Value::String(node.name));
    match conn
        .exec(
            "UPDATE file_node SET parent_uuid = $1, name = $2, updated_at = NOW() WHERE uuid = $3",
            vec![parent_value, name_value, rbs::Value::String(uuid.clone())],
        )
        .await
    {
        Ok(result) if result.rows_affected > 0 => {
            json_ok(serde_json::json!({"moved": uuid, "to": body.parent_uuid}))
        }
        Ok(_) => json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到"),
        Err(error) => json_err(
            actix_web::http::StatusCode::CONFLICT,
            &format!("移动失败: {}", error),
        ),
    }
}

// ======================== 复制节点 ========================

#[derive(serde::Deserialize)]
struct CopyNodeReq {
    parent_uuid: String,
    name: Option<String>,
}

async fn api_copy_node(
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<CopyNodeReq>,
) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    if let Err(response) = validate_parent(
        &conn,
        if body.parent_uuid.is_empty() {
            None
        } else {
            Some(&body.parent_uuid)
        },
        None,
    )
    .await
    {
        return response;
    }
    let src = match FileNode::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(nodes) => match nodes.into_iter().next() {
            Some(node) => node,
            None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "源节点未找到"),
        },
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询失败: {}", error),
            )
        }
    };
    if src.is_dir {
        return json_err(
            actix_web::http::StatusCode::NOT_IMPLEMENTED,
            "目录副本尚未支持",
        );
    }
    let new_name = body
        .name
        .clone()
        .unwrap_or_else(|| format!("{} (副本)", src.name));
    if !valid_node_name(&new_name) {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
    }
    let new_uuid = Uuid::new_v4().to_string();
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let source_uuid = match resolve_symlink_target(&conn, &uuid).await {
        Some(source_uuid) => source_uuid,
        None => {
            return json_err(
                actix_web::http::StatusCode::CONFLICT,
                "拟态链接循环或目标不可用",
            )
        }
    };
    let data = match cacache::read(cache_dir, &source_uuid).await {
        Ok(data) => data,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::NOT_FOUND,
                &format!("源文件内容不存在: {}", error),
            )
        }
    };
    let integrity = match cacache::write(cache_dir, &new_uuid, &data).await {
        Ok(integrity) => integrity,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("复制文件内容失败: {}", error),
            )
        }
    };
    let new_node = FileNode {
        uuid: new_uuid.clone(),
        parent_uuid: if body.parent_uuid.is_empty() {
            None
        } else {
            Some(body.parent_uuid.clone())
        },
        name: new_name,
        is_dir: false,
        content_hash: Some(integrity.to_string()),
        file_size: data.len() as i64,
    };
    match FileNode::insert(&conn, &new_node).await {
        Ok(_) => json_ok(
            serde_json::json!({"uuid": new_uuid, "copied_from": uuid, "parent": body.parent_uuid}),
        ),
        Err(error) => {
            let _ = cacache::remove(cache_dir, &new_uuid).await;
            json_err(
                actix_web::http::StatusCode::CONFLICT,
                &format!("复制失败: {}", error),
            )
        }
    }
}

// ======================== 批量移动 ========================

#[derive(serde::Deserialize)]
struct BatchMoveReq {
    uuids: Vec<String>,
    target_parent: String,
}

async fn api_batch_move(req: HttpRequest, body: web::Json<BatchMoveReq>) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let parent_uuid = if body.target_parent.is_empty() {
        None
    } else {
        Some(body.target_parent.as_str())
    };
    for uuid in &body.uuids {
        if let Err(response) = validate_parent(&conn, parent_uuid, Some(uuid)).await {
            return response;
        }
    }
    let parent_value = parent_uuid
        .map(|uuid| rbs::Value::String(uuid.to_owned()))
        .unwrap_or(rbs::Value::Null);
    let mut moved = Vec::new();
    for uuid in &body.uuids {
        match conn
            .exec(
                "UPDATE file_node SET parent_uuid = $1, updated_at = NOW() WHERE uuid = $2",
                vec![parent_value.clone(), rbs::Value::String(uuid.clone())],
            )
            .await
        {
            Ok(result) if result.rows_affected > 0 => moved.push(uuid.clone()),
            Ok(_) => return json_err(actix_web::http::StatusCode::NOT_FOUND, "待移动节点不存在"),
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::CONFLICT,
                    &format!("批量移动失败: {}", error),
                )
            }
        }
    }
    json_ok(serde_json::json!({"moved": moved, "target": body.target_parent}))
}

// ======================== 批量复制 ========================

#[derive(serde::Deserialize)]
struct BatchCopyReq {
    uuids: Vec<String>,
    target_parent: String,
}

async fn api_batch_copy(req: HttpRequest, body: web::Json<BatchCopyReq>) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let parent_uuid = if body.target_parent.is_empty() {
        None
    } else {
        Some(body.target_parent.as_str())
    };
    if let Err(response) = validate_parent(&conn, parent_uuid, None).await {
        return response;
    }
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let mut copied = Vec::new();
    for uuid in &body.uuids {
        let source = match FileNode::select_by_map(&conn, rbs::value! {"uuid": uuid}).await {
            Ok(nodes) => match nodes.into_iter().next() {
                Some(source) => source,
                None => return json_err(actix_web::http::StatusCode::NOT_FOUND, "源节点未找到"),
            },
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("查询源节点失败: {}", error),
                )
            }
        };
        if source.is_dir {
            return json_err(
                actix_web::http::StatusCode::NOT_IMPLEMENTED,
                "目录副本尚未支持",
            );
        }
        let source_uuid = match resolve_symlink_target(&conn, uuid).await {
            Some(source_uuid) => source_uuid,
            None => {
                return json_err(
                    actix_web::http::StatusCode::CONFLICT,
                    "拟态链接循环或目标不可用",
                )
            }
        };
        let data = match cacache::read(cache_dir, &source_uuid).await {
            Ok(data) => data,
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::NOT_FOUND,
                    &format!("源文件内容不存在: {}", error),
                )
            }
        };
        let new_uuid = Uuid::new_v4().to_string();
        let integrity = match cacache::write(cache_dir, &new_uuid, &data).await {
            Ok(integrity) => integrity,
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("复制文件内容失败: {}", error),
                )
            }
        };
        let node = FileNode {
            uuid: new_uuid.clone(),
            parent_uuid: parent_uuid.map(str::to_owned),
            name: format!("{} (副本)", source.name),
            is_dir: false,
            content_hash: Some(integrity.to_string()),
            file_size: data.len() as i64,
        };
        if let Err(error) = FileNode::insert(&conn, &node).await {
            let _ = cacache::remove(cache_dir, &new_uuid).await;
            return json_err(
                actix_web::http::StatusCode::CONFLICT,
                &format!("复制失败: {}", error),
            );
        }
        copied.push(new_uuid);
    }
    json_ok(serde_json::json!({"copied": copied, "target": body.target_parent}))
}

// ======================== 批量删除 ========================

#[derive(serde::Deserialize)]
struct BatchDeleteReq {
    uuids: Vec<String>,
}

async fn api_batch_delete(req: HttpRequest, body: web::Json<BatchDeleteReq>) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    let mut deleted = Vec::new();
    for uuid in &body.uuids {
        let subtree = match collect_subtree_uuids(&conn, uuid).await {
            Ok(subtree) => subtree,
            Err(response) => return response,
        };
        let existing = match FileNode::select_by_map(&conn, rbs::value! {"uuid": uuid}).await {
            Ok(existing) => existing,
            Err(error) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("查询节点失败: {}", error),
                )
            }
        };
        if existing.is_empty() {
            continue;
        }
        if let Err(error) = FileNode::delete_by_map(&conn, rbs::value! {"uuid": uuid}).await {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("删除节点失败: {}", error),
            );
        }
        for id in subtree {
            if let Err(error) = cacache::remove(cache_dir, &id).await {
                eprintln!("[AtomDB] cacache 清理警告 ({}): {}", id, error);
            }
        }
        deleted.push(uuid.clone());
    }
    json_ok(serde_json::json!({"deleted": deleted}))
}

// ======================== 删除节点 ========================

async fn api_delete_node(req: HttpRequest, path: web::Path<String>) -> impl Responder {
    let permission = match check_auth(&req) {
        Ok(permission) => permission,
        Err(response) => return response,
    };
    if let Err(response) = require_write(&permission) {
        return response;
    }
    let uuid = path.into_inner();
    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", error),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", error),
            )
        }
    };
    let subtree = match collect_subtree_uuids(&conn, &uuid).await {
        Ok(subtree) => subtree,
        Err(response) => return response,
    };
    let existing = match FileNode::select_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        Ok(existing) => existing,
        Err(error) => {
            return json_err(
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                &format!("查询节点失败: {}", error),
            )
        }
    };
    if existing.is_empty() {
        return json_err(actix_web::http::StatusCode::NOT_FOUND, "节点未找到");
    }
    if let Err(error) = FileNode::delete_by_map(&conn, rbs::value! {"uuid": &uuid}).await {
        return json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("删除节点失败: {}", error),
        );
    }
    drop(conn);

    let cache_dir = Static::LOCAL_DB.to_str().unwrap_or("Data");
    for id in subtree {
        if let Err(error) = cacache::remove(cache_dir, &id).await {
            eprintln!("[AtomDB] cacache 清理警告 ({}): {}", id, error);
        }
    }
    json_ok(serde_json::json!({"deleted": uuid}))
}

// ======================== 创建拟态链接 ========================

#[derive(serde::Deserialize)]
struct CreateSymlinkReq {
    name: String,
    target_uuid: String,
    parent_uuid: Option<String>,
}

async fn api_create_symlink(req: HttpRequest, body: web::Json<CreateSymlinkReq>) -> impl Responder {
    let perm = match check_auth(&req) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if let Err(e) = require_write(&perm) {
        return e;
    }

    let rb = match get_vfs_db().await {
        Ok(rb) => rb,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("DB 错误: {}", e),
            )
        }
    };
    let conn = match rb.acquire().await {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
                &format!("连接失败: {}", e),
            )
        }
    };

    if !valid_node_name(&body.name) {
        return json_err(actix_web::http::StatusCode::BAD_REQUEST, "文件名无效");
    }
    let targets =
        match FileNode::select_by_map(&conn, rbs::value! {"uuid": &body.target_uuid}).await {
            Ok(t) => t,
            Err(e) => {
                return json_err(
                    actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("查询失败: {}", e),
                )
            }
        };
    if targets.is_empty() {
        return json_err(actix_web::http::StatusCode::NOT_FOUND, "目标节点不存在");
    }

    if let Err(response) = validate_parent(&conn, body.parent_uuid.as_deref(), None).await {
        return response;
    }
    let sym_uuid = Uuid::new_v4().to_string();
    let node = FileNode {
        uuid: sym_uuid.clone(),
        parent_uuid: body.parent_uuid.clone(),
        name: body.name.clone(),
        is_dir: false,
        content_hash: None,
        file_size: 0,
    };
    let link = FileSymlink {
        uuid: sym_uuid.clone(),
        target_uuid: body.target_uuid.clone(),
    };

    if let Err(e) = FileNode::insert(&conn, &node).await {
        return json_err(
            actix_web::http::StatusCode::CONFLICT,
            &format!("创建节点失败: {}", e),
        );
    }
    if let Err(error) = FileSymlink::insert(&conn, &link).await {
        let _ = FileNode::delete_by_map(&conn, rbs::value! {"uuid": &sym_uuid}).await;
        return json_err(
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
            &format!("创建链接失败: {}", error),
        );
    }

    json_ok(serde_json::json!({
        "uuid": sym_uuid, "name": body.name, "symlink": true, "target_uuid": body.target_uuid
    }))
}

#[cfg(test)]
mod tests {
    use super::{permission_from_key, revoke_session_tokens, AccessToken, AuthError, Permission};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn auth_rejects_missing_or_unknown_tokens() {
        let tokens = HashMap::new();
        let now = Instant::now();
        assert_eq!(
            permission_from_key("", &tokens, now),
            Err(AuthError::MissingKey)
        );
        assert_eq!(
            permission_from_key("unknown", &tokens, now),
            Err(AuthError::InvalidToken)
        );
    }

    #[test]
    fn auth_checks_permission_and_expiration() {
        let now = Instant::now();
        let mut tokens = HashMap::new();
        tokens.insert(
            "read-token".to_string(),
            AccessToken {
                permission: Permission::Read,
                session_id: "session".to_string(),
                expires_at: now + Duration::from_secs(60),
            },
        );
        tokens.insert(
            "expired-token".to_string(),
            AccessToken {
                permission: Permission::Write,
                session_id: "session".to_string(),
                expires_at: now,
            },
        );
        assert_eq!(
            permission_from_key("read-token", &tokens, now),
            Ok(Permission::Read)
        );
        assert_eq!(
            permission_from_key("expired-token", &tokens, now),
            Err(AuthError::InvalidToken)
        );
    }

    #[test]
    fn logout_revokes_all_tokens_for_one_session() {
        let mut tokens = HashMap::from([
            (
                "read".to_string(),
                AccessToken {
                    permission: Permission::Read,
                    session_id: "first".to_string(),
                    expires_at: Instant::now() + Duration::from_secs(60),
                },
            ),
            (
                "write".to_string(),
                AccessToken {
                    permission: Permission::Write,
                    session_id: "first".to_string(),
                    expires_at: Instant::now() + Duration::from_secs(60),
                },
            ),
            (
                "other".to_string(),
                AccessToken {
                    permission: Permission::Read,
                    session_id: "second".to_string(),
                    expires_at: Instant::now() + Duration::from_secs(60),
                },
            ),
        ]);
        revoke_session_tokens(&mut tokens, "first");
        assert_eq!(tokens.len(), 1);
        assert!(tokens.contains_key("other"));
    }
}
