// 系统通知：新邮件提醒，点击跳转 Web 页面。
//
// 各平台的通知机制差别很大，这里对外只暴露一个 `notify()`：
//
// - Linux：D-Bus（org.freedesktop.Notifications），通知带「打开」按钮，点按钮的回调里打开链接。
// - Windows：WinRT toast，同样带按钮；如果系统的激活事件没回到我们进程，正文里也带链接兜底。
// - macOS：UNUserNotificationCenter 硬性要求进程带 bundle id，命令行进程根本发不出通知，
//   所以插件把通知写进队列目录，再拉起 helper .app（同一份二进制的 `notifier` 角色）显示通知、
//   处理点击；没有 helper 时退回 osascript（能送达，不能点击）。
//
// 通知能力本身已经抽成了独立的通用插件 npa-notify（REST + MCP，供所有插件调用），
// 所以这里优先把通知交给它；服务没起来时才退回本插件自带的实现。
use anyhow::Result;

pub mod service;

/// 一条待推送的通知。
#[derive(Clone, Debug)]
pub struct MailNotice {
    /// 标题（通知第一行）。
    pub title: String,
    /// 正文（通知第二行）。
    pub body: String,
    /// 点击通知后打开的链接。
    pub url: String,
    /// 通知显示 / 等待用户点击的时长（秒）；0 表示用系统默认。
    pub timeout_secs: u64,
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod other;

#[cfg(target_os = "macos")]
pub use macos::{install_helper, notifier_main};

/// 推送通知（不阻塞）。
pub fn notify(notice: &MailNotice) -> Result<()> {
    // 首选：通用通知服务。
    match service::notify_via_service(notice) {
        Ok(true) => return Ok(()),
        Ok(false) => tracing::warn!("通知服务没有接受通知，改用本地通知"),
        Err(e) => tracing::warn!("通知服务不可用（{e:#}），改用本地通知"),
    }

    // 兜底：插件自带的本地实现。
    #[cfg(target_os = "macos")]
    {
        macos::notify(notice)
    }
    #[cfg(not(target_os = "macos"))]
    {
        other::notify(notice)
    }
}

/// 用系统默认程序打开一个链接。
pub fn open_url(url: &str) {
    if url.trim().is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg("start").arg("").arg(url);
        c
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = url;
        return;
    }
    let _ = cmd.spawn();
}
