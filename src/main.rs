// NPA 邮箱插件入口。
//
// 子命令：
//   plugin   以 NPA 插件模式运行（stdin/stdout JSON-RPC），同时开本地 HTTP（Web UI + MCP）。
//   serve    只开本地 HTTP（浏览器直接用页面）。
//   selftest 离线自检（CI 里跑这个）。
//   probe    连通性检查：账号的 IMAP/SMTP 是否可用（只握手，不发信）。
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

mod app;
mod config;
mod crypto;
mod imap;
mod mcp;
mod mime;
mod notify;
mod pluginrpc;
mod selftest;
mod service;
mod smtp;
mod store;
mod sync;
mod tls;
mod tools;
mod utf7;
mod web;

/// 插件 id（core 用它登记插件）。
pub const PLUGIN_ID: &str = "npa-mail";
/// 插件显示名。
pub const PLUGIN_NAME: &str = "NPA 邮箱";
/// 默认 Web 页面端口（官方插件段 56750–56799）。
pub const DEFAULT_HTTP_PORT: u16 = 56756;

#[derive(Parser)]
#[command(
    name = "npa-mail",
    version,
    about = "NPA 邮箱插件：IMAP/SMTP 收发邮件、多账号管理、Web UI、系统通知"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 以 NPA 插件模式运行（默认）。
    Plugin,
    /// 只启动本地 HTTP 服务（Web 页面 + MCP）。
    Serve {
        /// 监听端口。
        #[arg(long, default_value_t = DEFAULT_HTTP_PORT)]
        port: u16,
        /// 监听 0.0.0.0（允许局域网访问）。
        #[arg(long, default_value_t = false)]
        lan: bool,
    },
    /// 离线自检。
    Selftest,
    /// 连通性检查（只握手认证，不发信）。
    Probe {
        /// 只检查指定账号 id；不给就检查全部。
        #[arg(long)]
        account: Option<String>,
    },
    /// 安装 macOS 通知 helper（其它平台无效）。
    ///
    /// macOS 的新通知接口要求进程带 bundle id，所以需要一个 .app 包来发通知。
    /// 插件在第一次需要发通知时也会自动装一次。
    InstallNotifier {
        /// 安装路径（默认为 ~/Applications/NPA Mail Notifier.app）。
        #[arg(long)]
        dest: Option<std::path::PathBuf>,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("NPA_MAIL_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    // helper .app 由 LaunchServices 拉起，argv 里可能夹带 -psn_xxx 这类参数，
    // clap 会直接报错，所以 notifier 角色不走 clap 解析。
    let argv: Vec<String> = std::env::args().collect();
    if argv.iter().any(|a| a == "notifier") || running_in_helper_app() {
        return notifier_main();
    }

    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("创建 tokio 运行时失败")?;

    match cli.command.unwrap_or(Command::Plugin) {
        Command::Plugin => rt.block_on(run_plugin()),
        Command::Serve { port, lan } => rt.block_on(run_serve(port, lan)),
        Command::Selftest => rt.block_on(selftest::run()),
        Command::Probe { account } => rt.block_on(run_probe(account)),
        Command::InstallNotifier { dest } => install_notifier(dest),
    }
}

/// 是否运行在通知 helper .app 里。
///
/// 用户点通知时，系统是直接把 helper .app 唤起来的（argv 里没有 `notifier`），
/// 这时也要走通知角色，否则会当成普通命令行跑起来。
#[cfg(target_os = "macos")]
fn running_in_helper_app() -> bool {
    use objc2_foundation::NSBundle;
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|id| id.to_string() == "com.npa.mail.notifier")
        .unwrap_or(false)
}

/// 其它平台没有 helper .app。
#[cfg(not(target_os = "macos"))]
fn running_in_helper_app() -> bool {
    false
}

/// macOS 通知 helper 的角色：轮询通知队列、显示通知、处理点击。
#[cfg(target_os = "macos")]
fn notifier_main() -> Result<()> {
    notify::notifier_main()
}

/// 非 macOS 平台没有 helper 概念。
#[cfg(not(target_os = "macos"))]
fn notifier_main() -> Result<()> {
    anyhow::bail!("notifier 角色只用于 macOS 的通知 helper")
}

