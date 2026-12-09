// MCP 工具集：给 Agent 用的收信/发信能力。
use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::app::state;
use crate::service;

/// 一个工具的定义。
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

/// 全部工具。
pub fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "list_accounts",
            description: "列出邮箱插件已配置的邮箱账号（不含密码）。",
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDef {
            name: "folders",
            description: "列出某个邮箱账号的邮件文件夹（IMAP LIST）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string", "description": "账号 ID（list_accounts 可查）"}
                },
                "required": ["account_id"]
            }),
        },
        ToolDef {
            name: "list_messages",
            description: "列出某个文件夹里的邮件（默认按时间倒序，取本地缓存，必要时先同步）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "folder": {"type": "string", "description": "文件夹名，默认 INBOX"},
                    "limit": {"type": "integer", "description": "返回条数，默认 20"},
                    "offset": {"type": "integer", "description": "偏移，默认 0"},
                    "unread_only": {"type": "boolean", "description": "只要未读"},
                    "search": {"type": "string", "description": "本地关键词（主题/发件人/摘要）"}
                },
                "required": ["account_id"]
            }),
        },
        ToolDef {
            name: "get_message",
            description: "读取一封邮件的正文与附件清单。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "folder": {"type": "string"},
                    "uid": {"type": "integer", "description": "邮件 UID（从 list_messages 取）"}
                },
                "required": ["account_id", "uid"]
            }),
        },
        ToolDef {
            name: "get_attachment",
            description: "取一个附件的内容（文本类返回文本，其它返回 base64）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "folder": {"type": "string"},
                    "uid": {"type": "integer", "description": "邮件 UID"},
                    "idx": {"type": "integer", "description": "附件序号（从 get_message 的 attachments 里取）"}
                },
                "required": ["account_id", "uid", "idx"]
            }),
        },
        ToolDef {
            name: "send",
            description: "用指定账号发送邮件（支持纯文本正文或 HTML 正文）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "to": {"type": "array", "items": {"type": "string"}, "description": "收件人"},
                    "cc": {"type": "array", "items": {"type": "string"}},
                    "subject": {"type": "string"},
                    "body": {"type": "string", "description": "纯文本正文"},
                    "html": {"type": "string", "description": "可选 HTML 正文"}
                },
                "required": ["account_id", "to", "subject"]
            }),
        },
        ToolDef {
            name: "sync",
            description: "立即从 IMAP 服务器同步某个账号的收件箱（并对新邮件弹系统通知）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "folder": {"type": "string", "description": "默认 INBOX"}
                },
                "required": ["account_id"]
            }),
        },
        ToolDef {
            name: "search",
            description: "在 IMAP 服务器上搜索（条件如 UNSEEN、FROM someone、关键字）。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "criteria": {"type": "string", "description": "IMAP 搜索条件，默认 UNSEEN"}
                },
                "required": ["account_id"]
            }),
        },
        ToolDef {
            name: "mark",
            description: "给邮件标记已读/未读或加星标。",
            schema: json!({
                "type": "object",
                "properties": {
                    "account_id": {"type": "string"},
                    "folder": {"type": "string"},
                    "uid": {"type": "integer"},
                    "read": {"type": "boolean"},
                    "flagged": {"type": "boolean"}
                },
                "required": ["account_id", "uid"]
            }),
        },
    ]
}

/// 按名字找工具。
pub fn find(name: &str) -> Option<ToolDef> {
    tools().into_iter().find(|t| t.name == name)
}

/// 调用一个工具。
pub async fn call(name: &str, args: Value) -> Result<Value> {
    let state = state()?;
    let account_id = args
        .get("account_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let folder = args
        .get("folder")
        .and_then(|v| v.as_str())
        .unwrap_or("INBOX")
        .trim()
        .to_string();

    match name {
        "list_accounts" => {
            let accounts = service::list_account_views(&state).await;
            Ok(json!({ "accounts": accounts }))
        }
        "folders" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let folders = service::folders(&state, &account_id).await?;
            Ok(json!({ "folders": folders }))
        }
        "list_messages" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 200) as usize;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let unread_only = args
                .get("unread_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let search = args.get("search").and_then(|v| v.as_str());
            let messages = service::list_messages(
                &state,
                &account_id,
                &folder,
                limit,
                offset,
                unread_only,
                search,
            )
            .await?;
            Ok(json!({ "messages": messages }))
        }
        "get_message" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let uid = args
                .get("uid")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("缺少 uid"))?;
            let message = service::get_message(&state, &account_id, &folder, uid).await?;
            Ok(json!({ "message": message }))
        }
        "get_attachment" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let uid = args
                .get("uid")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("缺少 uid"))?;
            let idx = args
                .get("idx")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| anyhow!("缺少 idx"))? as usize;
            let (meta, data) = service::attachment_bytes(&state, &account_id, &folder, uid, idx)
                .await?
                .ok_or_else(|| anyhow!("附件不存在"))?;
            use base64::Engine;
            let is_text = meta.mime.starts_with("text/")
                || meta.mime == "application/json"
                || meta.mime == "application/xml";
            let text = if is_text {
                String::from_utf8_lossy(&data).to_string()
            } else {
                String::new()
            };
            Ok(json!({
                "name": meta.name,
                "mime": meta.mime,
                "size": meta.size,
                "inline": meta.inline,
                "cid": meta.cid,
                "text": text,
                "base64": base64::engine::general_purpose::STANDARD.encode(&data),
            }))
        }
        "send" => {
            let to = string_list(args.get("to"));
            let cc = string_list(args.get("cc"));
            let subject = args
                .get("subject")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let body = args
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let html = args
                .get("html")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let outcome = service::send(
                &state,
                service::SendRequest {
                    account_id,
                    to,
                    cc,
                    subject,
                    body,
                    html,
                },
            )
            .await?;
            Ok(
                json!({ "sent": true, "response": outcome.response, "transport": outcome.transport }),
            )
        }
        "sync" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let report = service::sync_account(&state, &account_id, &folder).await?;
            Ok(json!({ "report": report }))
        }
        "search" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let criteria = args
                .get("criteria")
                .and_then(|v| v.as_str())
                .unwrap_or("UNSEEN")
                .to_string();
            let uids = service::search(&state, &account_id, &criteria).await?;
            Ok(json!({ "criteria": criteria, "uids": uids }))
        }
        "mark" => {
            if account_id.is_empty() {
                anyhow::bail!("缺少 account_id");
            }
            let uid = args
                .get("uid")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("缺少 uid"))?;
            let read = args.get("read").and_then(|v| v.as_bool());
            let flagged = args.get("flagged").and_then(|v| v.as_bool());
            service::set_flags(&state, &account_id, &folder, uid, read, flagged).await?;
            Ok(json!({ "ok": true }))
        }
        other => anyhow::bail!("未知工具: {other}"),
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                Vec::new()
            } else {
                s.split(',').map(|p| p.trim().to_string()).collect()
            }
        }
        _ => Vec::new(),
    }
}
