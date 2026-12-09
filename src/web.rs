// Web 页面与 JSON API。
//
// 页面直接由插件进程托管（浏览器打开 http://127.0.0.1:56756/ ），
// 不依赖 NPA 主体页面；主体侧只负责把 /plugins/mail/mcp 代理给 Agent。
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::app::AppState;
use crate::mcp;
use crate::service;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const STYLE_CSS: &str = include_str!("../assets/style.css");

/// 搭 Web + API + MCP 路由。
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/api/state", get(api_state))
        .route("/api/settings", get(api_settings).post(api_update_settings))
        .route("/api/accounts", post(api_upsert_account))
        .route(
            "/api/accounts/{id}",
            axum::routing::delete(api_delete_account),
        )
        .route("/api/accounts/{id}/folders", get(api_folders))
        .route("/api/accounts/{id}/messages", get(api_messages))
        .route("/api/accounts/{id}/message", get(api_message))
        .route("/api/accounts/{id}/attachment", get(api_attachment))
        .route("/api/send", post(api_send))
        .route("/api/mark", post(api_mark))
        .route("/api/sync", post(api_sync))
        .route("/api/events", get(api_events))
        .merge(mcp::routes())
        .with_state(state)
}

async fn index() -> Response {
    html(INDEX_HTML)
}

async fn app_js() -> Response {
    js(APP_JS)
}

async fn style_css() -> Response {
    css(STYLE_CSS)
}

fn html(body: &str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}

fn js(body: &str) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        body.to_string(),
    )
        .into_response()
}

fn css(body: &str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}

/// 页面与 API 的总体状态。
async fn api_state(State(state): State<Arc<AppState>>) -> Response {
    let accounts = service::list_account_views(&state).await;
    let settings = state.settings.read().await.clone();
    let counts = {
        let store = state.store.lock().await;
        let mut map: HashMap<String, (i64, i64)> = HashMap::new();
        for account in &accounts {
            for (folder, total, unread) in store.counts_by_folder(&account.id).unwrap_or_default() {
                map.insert(format!("{}:{}", account.id, folder), (total, unread));
            }
        }
        map
    };
    let body = json!({
        "id": crate::PLUGIN_ID,
        "name": crate::PLUGIN_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": state.uptime_secs(),
        "accounts": accounts,
        "settings": settings,
        "counts": counts,
    });
    mcp::json_response(StatusCode::OK, &body, None)
}

/// 读取当前参数（Web 页面的设置面板用）。
async fn api_settings(State(state): State<Arc<AppState>>) -> Response {
    let settings = state.settings.read().await.clone();
    mcp::json_response(StatusCode::OK, &json!({"settings": settings}), None)
}

