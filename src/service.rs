// 业务层：账号、收信、发信、标记。Web API 与 MCP 工具都调这里，保证行为一致。
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use crate::app::{AppState, ServerEvent};
use crate::config::{self, Account, TlsMode};
use crate::imap::ImapSession;
use crate::mime::{self, AttachmentMeta};
use crate::smtp::{self, SendOutcome};
use crate::store::CachedMessage;

/// 账号视图（给浏览器看，不含密码）。
#[derive(Clone, Debug, Serialize)]
pub struct AccountView {
    pub id: String,
    pub email: String,
    pub name: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: String,
    pub imap_user: String,
    pub imap_server_name: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: String,
    pub smtp_user: String,
    pub smtp_server_name: String,
    pub notify: bool,
    pub has_imap_password: bool,
    pub has_smtp_password: bool,
}

/// 新增/修改账号的表单。
#[derive(Clone, Debug, Deserialize)]
pub struct AccountInput {
    #[serde(default)]
    pub id: Option<String>,
    pub email: String,
    #[serde(default)]
    pub name: String,
    pub imap_host: String,
    pub imap_port: u16,
    #[serde(default = "default_implicit")]
    pub imap_tls: String,
    #[serde(default)]
    pub imap_user: String,
    /// 证书校验域名（CNAME 接入时填真实域名）；空 = 用上面的主机名。
    #[serde(default)]
    pub imap_server_name: String,
    #[serde(default)]
    pub imap_password: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    #[serde(default = "default_implicit")]
    pub smtp_tls: String,
    #[serde(default)]
    pub smtp_user: String,
    /// 证书校验域名（CNAME 接入时填真实域名）；空 = 用上面的主机名。
    #[serde(default)]
    pub smtp_server_name: String,
    #[serde(default)]
    pub smtp_password: String,
    #[serde(default = "default_true")]
    pub notify: bool,
}

fn default_implicit() -> String {
    "implicit".to_string()
}

fn default_true() -> bool {
    true
}

/// 邮件详情视图。
#[derive(Clone, Debug, Serialize)]
pub struct MessageView {
    pub account_id: String,
    pub folder: String,
    pub uid: i64,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub date: i64,
    pub snippet: String,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<AttachmentView>,
    pub read: bool,
    pub flagged: bool,
}

/// 附件视图（给 Web UI / MCP 用）。
#[derive(Clone, Debug, Serialize)]
pub struct AttachmentView {
    pub idx: usize,
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub inline: bool,
    pub cid: Option<String>,
    /// 浏览器能不能直接渲染（新标签打开就是预览）。
    pub previewable: bool,
    /// 预览地址（新标签打开）。
    pub url: String,
    /// 下载地址（强制下载）。
    pub download_url: String,
}

/// 拼出附件的 HTTP 地址（相对路径，页面与接口同源）。
fn attachment_urls(
    account_id: &str,
    folder: &str,
    uid: i64,
    idx: usize,
    _http_port: u16,
) -> (String, String) {
    let base = format!(
        "/api/accounts/{account_id}/attachment?folder={folder}&uid={uid}&idx={idx}",
        folder = urlencode(folder),
    );
    (base.clone(), format!("{base}&download=true"))
}

/// 极简 URL 编码（只处理路径/查询里必须转义的字符）。
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 由附件元信息 + 账号/位置拼出视图。
fn attachment_view(
    account_id: &str,
    folder: &str,
    uid: i64,
    meta: &AttachmentMeta,
    http_port: u16,
) -> AttachmentView {
    let (url, download_url) = attachment_urls(account_id, folder, uid, meta.idx, http_port);
    AttachmentView {
        idx: meta.idx,
        name: meta.name.clone(),
        mime: meta.mime.clone(),
        size: meta.size,
        inline: meta.inline,
        cid: meta.cid.clone(),
        previewable: mime::is_previewable(&meta.mime),
        url,
        download_url,
    }
}

/// 发信请求。
#[derive(Clone, Debug, Deserialize)]
pub struct SendRequest {
    pub account_id: String,
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub html: Option<String>,
}

/// 同步结果。
#[derive(Clone, Debug, Serialize)]
pub struct SyncReport {
    pub account_id: String,
    pub folder: String,
    pub new_count: usize,
    pub total: usize,
    pub checked_at: i64,
}

