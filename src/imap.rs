// IMAP 客户端（async-imap 0.12 + tokio-rustls）。
//
// 只做插件真正需要的事：列文件夹、列邮件头、按 UID 取正文、标记已读/星标、增量拉取。
// TLS：默认隐式 TLS（993）；STARTTLS（143）当前不支持升级，需要显式改成明文 143 或换 993。
use anyhow::{anyhow, Context, Result};
use async_imap::Session;
use futures_util::StreamExt;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

use crate::config::{ServerConfig, TlsMode};

/// 统一的异步读写流（隐式 TLS 或明文）。
pub enum Stream {
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
    Plain(TcpStream),
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stream::Tls(_) => f.write_str("Stream::Tls"),
            Stream::Plain(_) => f.write_str("Stream::Plain"),
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
            Stream::Plain(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// 邮件头（列表页用）。
#[derive(Clone, Debug, Default)]
pub struct ImapHeader {
    pub uid: u32,
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    pub to: String,
    pub date: i64,
    pub size: u32,
    pub seen: bool,
    pub flagged: bool,
}

/// 建立 TLS 连接（证书校验用 cfg.tls_name()）。
async fn connect_tls(
    cfg: &ServerConfig,
    tcp: TcpStream,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let connector = crate::tls::connector()?;
    let server_name = rustls::pki_types::ServerName::try_from(cfg.tls_name().to_string())
        .map_err(|_| anyhow!("IMAP 服务器名无效: {}", cfg.tls_name()))?;
    let tls = connector
        .connect(server_name, tcp)
        .await
        .with_context(|| format!("IMAP TLS 握手失败: {}", cfg.tls_name()))?;
    Ok(tls)
}

/// IMAP 会话。
///
/// async-imap 的 `Client` 只用来登录，登录成功后拿到 `Session`，
/// 后续命令（select/fetch/store/...）都在 Session 上。
pub struct ImapSession {
    session: Session<Stream>,
}

impl ImapSession {
    /// 连接并登录。
    ///
    /// 三种模式：
    /// - `implicit`：直接 TLS（IMAP 993）
    /// - `starttls`：先明文连 143，发 STARTTLS 后再升级成 TLS
    /// - `none`：明文
    pub async fn connect(cfg: &ServerConfig, username: &str, password: &str) -> Result<Self> {
        let addr = format!("{}:{}", cfg.host, cfg.port);
        let tcp = TcpStream::connect(&addr)
            .await
            .with_context(|| format!("连接 IMAP 服务器失败: {addr}"))?;
        let _ = tcp.set_nodelay(true);

        let client = match cfg.tls {
            TlsMode::Implicit => {
                let tls = connect_tls(cfg, tcp).await?;
                async_imap::Client::new(Stream::Tls(Box::new(tls)))
            }
            TlsMode::None => async_imap::Client::new(Stream::Plain(tcp)),
            TlsMode::Starttls => {
                // STARTTLS：先读欢迎语，再升级连接（升级后服务器不再发欢迎语）。
                let mut client = async_imap::Client::new(Stream::Plain(tcp));
                let greeting = client
                    .read_response()
                    .await
                    .map_err(|e| anyhow!("读取 IMAP 欢迎语失败: {e}"))?;
                if greeting.is_none() {
                    anyhow::bail!("IMAP 服务器没有返回欢迎语");
                }
                client
                    .run_command_and_check_ok("STARTTLS", None)
                    .await
                    .map_err(|e| anyhow!("IMAP STARTTLS 失败（服务器可能不支持）: {e}"))?;
                let plain = client.into_inner();
                let tcp = match plain {
                    Stream::Plain(tcp) => tcp,
                    Stream::Tls(_) => unreachable!("STARTTLS 前不可能是 TLS 流"),
                };
                let tls = connect_tls(cfg, tcp).await?;
                async_imap::Client::new(Stream::Tls(Box::new(tls)))
            }
        };

        let session = client
            .login(username, password)
            .await
            .map_err(|(e, _)| anyhow!("IMAP 登录失败（账号或密码错误）: {e}"))?;
        Ok(Self { session })
    }

    /// 列出所有文件夹。
    ///
    /// 服务器返回的文件夹名是 modified UTF-7（`&XfJT0ZAB-` 这样的形式），
    /// 这里解码成人类可读的中文名。
    pub async fn folders(&mut self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut stream = self
            .session
            .list(Some(""), Some("*"))
            .await
            .context("IMAP LIST 失败")?;
        while let Some(item) = stream.next().await {
            match item {
                Ok(name) => names.push(crate::utf7::decode(name.name())),
                Err(e) => return Err(anyhow!("IMAP LIST 解析失败: {e}")),
            }
        }
        names.sort();
        Ok(names)
    }

    /// 选中文件夹，返回邮件总数。
    ///
    /// `folder` 是界面上的名字（可能是中文），发命令前要编码回 modified UTF-7。
    pub async fn select(&mut self, folder: &str) -> Result<u32> {
        let mailbox = self
            .session
            .select(&crate::utf7::encode(folder))
            .await
            .map_err(|e| anyhow!("IMAP SELECT {folder} 失败: {e}"))?;
        Ok(mailbox.exists)
    }

    /// 拉取邮件头。
    ///
    /// `since_uid` = Some 时只取比它更新的（增量同步）；None 时取最近 `limit` 封。
    pub async fn fetch_headers(
        &mut self,
        folder: &str,
        since_uid: Option<u32>,
        limit: usize,
    ) -> Result<Vec<ImapHeader>> {
        let exists = self.select(folder).await?;
        if exists == 0 {
            return Ok(Vec::new());
        }

        let range = match since_uid {
            Some(uid) => format!("{}:*", uid.saturating_add(1)),
            None => {
                let uids = self.all_uids().await?;
                if uids.is_empty() {
                    return Ok(Vec::new());
                }
                let take = limit.max(1);
                let start = uids.len().saturating_sub(take);
                let lo = uids[start];
                let hi = *uids.last().unwrap();
                if lo == hi {
                    lo.to_string()
                } else {
                    format!("{lo}:{hi}")
                }
            }
        };

        let mut out = Vec::new();
        let mut stream = self
            .session
            .uid_fetch(&range, "UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE")
            .await
            .context("IMAP FETCH 失败")?;
        while let Some(item) = stream.next().await {
            let fetch = item.map_err(|e| anyhow!("IMAP FETCH 解析失败: {e}"))?;
            if let Some(h) = header_from_fetch(&fetch) {
                out.push(h);
            }
        }
        out.sort_by(|a, b| a.date.cmp(&b.date).then(a.uid.cmp(&b.uid)));
        // IMAP 的 "n:*" 在 n 大于最大 UID 时会退回返回最大 UID，
        // 所以必须在这里丢掉已见过的 UID，否则同一封邮件会被反复当成新邮件。
        if let Some(uid) = since_uid {
            out.retain(|h| h.uid > uid);
        }
        Ok(out)
    }

    /// 全部 UID（升序）。
    pub async fn all_uids(&mut self) -> Result<Vec<u32>> {
        let set = self
            .session
            .uid_search("ALL")
            .await
            .context("IMAP SEARCH 失败")?;
        let mut uids: Vec<u32> = set.into_iter().collect();
        uids.sort_unstable();
        Ok(uids)
    }

    /// 按 UID 取完整原始邮件（不改变已读状态，用 BODY.PEEK）。
    pub async fn fetch_raw(&mut self, uid: u32) -> Result<Vec<u8>> {
        let mut stream = self
            .session
            .uid_fetch(uid.to_string(), "BODY.PEEK[]")
            .await
            .context("IMAP FETCH 正文失败")?;
        while let Some(item) = stream.next().await {
            let fetch = item.map_err(|e| anyhow!("IMAP FETCH 正文解析失败: {e}"))?;
            if fetch.uid.unwrap_or(uid) != uid {
                continue;
            }
            if let Some(body) = fetch.body() {
                return Ok(body.to_vec());
            }
        }
        anyhow::bail!("邮件 UID {uid} 正文为空")
    }

    /// 设置 \Seen / \Flagged。
    pub async fn set_flag(&mut self, uid: u32, flag: &str, value: bool) -> Result<()> {
        let action = if value { "+FLAGS" } else { "-FLAGS" };
        let query = format!("{action} ({flag})");
        let mut stream = self
            .session
            .uid_store(uid.to_string(), query)
            .await
            .context("IMAP STORE 失败")?;
        while let Some(item) = stream.next().await {
            item.map_err(|e| anyhow!("IMAP STORE 解析失败: {e}"))?;
        }
        Ok(())
    }

    /// 移动邮件到另一个文件夹。
    #[allow(dead_code)]
    pub async fn move_to(&mut self, uid: u32, dest: &str) -> Result<()> {
        self.session
            .uid_mv(uid.to_string(), crate::utf7::encode(dest))
            .await
            .map_err(|e| anyhow!("IMAP MOVE 失败: {e}"))
    }

    /// 搜索（IMAP 搜索表达式，如 "UNSEEN"）。
    pub async fn search(&mut self, criteria: &str) -> Result<Vec<u32>> {
        let set = self
            .session
            .uid_search(criteria)
            .await
            .context("IMAP SEARCH 失败")?;
        let mut uids: Vec<u32> = set.into_iter().collect();
        uids.sort_unstable();
        Ok(uids)
    }

    /// 保活。
    #[allow(dead_code)]
    pub async fn noop(&mut self) -> Result<()> {
        self.session.noop().await.context("IMAP NOOP 失败")?;
        Ok(())
    }

    /// 登出（忽略错误）。
    pub async fn logout(&mut self) {
        let _ = self.session.logout().await;
    }
}

/// 从 FETCH 响应里提取邮件头。
fn header_from_fetch(fetch: &async_imap::types::Fetch) -> Option<ImapHeader> {
    let uid = fetch.uid?;
    let mut seen = false;
    let mut flagged = false;
    for f in fetch.flags() {
        match f {
            async_imap::types::Flag::Seen => seen = true,
            async_imap::types::Flag::Flagged => flagged = true,
            _ => {}
        }
    }
    let mut header = ImapHeader {
        uid,
        seen,
        flagged,
        size: fetch.size.unwrap_or(0),
        date: fetch.internal_date().map(|d| d.timestamp()).unwrap_or(0),
        ..Default::default()
    };
    if let Some(env) = fetch.envelope() {
        header.subject = env
            .subject
            .as_ref()
            .map(|s| String::from_utf8_lossy(s).trim().to_string())
            .unwrap_or_default();
        if let Some(from) = env.from.as_ref().and_then(|v| v.first()) {
            header.from_name = from
                .name
                .as_ref()
                .map(|s| String::from_utf8_lossy(s).trim().to_string())
                .unwrap_or_default();
            header.from_addr = match (from.mailbox.as_ref(), from.host.as_ref()) {
                (Some(m), Some(h)) => format!(
                    "{}@{}",
                    String::from_utf8_lossy(m),
                    String::from_utf8_lossy(h)
                ),
                _ => String::new(),
            };
        }
        if let Some(to) = env.to.as_ref() {
            header.to = to
                .iter()
                .map(|a| match (a.mailbox.as_ref(), a.host.as_ref()) {
                    (Some(m), Some(h)) => format!(
                        "{}@{}",
                        String::from_utf8_lossy(m),
                        String::from_utf8_lossy(h)
                    ),
                    _ => String::new(),
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
        }
    }
    Some(header)
}
