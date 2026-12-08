// SMTP 发送（lettre 0.11 + rustls）。
//
// 支持三种连接方式：隐式 TLS（465）、STARTTLS（587）、明文（25）。
// 发送内容是完整原始邮件（RFC5322），由 mime::build 组装。
use anyhow::{anyhow, Context, Result};
use lettre::address::Envelope;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::{ServerConfig, TlsMode};

/// 发送结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SendOutcome {
    /// 服务器返回的接受回执（部分服务器返回空）。
    pub response: String,
    /// 实际使用的连接方式。
    pub transport: String,
}

/// 发送一封原始邮件。
pub async fn send(
    cfg: &ServerConfig,
    username: &str,
    password: &str,
    from: &str,
    to: &[String],
    raw: &[u8],
) -> Result<SendOutcome> {
    if cfg.host.trim().is_empty() {
        anyhow::bail!("SMTP 服务器地址为空");
    }
    let creds = if password.is_empty() {
        None
    } else {
        Some(Credentials::new(username.to_string(), password.to_string()))
    };

    let builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&cfg.host)
        .port(cfg.port)
        .timeout(Some(Duration::from_secs(30)));

    let (builder, transport_desc) = match cfg.tls {
        TlsMode::Implicit => {
            let params = TlsParameters::new(cfg.tls_name().to_string())
                .map_err(|e| anyhow!("SMTP TLS 参数无效（{}）: {e}", cfg.tls_name()))?;
            (builder.tls(Tls::Wrapper(params)), "implicit-tls")
        }
        TlsMode::Starttls => {
            let b = AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&cfg.host)
                .map_err(|e| anyhow!("SMTP STARTTLS 配置失败: {e}"))?;
            let b = b.port(cfg.port).timeout(Some(Duration::from_secs(30)));
            (b, "starttls")
        }
        TlsMode::None => (builder.tls(Tls::None), "plain"),
    };

    let builder = match creds {
        Some(c) => builder.credentials(c),
        None => builder,
    };
    let transport = builder.build();

    // 用原始字节发送：信封（MAIL FROM / RCPT TO）单独构造，正文按原样投递。
    let from_addr = from
        .trim()
        .parse::<lettre::Address>()
        .map_err(|e| anyhow!("发件人地址不合法（{from}）: {e}"))?;
    let mut rcpts = Vec::new();
    for addr in to {
        let a = addr
            .trim()
            .parse::<lettre::Address>()
            .map_err(|e| anyhow!("收件人地址不合法（{addr}）: {e}"))?;
        rcpts.push(a);
    }
    let envelope =
        Envelope::new(Some(from_addr), rcpts).map_err(|e| anyhow!("构造 SMTP 信封失败: {e}"))?;

    let response = transport
        .send_raw(&envelope, raw)
        .await
        .map_err(|e| anyhow!("SMTP 发送失败: {e}"))?;

    let text = response.message().collect::<Vec<_>>().join(" ");
    Ok(SendOutcome {
        response: if text.trim().is_empty() {
            format!("{}", response.code())
        } else {
            text
        },
        transport: transport_desc.to_string(),
    })
}

/// 连通性检查：只握手 + 认证，不发信。
///
/// 返回服务器的能力行与认证结果，方便排查「能不能连上」「密码对不对」。
pub async fn probe(cfg: &ServerConfig, username: &str, password: &str) -> Result<String> {
    use base64::Engine as _;
    use tokio::io::BufReader;
    let tcp = tokio::net::TcpStream::connect((cfg.host.as_str(), cfg.port))
        .await
        .with_context(|| format!("连不上 SMTP {}:{}", cfg.host, cfg.port))?;
    let _ = tcp.set_nodelay(true);

    // 连接层：隐式 TLS 直接包一层；明文/STARTTLS 只做明文握手（后面手动 STARTTLS 太麻烦，
    // 探测阶段用明文 AUTH LOGIN 判断账号密码是否正确即可）。
    let plain: Box<dyn AsyncReadWrite> = match cfg.tls {
        TlsMode::Implicit => {
            let connector = crate::tls::connector()?;
            let server_name = rustls::pki_types::ServerName::try_from(cfg.tls_name().to_string())
                .map_err(|_| anyhow!("SMTP 主机名不合法: {}", cfg.tls_name()))?;
            let tls = connector
                .connect(server_name, tcp)
                .await
                .with_context(|| format!("SMTP TLS 握手失败: {}", cfg.host))?;
            Box::new(tls)
        }
        _ => Box::new(tcp),
    };

    let (read_half, mut write_half) = tokio::io::split(plain);
    let mut reader = BufReader::new(read_half);

    let greeting = read_line(&mut reader).await?;
    if !greeting.starts_with("220") {
        anyhow::bail!("SMTP 问候异常: {greeting}");
    }

    write_half
        .write_all(b"EHLO npa-mail\r\n")
        .await
        .context("发送 EHLO 失败")?;
    write_half.flush().await?;
    let mut caps = String::new();
    loop {
        let line = read_line(&mut reader).await?;
        caps.push_str(&line);
        if line.len() < 4 || line.as_bytes()[3] != b'-' {
            break;
        }
    }

    write_half
        .write_all(b"AUTH LOGIN\r\n")
        .await
        .context("发送 AUTH LOGIN 失败")?;
    write_half.flush().await?;
    let step1 = read_line(&mut reader).await?;
    if !step1.starts_with("334") {
        anyhow::bail!("服务器不接受 AUTH LOGIN（可能只支持 PLAIN/OAuth）: {step1}");
    }
    let user_b64 = base64::engine::general_purpose::STANDARD.encode(username);
    write_half
        .write_all(format!("{user_b64}\r\n").as_bytes())
        .await?;
    write_half.flush().await?;
    let step2 = read_line(&mut reader).await?;
    if !step2.starts_with("334") {
        anyhow::bail!("服务器不接受用户名（{step2}）");
    }
    let pass_b64 = base64::engine::general_purpose::STANDARD.encode(password);
    write_half
        .write_all(format!("{pass_b64}\r\n").as_bytes())
        .await?;
    write_half.flush().await?;
    let step3 = read_line(&mut reader).await?;
    let _ = write_half.write_all(b"QUIT\r\n").await;
    if !step3.starts_with("235") {
        anyhow::bail!("SMTP 认证失败: {step3}");
    }
    Ok(format!(
        "认证成功；服务器能力：{}",
        caps.lines()
            .map(|l| l.trim_start_matches("250-").trim_start_matches("250 "))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" / ")
    ))
}

/// 读一行 SMTP 应答（去掉行尾 CRLF）。
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            break;
        }
        if byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            buf.push(byte[0]);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// 读写统一的流类型（TLS 或明文）。
pub trait AsyncReadWrite: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncReadWrite for T {}
