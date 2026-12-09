// Linux / Windows 的系统通知：都用 notify-rust。
//
// - Linux 走 D-Bus（org.freedesktop.Notifications），纯 Rust 实现（zbus），不依赖 libnotify。
// - Windows 走 WinRT toast。
//
// 两边都是「显示通知 + 拿一个句柄」，句柄在后台线程里等用户点击，点完在回调里打开链接。
use super::MailNotice;
use anyhow::{anyhow, Result};
use notify_rust::Notification;

/// 通知超时时间（秒）的默认值。
///
/// 与通用通知服务 npa-notify 保持一致：留一小时，用户晚点再点通知也能跳回邮件。
/// Web 页面里改「通知显示时长」后，这里按每条通知传入的实际值走。
const DEFAULT_TIMEOUT_SECS: u64 = 3600;

pub fn notify(notice: &MailNotice) -> Result<()> {
    let timeout = if notice.timeout_secs == 0 {
        DEFAULT_TIMEOUT_SECS
    } else {
        notice.timeout_secs
    };
    let mut notification = Notification::new();
    notification
        .summary(&notice.title)
        .body(&notice.body)
        .action("open", "打开")
        .timeout(std::time::Duration::from_secs(timeout));

    let url = notice.url.clone();
    let handle = notification
        .show()
        .map_err(|e| anyhow!("系统通知失败: {e}"))?;

    // 点击回调在后台线程里跑，避免阻塞调用方。
    std::thread::spawn(move || {
        handle.wait_for_action(|action| {
            // "open" 是我们加的按钮；"default" 是点了通知正文。
            if action == "open" || action == "default" {
                super::open_url(&url);
            }
        });
    });
    Ok(())
}
