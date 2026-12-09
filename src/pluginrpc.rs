// NPA 插件模式：stdin/stdout 上的 JSON-RPC 帧。
//
// 协议对端：internal/plugin（Content-Length 帧；plugin.initialize 握手；
// plugin.settings.describe / get / apply；plugin.health / plugin.shutdown）。
//
// 同一个插件进程还会开一个本地 HTTP 服务（src/web.rs），既托管 Web 页面，
// 也把工具面以 MCP 暴露给 NPA 主体代理（/plugins/mail/mcp）。
use crate::app::{AppState, Settings};
use crate::tools;
use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// 插件信息（对应 core 的 internal/plugin.Info）。
pub fn info(settings: &Settings) -> Value {
    json!({
        "id": crate::PLUGIN_ID,
        "name": crate::PLUGIN_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": "1",
        "capabilities": tools::tools().iter().map(|t| format!("mail.{}", t.name)).collect::<Vec<_>>(),
        "permission": "core.file",
        "settings": settings_spec(),
        // 槽位自注册：core 靠这段声明知道「这个插件占哪个槽位、叫什么、
        // 提供哪些能力、HTTP 在哪个端口」。core 不为每个插件硬编码槽位表。
        "slot": {
            "name": "mail",
            "title": "邮箱",
            "capabilities": ["mail"],
            "http_port": settings.http_port,
            "http_exposure": "auto",
            "has_mcp": true,
            "mcp_tls": false,
        },
        "mcp": {
            "endpoint": format!("http://127.0.0.1:{}/mcp", settings.http_port),
            "tls": false,
            "tools": tools::tools().iter().map(|t| t.name).collect::<Vec<_>>(),
        },
    })
}

/// 参数声明（对应 core 的 internal/plugin.SettingSpec）。
pub fn settings_spec() -> Vec<Value> {
    vec![
        json!({
            "key": "poll_interval_secs",
            "label": "收信轮询间隔（秒）",
            "type": "number",
            "default": "60",
            "description": "多久从 IMAP 服务器拉一次新邮件。10–3600 秒。",
            "setting": "plugin.mail.poll_interval_secs",
        }),
        json!({
            "key": "notify_enabled",
            "label": "新邮件系统通知",
            "type": "bool",
            "default": "true",
            "description": "收到新邮件时弹系统通知，点击通知直接跳到这封邮件。",
            "setting": "plugin.mail.notify_enabled",
        }),
        json!({
            "key": "notify_timeout_secs",
            "label": "通知显示时长（秒）",
            "type": "number",
            "default": "3600",
            "description": "系统通知保留多久可以被点击（用户晚点再点通知也能跳回邮件）。30–86400 秒。",
            "setting": "plugin.mail.notify_timeout_secs",
        }),
        json!({
            "key": "page_size",
            "label": "列表每页条数",
            "type": "number",
            "default": "50",
            "description": "Web 页面与 Agent 工具默认返回多少封邮件。",
            "setting": "plugin.mail.page_size",
        }),
        json!({
            "key": "allow_lan",
            "label": "允许局域网访问",
            "type": "bool",
            "default": "false",
            "description": "开启后 Web 页面监听 0.0.0.0，同网段可直接访问；默认只监听本机回环。",
            "setting": "plugin.mail.allow_lan",
        }),
        json!({
            "key": "load_remote_images",
            "label": "加载远程图片",
            "type": "bool",
            "default": "false",
            "description": "邮件正文里的远程图片默认不加载（防追踪）。",
            "setting": "plugin.mail.load_remote_images",
        }),
        json!({
            "key": "http_port",
            "label": "Web 页面端口",
            "type": "number",
            "default": crate::DEFAULT_HTTP_PORT.to_string(),
            "description": "插件自己的 Web 页面与 MCP 端点端口。改动需要重启插件。",
            "setting": "plugin.mail.http_port",
        }),
    ]
}

/// 插件模式主循环。
///
/// 参数只有一个真相：`AppState.settings`。NPA 设置页下发参数和 Web 页面改参数，
/// 都落到同一份 `settings` 上并写回磁盘。
pub async fn run(state: std::sync::Arc<AppState>) -> Result<()> {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut out = tokio::io::stdout();
    loop {
        let frame = match read_frame(&mut reader).await {
            Some(f) => f,
            None => return Ok(()), // EOF：NPA 关了管道
        };
        let req: Value = match serde_json::from_str(&frame) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "收到无法解析的帧");
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));
        let resp = match dispatch(state.clone(), method, &params).await {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err(e) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":e.to_string()}})
            }
        };
        write_frame(&mut out, &resp).await?;
        if method == "plugin.shutdown" {
            return Ok(());
        }
    }
}

/// 方法分发。
pub async fn dispatch(
    state: std::sync::Arc<AppState>,
    method: &str,
    params: &Value,
) -> Result<Value> {
    match method {
        "plugin.initialize" => {
            let settings = state.settings.read().await.clone();
            Ok(info(&settings))
        }
        "plugin.health" => Ok(json!({"ok": true, "id": crate::PLUGIN_ID})),
        "plugin.shutdown" => Ok(json!({"ok": true})),
        "plugin.settings.describe" => Ok(json!({"settings": settings_spec()})),
        "plugin.settings.get" => {
            let settings = state.settings.read().await.clone();
            Ok(json!({"values": settings.values()}))
        }
        "plugin.settings.apply" => {
            let values = params.get("values").cloned().unwrap_or(json!({}));
            let mut map = std::collections::BTreeMap::new();
            if let Some(obj) = values.as_object() {
                for (k, v) in obj {
                    let s = match v {
                        Value::String(s) => s.clone(),
                        Value::Bool(b) => b.to_string(),
                        Value::Number(n) => n.to_string(),
                        _ => continue,
                    };
                    map.insert(k.clone(), s);
                }
            }
            let updated = state.update_settings(&map).await?;
            Ok(json!({"ok": true, "values": updated.values()}))
        }
        other => {
            // 工具方法（mail.*）直接转给工具层。
            if let Some(tool) = other.strip_prefix("mail.") {
                if tools::find(tool).is_none() {
                    anyhow::bail!("没有这个工具: {tool}");
                }
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| params.clone());
                return tools::call(tool, args).await;
            }
            anyhow::bail!("没有这个方法: {other}")
        }
    }
}

/// 读一帧：`Content-Length: N\r\n\r\n` + JSON 正文。
async fn read_frame<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Option<String> {
    let mut length: Option<usize> = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).await.ok()? == 0 {
            return None;
        }
        let header = header.trim();
        if header.is_empty() {
            if let Some(n) = length {
                let mut body = vec![0u8; n];
                reader.read_exact(&mut body).await.ok()?;
                return Some(String::from_utf8_lossy(&body).into_owned());
            }
            continue;
        }
        if let Some(v) = header
            .split_once(':')
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse().ok())
        {
            length = Some(v);
        }
    }
}

/// 写一帧。
async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(out: &mut W, value: &Value) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    out.write_all(format!("Content-Length: {}\r\n\r\n", data.len()).as_bytes())
        .await?;
    out.write_all(&data).await?;
    out.flush().await?;
    Ok(())
}
