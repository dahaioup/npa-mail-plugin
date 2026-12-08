// TLS 连接器：webpki-roots 内置根证书，ring 做加密实现。
// 不依赖系统证书库（macOS/Windows/Linux 行为一致），也不需要 OpenSSL。
use anyhow::{Context, Result};
use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;
use tokio_rustls::TlsConnector;

/// 构造一个 TLS 连接器。
pub fn connector() -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// 校验服务器证书是否在信任链内（测试用：对 host:port 发起一次握手）。
#[allow(dead_code)]
pub async fn verify(host: &str, port: u16) -> Result<()> {
    let addr = format!("{host}:{port}");
    let tcp = tokio::net::TcpStream::connect(&addr)
        .await
        .with_context(|| format!("连接 {addr} 失败"))?;
    let connector = connector()?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| anyhow::anyhow!("主机名无效: {host}"))?;
    let _tls = connector.connect(name, tcp).await.context("TLS 握手失败")?;
    Ok(())
}