/// 手动安装 macOS 通知 helper。
#[cfg(target_os = "macos")]
fn install_notifier(dest: Option<std::path::PathBuf>) -> Result<()> {
    let app = notify::install_helper(dest)?;
    println!("已安装通知 helper：{}", app.display());
    println!("系统会询问是否允许通知，请点「允许」。");
    Ok(())
}

/// 其它平台直接提示。
#[cfg(not(target_os = "macos"))]
fn install_notifier(_dest: Option<std::path::PathBuf>) -> Result<()> {
    println!("当前平台不需要通知 helper（Linux 用 D-Bus，Windows 用系统 toast）。");
    Ok(())
}

/// 插件模式：HTTP 服务 + 后台同步 + stdio 协议。
async fn run_plugin() -> Result<()> {
    let state = app::AppState::load().await?;
    app::set_state(state.clone());
    let settings = state.settings.read().await.clone();

    // 参数变更通道：stdio 那边收到 plugin.settings.apply 就从这里写回状态。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<app::Settings>();
    {
        let state = state.clone();
        tokio::spawn(async move {
            while let Some(s) = rx.recv().await {
                let mut cur = state.settings.write().await;
                tracing::info!("参数已更新: {:?}", s.values());
                *cur = s;
            }
        });
    }

    // Web + MCP 服务。端口取参数里的 http_port（默认 56756）。
    let bind = bind_addr(settings.allow_lan);
    let listen_addr = format!("{bind}:{}", settings.http_port);
    match tokio::net::TcpListener::bind(&listen_addr).await {
        Ok(listener) => {
            tracing::info!(
                addr = %listener.local_addr()?,
                "Web 页面与 MCP 端点已启动"
            );
            let web_state = state.clone();
            tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, web::router(web_state)).await {
                    tracing::error!("HTTP 服务退出: {e}");
                }
            });
        }
        Err(e) => tracing::error!("监听 {listen_addr} 失败（Web 页面不可用）: {e}"),
    }

    // 后台收信。
    sync::spawn(state.clone());

    let mut local = settings;
    pluginrpc::run(state, &mut local, tx).await
}

/// 只开 HTTP 服务。
async fn run_serve(port: u16, lan: bool) -> Result<()> {
    let state = app::AppState::load().await?;
    app::set_state(state.clone());
    let bind = if lan { "0.0.0.0" } else { "127.0.0.1" };
    let listener = tokio::net::TcpListener::bind((bind, port)).await?;
    println!(
        "NPA 邮箱已启动：http://{bind}:{}  （数据目录 {}）",
        listener.local_addr()?.port(),
        config::mail_dir().display()
    );
    sync::spawn(state.clone());
    axum::serve(listener, web::router(state))
        .await
        .context("HTTP 服务退出")?;
    Ok(())
}

/// 连通性检查。
async fn run_probe(account: Option<String>) -> Result<()> {
    let state = app::AppState::load().await?;
    let accounts = state.accounts().await;
    let mut failed = 0usize;
    let targets: Vec<config::Account> = match &account {
        Some(id) => accounts.into_iter().filter(|a| &a.id == id).collect(),
        None => accounts,
    };
    if targets.is_empty() {
        println!("没有可检查的账号。");
        return Ok(());
    }
    for account in targets {
        println!("== {} ({})", account.display(), account.id);
        let secrets = state.passwords(&account.id).await;
        let user = account.imap.effective_username(&account.email);
        match imap::ImapSession::connect(&account.imap, &user, &secrets.imap_password).await {
            Ok(mut session) => {
                match session.folders().await {
                    Ok(folders) => println!(
                        "   IMAP OK：{} 个文件夹（{}）",
                        folders.len(),
                        folders.join(", ")
                    ),
                    Err(e) => {
                        failed += 1;
                        println!("   IMAP 连接成功但列文件夹失败: {e}");
                    }
                }
                session.logout().await;
            }
            Err(e) => {
                failed += 1;
                println!("   IMAP 失败: {e:#}");
            }
        }
        let user = account.smtp.effective_username(&account.email);
        match smtp::probe(&account.smtp, &user, &secrets.smtp_password).await {
            Ok(msg) => println!("   SMTP OK：{msg}"),
            Err(e) => {
                failed += 1;
                println!("   SMTP 失败: {e:#}");
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} 项检查未通过");
    }
    Ok(())
}

/// 监听地址：默认只听本机回环。
fn bind_addr(allow_lan: bool) -> &'static str {
    if allow_lan {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    }
}
