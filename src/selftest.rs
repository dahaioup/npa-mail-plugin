// 自检：不连外网，验证插件各层是否自洽。
//
// CI 的 check job 会跑 `npa-mail selftest`；发布前在真机上也可以手动跑一次。
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 跑一遍自检，输出逐项结果。
pub async fn run() -> Result<()> {
    // 用临时目录，别碰真实数据。
    let tmp = std::env::temp_dir().join(format!(
        "npa-mail-selftest-{}-{}",
        std::process::id(),
        crate::crypto::random_bytes(4)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    std::fs::create_dir_all(&tmp)?;
    std::env::set_var("NPA_DATA_DIR", &tmp);

    let mut failures = 0usize;

    // 1. 凭据加密
    match check_crypto() {
        Ok(msg) => println!("[ok]   凭据加密 AES-256-GCM: {msg}"),
        Err(e) => {
            failures += 1;
            println!("[fail] 凭据加密: {e:#}");
        }
    }

    // 2. MIME 解析与构造
    match check_mime() {
        Ok(msg) => println!("[ok]   MIME 解析/构造: {msg}"),
        Err(e) => {
            failures += 1;
            println!("[fail] MIME: {e:#}");
        }
    }

    // 3. 本地缓存
    match check_store() {
        Ok(msg) => println!("[ok]   本地缓存 SQLite: {msg}"),
        Err(e) => {
            failures += 1;
            println!("[fail] 缓存: {e:#}");
        }
    }

    // 4. 协议握手
    match check_handshake() {
        Ok(msg) => println!("[ok]   NPA 握手信息: {msg}"),
        Err(e) => {
            failures += 1;
            println!("[fail] 握手: {e:#}");
        }
    }

    // 5. HTTP 服务与 MCP 端点
    match check_http().await {
        Ok(msg) => println!("[ok]   Web/MCP 端点: {msg}"),
        Err(e) => {
            failures += 1;
            println!("[fail] HTTP: {e:#}");
        }
    }

    let _ = std::fs::remove_dir_all(&tmp);

    if failures > 0 {
        anyhow::bail!("{failures} 项自检未通过");
    }
    println!("全部自检通过。");
    Ok(())
}

/// 凭据加密往返。
fn check_crypto() -> Result<String> {
    let key = crate::crypto::random_bytes(32)?;
    let arr: [u8; 32] = key
        .try_into()
        .map_err(|_| anyhow::anyhow!("随机数长度不对"))?;
    let sealed = crate::crypto::seal(&arr, b"secret-password")?;
    let opened = crate::crypto::open(&arr, &sealed)?;
    if opened != b"secret-password" {
        anyhow::bail!("解密结果不一致");
    }
    Ok(format!("密文 {} 字节，往返一致", sealed.len()))
}

/// MIME 解析 + 构造。
fn check_mime() -> Result<String> {
    let raw = b"From: Alice <alice@example.com>\r\n\
               To: bob@example.com\r\n\
               Subject: \xe4\xbd\xa0\xe5\xa5\xbd\r\n\
               Date: Mon, 08 Dec 2026 10:00:00 +0800\r\n\
               Content-Type: text/plain; charset=utf-8\r\n\r\n\
               hello world\r\n";
    let parsed = crate::mime::parse(raw)?;
    if parsed.subject != "你好" {
        anyhow::bail!("主题解析不对: {}", parsed.subject);
    }
    if parsed.from_addr != "alice@example.com" {
        anyhow::bail!("发件人解析不对: {}", parsed.from_addr);
    }
    if !parsed.text.contains("hello world") {
        anyhow::bail!("正文解析不对: {}", parsed.text);
    }
    let built = crate::mime::build(
        Some("测试"),
        "me@example.com",
        &["you@example.com".to_string()],
        &[],
        "主题",
        "正文",
        None,
    )?;
    Ok(format!(
        "解析 {} 字节，构造 {} 字节",
        raw.len(),
        built.len()
    ))
}

/// 缓存读写。
fn check_store() -> Result<String> {
    let path = std::env::temp_dir().join(format!("npa-mail-store-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = crate::store::Store::open(&path)?;
    let msg = crate::store::CachedMessage {
        account_id: "acc_selftest".into(),
        folder: "INBOX".into(),
        uid: 7,
        message_id: "<x@example.com>".into(),
        subject: "标题".into(),
        from_name: "张三".into(),
        from_addr: "zhang@example.com".into(),
        to_addr: "me@example.com".into(),
        date: 1_700_000_000,
        snippet: "片段".into(),
        has_html: false,
        size: 128,
        read: false,
        flagged: false,
        attachments: 0,
        received_at: 1_700_000_000,
    };
    store.upsert(&msg)?;
    store.put_body("acc_selftest", "INBOX", 7, "正文内容", None, "")?;
    let listed = store.list("acc_selftest", "INBOX", 10, 0, false, None)?;
    if listed.len() != 1 || listed[0].subject != "标题" {
        anyhow::bail!("列表内容不对");
    }
    let body = store.get_body("acc_selftest", "INBOX", 7)?;
    if body.as_ref().map(|b| b.0.as_str()) != Some("正文内容") {
        anyhow::bail!("正文缓存不对");
    }
    store.set_flag("acc_selftest", "INBOX", 7, "read", true)?;
    let one = store.get("acc_selftest", "INBOX", 7)?;
    if one.map(|m| m.read) != Some(true) {
        anyhow::bail!("标记已读失败");
    }
    let _ = std::fs::remove_file(&path);
    Ok("写入/列表/正文/标记 均正常".to_string())
}

/// NPA 握手信息自洽性。
fn check_handshake() -> Result<String> {
    let settings = crate::app::Settings::default();
    let info = crate::pluginrpc::info(&settings);
    let slot = info
        .get("slot")
        .and_then(|s| s.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or_default();
    if slot != "mail" {
        anyhow::bail!("槽位名不对: {slot}");
    }
    let port = info
        .get("slot")
        .and_then(|s| s.get("http_port"))
        .and_then(|p| p.as_u64())
        .unwrap_or_default();
    if port != crate::DEFAULT_HTTP_PORT as u64 {
        anyhow::bail!("端口不对: {port}");
    }
    Ok(format!(
        "id={} 槽位=mail 端口={port} 工具 {} 个",
        crate::PLUGIN_ID,
        crate::tools::tools().len()
    ))
}

/// Web 页面 + REST API + MCP 端点冒烟。
async fn check_http() -> Result<String> {
    let state = crate::app::AppState::load().await?;
    crate::app::set_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = crate::web::router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // 1) 页面
    let page = http_get(addr, "/").await?;
    if !page.contains("200 OK") || !page.contains("<html") {
        anyhow::bail!("首页返回不对: {}", page.lines().next().unwrap_or(""));
    }
    // 2) 状态接口
    let api = http_get(addr, "/api/state").await?;
    if !api.contains("200 OK") || !api.contains("accounts") {
        anyhow::bail!("/api/state 返回不对: {}", api.lines().next().unwrap_or(""));
    }
    // 3) MCP 端点
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    })
    .to_string();
    let mcp = http_post(addr, "/mcp", &body).await?;
    if !mcp.contains("200 OK") || !mcp.contains("send") {
        anyhow::bail!("/mcp tools/list 返回不对");
    }
    Ok("首页 / 状态接口 / MCP tools/list 均正常".to_string())
}

/// 最小 HTTP 客户端（GET）。
async fn http_get(addr: std::net::SocketAddr, path: &str) -> Result<String> {
    let mut stream = tokio::net::TcpStream::connect(addr).await?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await?;
    Ok(buf)
}

/// 最小 HTTP 客户端（POST）。
async fn http_post(addr: std::net::SocketAddr, path: &str, body: &str) -> Result<String> {
    let mut stream = tokio::net::TcpStream::connect(addr).await?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await?;
    Ok(buf)
}