/// 修改参数：轮询间隔、通知显示时长、通知开关等。改完立刻生效，不用重启插件。
async fn api_update_settings(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let patch: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("参数不对: {e}")),
    };
    // 只认白名单里的键，避免前端传脏字段把别的参数写坏。
    match state.update_settings_json(&patch).await {
        Ok(settings) => mcp::json_response(StatusCode::OK, &json!({"settings": settings}), None),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// 新增 / 修改账号。
async fn api_upsert_account(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let input: service::AccountInput = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("参数不对: {e}")),
    };
    match service::upsert_account(&state, input).await {
        Ok(view) => mcp::json_response(StatusCode::OK, &json!({"account": view}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 删除账号。
async fn api_delete_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match service::remove_account(&state, &id).await {
        Ok(()) => mcp::json_response(StatusCode::OK, &json!({"ok": true}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 文件夹列表。
async fn api_folders(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match service::folders(&state, &id).await {
        Ok(folders) => mcp::json_response(StatusCode::OK, &json!({"folders": folders}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 邮件列表。
#[derive(Debug, Deserialize)]
struct ListQuery {
    #[serde(default)]
    folder: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    unread_only: Option<bool>,
    #[serde(default)]
    search: Option<String>,
}

async fn api_messages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Response {
    let folder = if q.folder.trim().is_empty() {
        "INBOX".to_string()
    } else {
        q.folder.trim().to_string()
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    match service::list_messages(
        &state,
        &id,
        &folder,
        limit,
        offset,
        q.unread_only.unwrap_or(false),
        q.search.as_deref(),
    )
    .await
    {
        Ok(messages) => mcp::json_response(StatusCode::OK, &json!({"messages": messages}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 单封邮件。
#[derive(Debug, Deserialize)]
struct MessageQuery {
    #[serde(default)]
    folder: String,
    uid: i64,
}

async fn api_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<MessageQuery>,
) -> Response {
    let folder = if q.folder.trim().is_empty() {
        "INBOX".to_string()
    } else {
        q.folder.trim().to_string()
    };
    match service::get_message(&state, &id, &folder, q.uid).await {
        Ok(message) => mcp::json_response(StatusCode::OK, &json!({"message": message}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 附件内容：浏览器新标签打开就是预览（inline），带 download=1 则是下载。
#[derive(Debug, Deserialize)]
struct AttachmentQuery {
    #[serde(default)]
    folder: String,
    uid: i64,
    idx: usize,
    #[serde(default)]
    download: Option<bool>,
}

async fn api_attachment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<AttachmentQuery>,
) -> Response {
    let folder = if q.folder.trim().is_empty() {
        "INBOX".to_string()
    } else {
        q.folder.trim().to_string()
    };
    match service::attachment_bytes(&state, &id, &folder, q.uid, q.idx).await {
        Ok(Some((meta, data))) => {
            let disposition = if q.download.unwrap_or(false) {
                "attachment"
            } else {
                "inline"
            };
            let header_value = format!(
                "{disposition}; {}",
                crate::mime::content_disposition_filename(&meta.name)
            );
            let mut response = (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, meta.mime.clone()),
                    (header::CONTENT_DISPOSITION, header_value),
                    (header::CACHE_CONTROL, "private, max-age=600".to_string()),
                    (
                        axum::http::HeaderName::from_static("x-content-type-options"),
                        "nosniff".to_string(),
                    ),
                ],
                data,
            )
                .into_response();
            // 让浏览器能拿到文件名与类型
            response.headers_mut().insert(
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&meta.size.to_string())
                    .unwrap_or(HeaderValue::from_static("0")),
            );
            response
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "附件不存在"),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 发信。
async fn api_send(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: service::SendRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("参数不对: {e}")),
    };
    match service::send(&state, req).await {
        Ok(outcome) => mcp::json_response(
            StatusCode::OK,
            &json!({"sent": true, "response": outcome.response, "transport": outcome.transport}),
            None,
        ),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 标记已读/星标。
#[derive(Debug, Deserialize)]
struct MarkRequest {
    account_id: String,
    #[serde(default)]
    folder: String,
    uid: i64,
    #[serde(default)]
    read: Option<bool>,
    #[serde(default)]
    flagged: Option<bool>,
}

async fn api_mark(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: MarkRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("参数不对: {e}")),
    };
    let folder = if req.folder.trim().is_empty() {
        "INBOX".to_string()
    } else {
        req.folder.trim().to_string()
    };
    match service::set_flags(
        &state,
        &req.account_id,
        &folder,
        req.uid,
        req.read,
        req.flagged,
    )
    .await
    {
        Ok(()) => mcp::json_response(StatusCode::OK, &json!({"ok": true}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// 立即同步。
#[derive(Debug, Deserialize)]
struct SyncRequest {
    account_id: String,
    #[serde(default)]
    folder: String,
}

async fn api_sync(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: SyncRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("参数不对: {e}")),
    };
    let folder = if req.folder.trim().is_empty() {
        "INBOX".to_string()
    } else {
        req.folder.trim().to_string()
    };
    match service::sync_account(&state, &req.account_id, &folder).await {
        Ok(report) => mcp::json_response(StatusCode::OK, &json!({"report": report}), None),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// SSE 事件流：新邮件到达时页面自动刷新。
async fn api_events(State(state): State<Arc<AppState>>) -> Response {
    let rx = state.events.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match tokio::time::timeout(Duration::from_secs(25), rx.recv()).await {
                Ok(Ok(event)) => {
                    let data = format!(
                        "data: {}\n\n",
                        serde_json::to_string(&event).unwrap_or_default()
                    );
                    return Some((Ok::<Bytes, std::io::Error>(Bytes::from(data)), rx));
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(_)) => return None,
                Err(_) => {
                    // 心跳，避免代理层把空闲连接掐掉。
                    return Some((Ok(Bytes::from_static(b": ping\n\n")), rx));
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn error(status: StatusCode, message: &str) -> Response {
    mcp::json_response(
        status,
        &json!({"error": message}),
        Some(HeaderValue::from_static("no-store")),
    )
}