/// 账号视图。
pub fn account_view(account: &Account, secrets: &config::AccountSecrets) -> AccountView {
    AccountView {
        id: account.id.clone(),
        email: account.email.clone(),
        name: account.name.clone(),
        imap_host: account.imap.host.clone(),
        imap_port: account.imap.port,
        imap_tls: account.imap.tls.as_str().to_string(),
        imap_user: account.imap.username.clone(),
        imap_server_name: account.imap.server_name.clone(),
        smtp_host: account.smtp.host.clone(),
        smtp_port: account.smtp.port,
        smtp_tls: account.smtp.tls.as_str().to_string(),
        smtp_user: account.smtp.username.clone(),
        smtp_server_name: account.smtp.server_name.clone(),
        notify: account.notify,
        has_imap_password: !secrets.imap_password.is_empty(),
        has_smtp_password: !secrets.smtp_password.is_empty(),
    }
}

/// 列出账号视图。
pub async fn list_account_views(state: &Arc<AppState>) -> Vec<AccountView> {
    let accounts = state.accounts().await;
    let secrets = state.secrets.read().await;
    accounts
        .iter()
        .map(|a| account_view(a, &secrets.get(&a.id)))
        .collect()
}

/// 新增或更新账号。
pub async fn upsert_account(state: &Arc<AppState>, input: AccountInput) -> Result<AccountView> {
    if !mime::is_valid_email(&input.email) {
        anyhow::bail!("邮箱地址不合法: {}", input.email);
    }
    if input.imap_host.trim().is_empty() || input.smtp_host.trim().is_empty() {
        anyhow::bail!("IMAP 与 SMTP 服务器地址都要填");
    }
    let imap_tls = TlsMode::parse(&input.imap_tls).ok_or_else(|| anyhow!("IMAP 加密方式不合法"))?;
    let smtp_tls = TlsMode::parse(&input.smtp_tls).ok_or_else(|| anyhow!("SMTP 加密方式不合法"))?;

    // 邮箱已存在时沿用原 id（避免重复添加同一邮箱）
    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => match state.account_by_email(&input.email).await {
            Some(existing) => existing.id,
            None => config::new_account_id(),
        },
    };

    let account = Account {
        id: id.clone(),
        email: input.email.trim().to_string(),
        name: input.name.trim().to_string(),
        imap: config::ServerConfig {
            host: input.imap_host.trim().to_string(),
            port: input.imap_port,
            tls: imap_tls,
            username: input.imap_user.trim().to_string(),
            server_name: input.imap_server_name.trim().to_string(),
        },
        smtp: config::ServerConfig {
            host: input.smtp_host.trim().to_string(),
            port: input.smtp_port,
            tls: smtp_tls,
            username: input.smtp_user.trim().to_string(),
            server_name: input.smtp_server_name.trim().to_string(),
        },
        notify: input.notify,
        inbox: "INBOX".to_string(),
    };

    let imap_password = if input.imap_password.is_empty() {
        None
    } else {
        Some(input.imap_password.clone())
    };
    let smtp_password = if input.smtp_password.is_empty() {
        None
    } else {
        Some(input.smtp_password.clone())
    };

    state
        .upsert_account(account, imap_password, smtp_password)
        .await?;
    let secrets = state.secrets.read().await;
    let account = state.account(&id).await?;
    Ok(account_view(&account, &secrets.get(&id)))
}

/// 删除账号。
pub async fn remove_account(state: &Arc<AppState>, account_id: &str) -> Result<()> {
    state.remove_account(account_id).await
}

/// 连上某个账号的 IMAP。
async fn imap_session(state: &Arc<AppState>, account: &Account) -> Result<ImapSession> {
    let secrets = state.passwords(&account.id).await;
    if secrets.imap_password.is_empty() {
        anyhow::bail!("账号 {} 没有配置 IMAP 密码", account.email);
    }
    let username = account.imap.effective_username(&account.email);
    ImapSession::connect(&account.imap, &username, &secrets.imap_password).await
}

/// 列文件夹（连不上服务器时退回上次缓存）。
pub async fn folders(state: &Arc<AppState>, account_id: &str) -> Result<Vec<String>> {
    let account = state.account(account_id).await?;
    let mut session = match imap_session(state, &account).await {
        Ok(s) => s,
        Err(_e) => {
            // 离线：给出缓存里出现过的文件夹
            let store = state.store.lock().await;
            let counts = store.counts_by_folder(account_id)?;
            let mut names: Vec<String> = counts.into_iter().map(|(f, _, _)| f).collect();
            if names.is_empty() {
                names.push(account.inbox.clone());
            }
            names.sort();
            return Ok(names);
        }
    };
    let result = session.folders().await;
    session.logout().await;
    let mut names = result?;
    if !names.iter().any(|n| n.eq_ignore_ascii_case("INBOX")) {
        names.insert(0, "INBOX".to_string());
    }
    Ok(names)
}

