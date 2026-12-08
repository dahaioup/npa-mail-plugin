// macOS 的系统通知。
//
// macOS 26 上老的 NSUserNotificationCenter 接口已经被系统拒收（`Legacy client ... You can't mix
// modern clients with legacy clients.`），只有 UNUserNotificationCenter 能用，而它要求：
//   1) 进程必须带 bundle id（`NSBundle::mainBundle().bundleIdentifier` 不能为空）；
//   2) .app 要放在系统认可的位置并由 LaunchServices 启动；
//   3) 点击回调要在主线程的 run loop 里派发。
//
// 插件本身是一个命令行进程（没有 bundle id），所以这里用「helper」的办法：
//   - 插件把通知写进队列目录 `~/.npa/mail/notify-queue/`；
//   - 再拉起 helper .app（`NPA Mail Notifier.app`，里面装的就是本插件这份二进制，
//     以 `notifier` 子命令启动），helper 是带 bundle id 的 AppKit 进程，能正常显示通知；
//   - helper 轮询队列目录，取到通知就显示，等用户点击后打开链接，处理完删掉队列文件。
//
// helper 装不上时退回 osascript（能送达，不能点击跳转）。
use super::{open_url, MailNotice};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// helper .app 的文件名与 bundle id。
const HELPER_APP_NAME: &str = "NPA Mail Notifier.app";
const HELPER_BUNDLE_ID: &str = "com.npa.mail.notifier";
/// helper 空闲多久之后自动退出（秒）。
const HELPER_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// 通知等待用户操作的超时时间。
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);

/// 队列里的一条通知。
#[derive(Serialize, Deserialize)]
struct QueuedNotice {
    title: String,
    body: String,
    url: String,
}

/// 队列目录：~/.npa/mail/notify-queue
fn queue_dir() -> PathBuf {
    crate::config::mail_dir().join("notify-queue")
}

/// 推送通知（不阻塞）。
pub fn notify(notice: &MailNotice) -> Result<()> {
    let dir = queue_dir();
    std::fs::create_dir_all(&dir).context("创建通知队列目录失败")?;

    // 先写临时文件再改名，避免 helper 读到写了一半的 JSON。
    let name = format!("{}-{}.json", now_millis(), crate::crypto::random_hex(6));
    let tmp = dir.join(format!("{name}.tmp"));
    let target = dir.join(&name);
    let payload = serde_json::to_vec_pretty(&QueuedNotice {
        title: notice.title.clone(),
        body: notice.body.clone(),
        url: notice.url.clone(),
    })?;
    std::fs::write(&tmp, &payload).context("写通知队列失败")?;
    std::fs::rename(&tmp, &target).context("投递通知队列失败")?;

    // 找 helper；找不到就装一个（复制本进程 + ad-hoc 签名）。
    let app = match find_helper_app() {
        Some(app) => app,
        None => match install_helper(None) {
            Ok(app) => app,
            Err(e) => {
                tracing::warn!("安装通知 helper 失败，改用 osascript: {e:#}");
                return osascript(notice);
            }
        },
    };

    // 拉起 helper。它已经在跑也行——它会自己轮询队列。
    launch_helper(&app).or_else(|e| {
        tracing::warn!("拉起通知 helper 失败，改用 osascript: {e:#}");
        osascript(notice)
    })?;

    // helper 回报过「用户拒绝了通知权限」的话，提醒一下，别让用户以为没收到。
    if let Some(false) = read_status() {
        tracing::warn!("系统通知权限被拒绝，通知不会显示（macOS：系统设置 → 通知 → NPA 邮箱通知）");
    }
    Ok(())
}

/// helper .app 的候选位置。
fn helper_candidates() -> Vec<PathBuf> {
    let mut list = Vec::new();
    // 插件可执行文件旁边（打包分发时随插件一起带）。
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            list.push(dir.join(HELPER_APP_NAME));
        }
    }
    // 用户级安装位置。
    if let Ok(home) = std::env::var("HOME") {
        list.push(Path::new(&home).join("Applications").join(HELPER_APP_NAME));
    }
    // 系统级安装位置。
    list.push(Path::new("/Applications").join(HELPER_APP_NAME));
    list
}

/// 找到可用的 helper .app。
fn find_helper_app() -> Option<PathBuf> {
    helper_candidates().into_iter().find(|p| p.is_dir())
}

/// 拉起 helper（已运行时会直接激活它，它自己会轮询队列）。
fn launch_helper(app: &Path) -> Result<()> {
    let status = std::process::Command::new("open")
        .arg(app)
        .arg("--args")
        .arg("notifier")
        .status()
        .context("执行 open 失败")?;
    if !status.success() {
        return Err(anyhow!("open 返回非零状态: {status}"));
    }
    Ok(())
}

