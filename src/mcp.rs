// 本地 MCP 端点：Streamable HTTP（POST /mcp）。
//
// 插件进程同时提供两条通道：
//   - stdio 插件协议（src/pluginrpc.rs）：core 用来握手、下发设置、探活
//   - 本地 HTTP（src/web.rs）：既托管 Web 页面，也提供 /mcp 给 NPA 主体代理
//
// 刻意不启用 TLS：端点只监听回环，由 NPA 主体代理出去（/plugins/mail/mcp）。
use axum::body::Bytes;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};

use crate::tools;

/// MCP 协议版本（与 NPA 主体协商的版本一致）。
const PROTOCOL_VERSION: &str = "2025-06-18";

/// 把 MCP 路由挂到已有的 Router 上。
pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route("/mcp", post(handle))
}

/// POST /mcp —— MCP Streamable HTTP 的唯一必需方法。
async fn handle(body: Bytes) -> Response {
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"jsonrpc":"2.0","id":Value::Null,
                        "error":{"code":-32700,"message":format!("parse error: {e}")}}),
                None,
            )
        }
    };
    // 批量请求（MCP 允许一次发多个）→ 逐个处理。
    if let Some(items) = req.as_array() {
        let mut out = Vec::new();
        for item in items {
            out.push(handle_one(item).await);
        }
        return json_response(StatusCode::OK, &Value::Array(out), None);
    }
    let resp = handle_one(&req).await;
    // 通知（没有 id）→ 202 Accepted，不带正文。
    if resp.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    json_response(StatusCode::OK, &resp, None)
}

/// 处理一个 JSON-RPC 报文。
async fn handle_one(req: &Value) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));

    match method {
        "initialize" => json!({"jsonrpc":"2.0","id":id,"result":{
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": crate::PLUGIN_NAME, "version": env!("CARGO_PKG_VERSION")},
            "instructions": "NPA 邮箱插件：管理多个邮箱账号、收信读信、写信发信；收到新邮件会弹系统通知，点击跳转 Web 页面。",
        }}),
        "notifications/initialized" | "initialized" => json!({}),
        "ping" => json!({"jsonrpc":"2.0","id":id,"result":{}}),
        "tools/list" => json!({"jsonrpc":"2.0","id":id,"result":{"tools": tool_definitions()}}),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            if tools::find(name).is_none() {
                return json!({"jsonrpc":"2.0","id":id,
                              "error":{"code":-32602,"message":format!("unknown tool: {name}")}});
            }
            match tools::call(name, args).await {
                Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":{
                    "content": [{"type":"text","text": serde_json::to_string_pretty(&result).unwrap_or_default()}],
                    "structuredContent": result,
                    "isError": false,
                }}),
                Err(e) => json!({"jsonrpc":"2.0","id":id,"result":{
                    "content": [{"type":"text","text": e.to_string()}],
                    "isError": true,
                }}),
            }
        }
        _ => json!({"jsonrpc":"2.0","id":id,
                   "error":{"code":-32601,"message":format!("method not found: {method}")}}),
    }
}

/// 工具清单。
fn tool_definitions() -> Vec<Value> {
    tools::tools()
        .into_iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.schema,
            })
        })
        .collect()
}

/// JSON 响应。
pub fn json_response(status: StatusCode, value: &Value, extra: Option<HeaderValue>) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let mut response = (status, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(v) = extra {
        response.headers_mut().insert(header::CACHE_CONTROL, v);
    }
    response
}