/// 列出邮件（先看缓存，缓存没有就同步一次）。
pub async fn list_messages(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
    limit: usize,
    offset: usize,
    unread_only: bool,
    search: Option<&str>,
) -> Result<Vec<CachedMessage>> {
    let cached = {
        let store = state.store.lock().await;
        store.list(account_id, folder, limit, offset, unread_only, search)?
    };
    if cached.is_empty() && offset == 0 {
        let _ = sync_account(state, account_id, folder).await;
        let store = state.store.lock().await;
        return store.list(account_id, folder, limit, offset, unread_only, search);
    }
    Ok(cached)
}

/// 取一封邮件正文（缓存没有就去服务器拉）。
pub async fn get_message(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
    uid: i64,
) -> Result<MessageView> {
    let (cached, body) = {
        let store = state.store.lock().await;
        let msg = store.get(account_id, folder, uid)?;
        let body = store.get_body(account_id, folder, uid)?;
        (msg, body)
    };

    // 缓存里记着有附件、但附件表里没有（旧版本缓存）→ 需要回服务器补一次
    let attachment_count = cached.as_ref().map(|m| m.attachments).unwrap_or(0);
    let mut need_refetch_attachments = false;
    {
        let store = state.store.lock().await;
        if attachment_count > 0 && store.list_attachments(account_id, folder, uid)?.is_empty() {
            need_refetch_attachments = true;
        }
    }

    let mut view = match cached {
        Some(m) => MessageView {
            account_id: m.account_id,
            folder: m.folder,
            uid: m.uid,
            subject: m.subject,
            from: if m.from_name.is_empty() {
                m.from_addr.clone()
            } else {
                format!("{} <{}>", m.from_name, m.from_addr)
            },
            to: m.to_addr,
            cc: String::new(),
            date: m.date,
            snippet: m.snippet,
            text: String::new(),
            html: None,
            attachments: Vec::new(),
            read: m.read,
            flagged: m.flagged,
        },
        None => {
            // 缓存没有：从服务器现拉
            let account = state.account(account_id).await?;
            let mut session = imap_session(state, &account).await?;
            session.select(folder).await?;
            let raw = session.fetch_raw(uid as u32).await?;
            session.logout().await;
            let parsed = mime::parse(&raw)?;
            let metas: Vec<mime::AttachmentMeta> =
                parsed.attachments.iter().map(|a| a.meta.clone()).collect();
            let html = parsed.html.as_deref().map(|h| {
                let linked = rewrite_cid_links(h, &cid_index(&metas), account_id, folder, uid);
                mime::sanitize_html(&linked)
            });
            let cached = CachedMessage {
                account_id: account_id.to_string(),
                folder: folder.to_string(),
                uid,
                message_id: parsed.message_id.clone(),
                subject: parsed.subject.clone(),
                from_name: parsed.from_name.clone(),
                from_addr: parsed.from_addr.clone(),
                to_addr: parsed.to.join(", "),
                date: parsed.date,
                snippet: parsed.snippet(),
                has_html: html.is_some(),
                size: raw.len() as i64,
                read: true,
                flagged: false,
                attachments: parsed.attachments.len() as i64,
                received_at: ServerEvent::now(),
            };
            {
                let store = state.store.lock().await;
                store.upsert(&cached)?;
                store.put_body(
                    account_id,
                    folder,
                    uid,
                    &parsed.text,
                    html.as_deref(),
                    &parsed.cc.join(", "),
                )?;
                store.put_attachments(account_id, folder, uid, &parsed.attachments)?;
            }
            MessageView {
                account_id: account_id.to_string(),
                folder: folder.to_string(),
                uid,
                subject: parsed.subject.clone(),
                from: if parsed.from_name.is_empty() {
                    parsed.from_addr.clone()
                } else {
                    format!("{} <{}>", parsed.from_name, parsed.from_addr)
                },
                to: parsed.to.join(", "),
                cc: parsed.cc.join(", "),
                date: parsed.date,
                snippet: parsed.snippet(),
                text: parsed.text.clone(),
                html,
                attachments: Vec::new(),
                read: true,
                flagged: false,
            }
        }
    };

    if let Some((text, html, cc)) = body {
        if !text.is_empty() {
            view.text = text;
        }
        if view.html.is_none() && !html.is_empty() {
            view.html = Some(html);
        }
        if view.cc.is_empty() && !cc.is_empty() {
            view.cc = cc;
        }
    }

    // 附件：缓存里没有（旧缓存或同步时没存下）就去服务器现拉一封
    if view.attachments.is_empty() {
        let stored = {
            let store = state.store.lock().await;
            store.list_attachments(account_id, folder, uid)?
        };
        if !stored.is_empty() {
            let http_port = state.settings.read().await.http_port;
            view.attachments = stored
                .iter()
                .map(|m| attachment_view(account_id, folder, uid, m, http_port))
                .collect();
        }
    }
    // 老缓存：附件表是空的，但邮件头部记着有附件 → 回服务器补一次
    if view.attachments.is_empty() && (need_refetch_attachments || attachment_count > 0) {
        if let Some((metas, raw_html)) = fetch_attachments(state, account_id, folder, uid).await? {
            let http_port = state.settings.read().await.http_port;
            view.attachments = metas
                .iter()
                .map(|m| attachment_view(account_id, folder, uid, m, http_port))
                .collect();
            // 补的时候把正文也换成新解析的版本：
            // 老缓存里的正文是旧净化逻辑存的，cid: 已经被丢掉了，正文里的图是裂的。
            if let Some(raw_html) = raw_html {
                let linked =
                    rewrite_cid_links(&raw_html, &cid_index(&metas), account_id, folder, uid);
                let fresh = mime::sanitize_html(&linked);
                {
                    let store = state.store.lock().await;
                    let _ =
                        store.put_body(account_id, folder, uid, &view.text, Some(&fresh), &view.cc);
                }
                view.html = Some(fresh);
            }
        }
    }
    // 兜底：老缓存里的正文可能还留着 cid:，而附件这时已经能从缓存读到了
    if let Some(html) = view.html.clone() {
        if html.contains("cid:") {
            let metas: Vec<mime::AttachmentMeta> = view
                .attachments
                .iter()
                .map(|a| mime::AttachmentMeta {
                    idx: a.idx,
                    name: a.name.clone(),
                    mime: a.mime.clone(),
                    size: a.size,
                    inline: a.inline,
                    cid: a.cid.clone(),
                })
                .collect();
            view.html = Some(rewrite_cid_links(
                &html,
                &cid_index(&metas),
                account_id,
                folder,
                uid,
            ));
        }
    }
    Ok(view)
}