/// 安装 helper .app：把本进程复制成 App 包 + 写 Info.plist + ad-hoc 签名。
///
/// `dest` 给空时默认装到 `~/Applications/NPA Mail Notifier.app`。
pub fn install_helper(dest: Option<PathBuf>) -> Result<PathBuf> {
    let app = match dest {
        Some(d) => d,
        None => {
            let home = std::env::var("HOME").context("读不到 HOME 环境变量")?;
            Path::new(&home).join("Applications").join(HELPER_APP_NAME)
        }
    };
    let contents = app.join("Contents");
    let macos_dir = contents.join("MacOS");
    std::fs::create_dir_all(&macos_dir).context("创建 helper 目录失败")?;

    // 可执行文件：直接复制当前这个二进制。
    let exe = std::env::current_exe().context("读不到当前可执行文件路径")?;
    let bin = macos_dir.join("npa-mail");
    std::fs::copy(&exe, &bin).context("复制 helper 可执行文件失败")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&bin)?.permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&bin, perm)?;
    }

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>NPA Mail Notifier</string>
  <key>CFBundleDisplayName</key><string>NPA 邮箱通知</string>
  <key>CFBundleIdentifier</key><string>{bundle_id}</string>
  <key>CFBundleExecutable</key><string>npa-mail</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#,
        bundle_id = HELPER_BUNDLE_ID,
        version = env!("CARGO_PKG_VERSION"),
    );
    std::fs::write(contents.join("Info.plist"), plist).context("写 helper Info.plist 失败")?;

    // ad-hoc 签名：UNUserNotificationCenter 要求 bundle 有签名。
    let sign = std::process::Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app)
        .output();
    match sign {
        Ok(out) if out.status.success() => {}
        Ok(out) => tracing::warn!(
            "helper ad-hoc 签名失败（通知可能不显示）: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) => tracing::warn!("helper ad-hoc 签名失败: {e}"),
    }

    Ok(app)
}

/// helper 角色：轮询队列，显示通知，处理点击。
///
/// 由 `open <helper>.app --args notifier` 拉起。
pub fn notifier_main() -> Result<()> {
    // 首次运行会弹「是否允许通知」。这个请求放到后台线程：它等的是系统回调，
    // 不需要主线程 run loop，也不该挡住通知队列的处理。
    std::thread::spawn(|| {
        let granted = mac_usernotifications::blocking::request_auth();
        let ok = matches!(granted, Ok(true));
        if let Err(e) = write_status(ok) {
            tracing::warn!("写通知状态失败: {e:#}");
        }
        match granted {
            Ok(true) => {}
            Ok(false) => tracing::warn!("用户未授予通知权限"),
            Err(e) => tracing::warn!("申请通知权限失败: {e:?}"),
        }
    });

    let mut idle_since = Instant::now();
    loop {
        let pending = take_pending();
        if pending.is_empty() {
            if idle_since.elapsed() > HELPER_IDLE_TIMEOUT {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        idle_since = Instant::now();
        for notice in pending {
            show_and_wait(&notice);
        }
    }
    Ok(())
}

/// 通知权限状态文件：插件侧读它，好知道用户到底允不允许通知。
fn status_path() -> PathBuf {
    crate::config::mail_dir().join("notify-status.json")
}

/// 写权限状态。
fn write_status(granted: bool) -> Result<()> {
    let dir = crate::config::mail_dir();
    std::fs::create_dir_all(&dir).ok();
    let body = serde_json::json!({
        "authorized": granted,
        "checked_at": now_millis() as u64,
    });
    std::fs::write(status_path(), body.to_string()).context("写通知状态失败")?;
    Ok(())
}

/// 读权限状态（helper 没写过就返回 None）。
fn read_status() -> Option<bool> {
    let text = std::fs::read_to_string(status_path()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("authorized").and_then(|v| v.as_bool())
}

/// 取出队列里所有待处理的通知（取走即删除，避免重复处理）。
fn take_pending() -> Vec<QueuedNotice> {
    let dir = queue_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
        .collect();
    // 文件名带时间戳，按名字排序就是时间顺序。
    files.sort();

    let mut out = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        // 先删再处理：即使处理时崩溃，也不会重复弹通知。
        let _ = std::fs::remove_file(&path);
        if let Ok(notice) = serde_json::from_str::<QueuedNotice>(&text) {
            out.push(notice);
        }
    }
    out
}

/// 显示一条通知并等用户点击；点了「打开」或正文就打开链接。
fn show_and_wait(notice: &QueuedNotice) {
    let title = notice.title.clone();
    let body = notice.body.clone();
    let url = notice.url.clone();

    let result = mac_usernotifications::block_on_main(async move {
        let notification = mac_usernotifications::Notification::new()
            .title(title)
            .message(body)
            .action(mac_usernotifications::Action::button("open", "打开"))
            .timeout(NOTIFY_TIMEOUT);
        let handle = notification.send().await?;
        handle.response().await
    });

    match result {
        Ok(resp) => {
            if resp.is_default_action() || resp.action_identifier == "open" {
                open_url(&url);
            }
        }
        Err(e) => tracing::warn!("显示通知失败: {e:?}"),
    }
}

/// 兜底：用 AppleScript 显示通知（能送达，但没有点击回调）。
fn osascript(notice: &MailNotice) -> Result<()> {
    let body = if notice.url.trim().is_empty() {
        notice.body.clone()
    } else {
        format!("{}\n{}", notice.body, notice.url)
    };
    let script = format!(
        "display notification {} with title {}",
        applescript_string(&body),
        applescript_string(&notice.title)
    );
    std::process::Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("执行 osascript 失败")?;
    Ok(())
}

/// 把字符串转成 AppleScript 字符串字面量。
fn applescript_string(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// 当前时间戳（毫秒）。
fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
