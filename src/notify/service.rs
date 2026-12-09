// 通过通用通知服务发通知。
//
// 通知能力已经抽成了独立的 NPA 插件 npa-notify（槽位 notify，端口 56757），
// 它带 REST 与 MCP 接口，其它插件都可以调用。邮箱插件优先走它，
// 这样系统通知的跨平台差异（macOS 的 bundle id、Windows 的 toast……）
// 只维护一份。服务没起来时才退回本地实现。
//
// 这里只访问本机回环，用普通 HTTP，不需要 TLS，也就不用引入 HTTP 客户端依赖。
use crate::notify::MailNotice;
use anyhow::{anyhow, Result};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// 通知服务的默认端口。
pub const DEFAULT_SERVICE_PORT: u16 = 56757;

/// 通知服务地址（可用环境变量覆盖，方便测试）。
pub fn service_url() -> String {
    std::env::var("NPA_NOTIFY_URL")
        .unwrap_or_else(|_| format!("http://127.0.0.1:{DEFAULT_SERVICE_PORT}/api/notify"))
}

/// 把通知交给通知服务。
///
/// 返回 `Ok(true)` 表示服务收下了，`Ok(false)` 表示服务回了错误，
/// `Err` 表示服务根本连不上（调用方据此决定是否本地兜底）。
pub fn notify_via_service(notice: &MailNotice) -> Result<bool> {
    let url = service_url();
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("通知服务地址必须是 http://：{url}"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((host, p)) => (host.to_string(), format!("/{p}")),
        None => (rest.to_string(), "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().unwrap_or(DEFAULT_SERVICE_PORT),
        ),
        None => (authority.clone(), DEFAULT_SERVICE_PORT),
    };
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| anyhow!("通知服务地址不合法：{authority}（{e}）"))?;

    let payload = serde_json::json!({
        "title": notice.title,
        "body": notice.body,
        "url": notice.url,
        "source": "邮箱",
        "timeout_secs": notice.timeout_secs,
    });
    let body = serde_json::to_vec(&payload)?;

    // 通知不该拖慢邮件同步：连不上就快速失败。
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| anyhow!("连不上通知服务 {addr}：{e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;

    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;

    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200"))
}