/// 把正文 HTML 里的 `cid:xxx` 换成附件地址。
///
/// 必须在 HTML 净化**之前**做：ammonia 会丢掉不在白名单里的协议（`cid:` 就属于这种），
/// 净化之后再换就白换了。扫描时按「cid: 后面到分隔符为止」的完整 token 匹配，
/// 避免把 `cid:abc` 错配到 `cid:abc@domain` 上。
fn rewrite_cid_links(
    html: &str,
    cids: &HashMap<String, usize>,
    account_id: &str,
    folder: &str,
    uid: i64,
) -> String {
    if cids.is_empty() {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if html[i..].starts_with("cid:") {
            let start = i + 4;
            let mut j = start;
            while j < bytes.len() {
                let c = bytes[j] as char;
                if c.is_whitespace() || matches!(c, '"' | '\'' | '>' | '<' | ')' | '(') {
                    break;
                }
                j += 1;
            }
            let token = &html[start..j];
            if let Some(idx) = cids.get(token) {
                let (url, _) = attachment_urls(account_id, folder, uid, *idx, 0);
                out.push_str(&url);
                i = j;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 附件列表 → cid → 附件序号。
fn cid_index(attachments: &[mime::AttachmentMeta]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for att in attachments {
        if let Some(cid) = att.cid.as_deref() {
            if !cid.is_empty() {
                map.insert(cid.to_string(), att.idx);
            }
        }
    }
    map
}

/// 从服务器取一封邮件，把附件写进缓存，返回 (附件元信息, 原始 HTML)。
async fn fetch_attachments(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
    uid: i64,
) -> Result<Option<(Vec<mime::AttachmentMeta>, Option<String>)>> {
    let account = state.account(account_id).await?;
    let mut session = imap_session(state, &account).await?;
    session.select(folder).await?;
    let raw = session.fetch_raw(uid as u32).await?;
    session.logout().await;
    let parsed = mime::parse(&raw)?;
    let metas: Vec<mime::AttachmentMeta> =
        parsed.attachments.iter().map(|a| a.meta.clone()).collect();
    {
        let store = state.store.lock().await;
        store.put_attachments(account_id, folder, uid, &parsed.attachments)?;
    }
    Ok(Some((metas, parsed.html.clone())))
}

/// 取一个附件的内容：先查缓存，没有就从服务器现拉整封再解析。
pub async fn attachment_bytes(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
    uid: i64,
    idx: usize,
) -> Result<Option<(AttachmentView, Vec<u8>)>> {
    let cached = {
        let store = state.store.lock().await;
        store.get_attachment(account_id, folder, uid, idx)?
    };
    if let Some((meta, data)) = cached {
        let http_port = state.settings.read().await.http_port;
        return Ok(Some((
            attachment_view(account_id, folder, uid, &meta, http_port),
            data,
        )));
    }

    // 缓存里没有：现拉一封，解析出附件后写回缓存
    let account = state.account(account_id).await?;
    let mut session = imap_session(state, &account).await?;
    session.select(folder).await?;
    let raw = session.fetch_raw(uid as u32).await?;
    session.logout().await;
    let parsed = mime::parse(&raw)?;
    {
        let store = state.store.lock().await;
        store.put_attachments(account_id, folder, uid, &parsed.attachments)?;
    }
    let http_port = state.settings.read().await.http_port;
    Ok(parsed
        .attachments
        .iter()
        .find(|a| a.meta.idx == idx)
        .map(|a| {
            (
                attachment_view(account_id, folder, uid, &a.meta, http_port),
                a.data.clone(),
            )
        }))
}

/// 标记已读/星标。
pub async fn set_flags(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
    uid: i64,
    read: Option<bool>,
    flagged: Option<bool>,
) -> Result<()> {
    {
        let store = state.store.lock().await;
        if let Some(v) = read {
            store.set_flag(account_id, folder, uid, "read", v)?;
        }
        if let Some(v) = flagged {
            store.set_flag(account_id, folder, uid, "flagged", v)?;
        }
    }
    // 服务器侧同步（失败不致命：缓存已是最新）
    if let Ok(account) = state.account(account_id).await {
        if let Ok(mut session) = imap_session(state, &account).await {
            if session.select(folder).await.is_ok() {
                if let Some(v) = read {
                    let _ = session.set_flag(uid as u32, "\\Seen", v).await;
                }
                if let Some(v) = flagged {
                    let _ = session.set_flag(uid as u32, "\\Flagged", v).await;
                }
            }
            session.logout().await;
        }
    }
    Ok(())
}

/// 发送邮件。
pub async fn send(state: &Arc<AppState>, req: SendRequest) -> Result<SendOutcome> {
    let account = state.account(&req.account_id).await?;
    let secrets = state.passwords(&account.id).await;
    if secrets.smtp_password.is_empty() {
        anyhow::bail!("账号 {} 没有配置 SMTP 密码", account.email);
    }
    if req.to.is_empty() {
        anyhow::bail!("收件人不能为空");
    }
    for addr in req.to.iter().chain(req.cc.iter()) {
        if !mime::is_valid_email(addr) {
            anyhow::bail!("收件人地址不合法: {addr}");
        }
    }
    let raw = mime::build(
        Some(account.name.as_str()),
        &account.email,
        &req.to,
        &req.cc,
        &req.subject,
        &req.body,
        req.html.as_deref(),
    )?;
    let username = account.smtp.effective_username(&account.email);
    let outcome = smtp::send(
        &account.smtp,
        &username,
        &secrets.smtp_password,
        &account.email,
        &req.to,
        &raw,
    )
    .await?;
    Ok(outcome)
}

/// 同步一个账号的收件箱。
pub async fn sync_account(
    state: &Arc<AppState>,
    account_id: &str,
    folder: &str,
) -> Result<SyncReport> {
    let account = state.account(account_id).await?;
    let mut session = imap_session(state, &account).await?;
    let folder = if folder.trim().is_empty() {
        account.inbox.clone()
    } else {
        folder.to_string()
    };

    let last_uid_key = format!("last_uid:{}:{folder}", account.id);
    let init_key = format!("init_done:{}:{folder}", account.id);
    let (last_uid, inited) = {
        let store = state.store.lock().await;
        let last = store
            .get_meta(&last_uid_key)?
            .and_then(|v| v.parse::<u32>().ok());
        let init = store.get_meta(&init_key)?.is_some();
        (last, init)
    };

    let headers = session.fetch_headers(&folder, last_uid, 50).await?;

    let mut new_count = 0usize;
    let mut max_uid = last_uid.unwrap_or(0);
    let settings = state.settings.read().await.clone();
    let web_port = settings.http_port;

    for header in &headers {
        // 兜底：已见过的 UID 一律不再当新邮件（防止重复通知）。
        if header.uid <= max_uid {
            continue;
        }
        max_uid = max_uid.max(header.uid);
        let raw = match session.fetch_raw(header.uid).await {
            Ok(r) => r,
            Err(_) => continue,
        };
        let parsed = match mime::parse(&raw) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let html = parsed.html.as_deref().map(|h| {
            // 先把 cid: 换成插件自己的附件地址，再做 HTML 净化：
            // ammonia 会丢掉不在白名单里的协议（cid: 就属于这种），后换就白换了。
            let linked = rewrite_cid_links(
                h,
                &cid_index(
                    &parsed
                        .attachments
                        .iter()
                        .map(|a| a.meta.clone())
                        .collect::<Vec<_>>(),
                ),
                &account.id,
                &folder,
                header.uid as i64,
            );
            mime::sanitize_html(&linked)
        });
        let cached = CachedMessage {
            account_id: account.id.clone(),
            folder: folder.clone(),
            uid: header.uid as i64,
            message_id: parsed.message_id.clone(),
            subject: if parsed.subject.is_empty() {
                header.subject.clone()
            } else {
                parsed.subject.clone()
            },
            from_name: if parsed.from_name.is_empty() {
                header.from_name.clone()
            } else {
                parsed.from_name.clone()
            },
            from_addr: if parsed.from_addr.is_empty() {
                header.from_addr.clone()
            } else {
                parsed.from_addr.clone()
            },
            to_addr: if parsed.to.is_empty() {
                header.to.clone()
            } else {
                parsed.to.join(", ")
            },
            date: if parsed.date > 0 {
                parsed.date
            } else {
                header.date
            },
            snippet: parsed.snippet(),
            has_html: html.is_some(),
            size: if raw.is_empty() {
                header.size as i64
            } else {
                raw.len() as i64
            },
            read: header.seen,
            flagged: header.flagged,
            attachments: parsed.attachments.len() as i64,
            received_at: ServerEvent::now(),
        };
        {
            let store = state.store.lock().await;
            store.upsert(&cached)?;
            store.put_body(
                &account.id,
                &folder,
                header.uid as i64,
                &parsed.text,
                html.as_deref(),
                &parsed.cc.join(", "),
            )?;
            store.put_attachments(&account.id, &folder, header.uid as i64, &parsed.attachments)?;
        }
        new_count += 1;

        if inited {
            let from = if cached.from_name.is_empty() {
                cached.from_addr.clone()
            } else {
                format!("{} <{}>", cached.from_name, cached.from_addr)
            };
            state.emit(ServerEvent::NewMail {
                account_id: account.id.clone(),
                uid: header.uid,
                folder: folder.clone(),
                subject: cached.subject.clone(),
                from: from.clone(),
                at: ServerEvent::now(),
            });
            if settings.notify_enabled && account.notify {
                let url = format!(
                    "http://127.0.0.1:{web_port}/?account={}&folder={}&uid={}",
                    account.id, folder, header.uid
                );
                let notice = crate::notify::MailNotice {
                    title: format!("新邮件 · {}", account.email),
                    body: format!("{from}: {}", cached.subject),
                    url,
                    timeout_secs: settings.notify_timeout_secs,
                };
                if let Err(e) = crate::notify::notify(&notice) {
                    tracing::warn!("系统通知失败: {e}");
                }
            }
        }
    }

    let total = {
        let store = state.store.lock().await;
        store.count(account_id, &folder)?
    };

    {
        let store = state.store.lock().await;
        store.set_meta(&last_uid_key, &max_uid.to_string())?;
        store.set_meta(&init_key, "1")?;
    }

    session.logout().await;

    state.emit(ServerEvent::Synced {
        account_id: account.id.clone(),
        folder: folder.clone(),
        new_count,
        at: ServerEvent::now(),
    });

    Ok(SyncReport {
        account_id: account.id.clone(),
        folder,
        new_count,
        total: total as usize,
        checked_at: ServerEvent::now(),
    })
}

/// 在服务器上搜索（IMAP SEARCH）。
pub async fn search(state: &Arc<AppState>, account_id: &str, criteria: &str) -> Result<Vec<u32>> {
    let account = state.account(account_id).await?;
    let mut session = imap_session(state, &account).await?;
    let result = session.search(criteria).await;
    session.logout().await;
    result.context("IMAP 搜索失败")
}
