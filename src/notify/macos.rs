// macOS 的系统通知。
//
// macOS 26 上老的 NSUserNotificationCenter 接口已经被系统拒收（`Legacy client ... You can't mix
// modern clients with legacy clients.`），只有 UNUserNotificationCenter 能用，而它要求：
//   1) 进程必须带 bundle id（`NSBundle::mainBundle().bundleIdentifier` 不能为空）；
//   2) .app 要放在系统认可的位置并由 LaunchServices 启动；
//   3) 通知的回调（用户点了通知）要在主线程的 run loop 里派发；
//   4) 点通知会让系统给应用发 `rapp`（激活）事件，应用必须跑着 AppKit 的事件循环去响应它，
//      否则系统等不到回应会超时（`errAETimeout`），然后退回「选择打开方式」的弹窗。
//
// 所以这里用「helper」的办法：
//   - 插件把通知写进队列目录 `~/.npa/mail/notify-queue/`；
//   - 拉起 helper .app（`NPA Mail Notifier.app`，里面装的就是本插件这份二进制，
//     以 `notifier` 子命令启动），helper 是带 bundle id 的 AppKit 进程，能正常显示通知；
//   - helper 主线程跑 NSApplication 事件循环（响应 rapp 与通知回调），
//     后台线程轮询队列目录，取到通知就显示，等用户点击后打开链接，处理完删掉队列文件。
//
// helper 装不上时退回 osascript（能送达，不能点击跳转）。
use super::{open_url, MailNotice};
use anyhow::{anyhow, Context, Result};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// helper .app 的文件名与 bundle id。
const HELPER_APP_NAME: &str = "NPA Mail Notifier.app";
const HELPER_BUNDLE_ID: &str = "com.npa.mail.notifier";
/// helper 空闲多久之后自动退出（秒）。退出前会先删掉 PID 文件，插件下次能重新拉起。
const HELPER_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// 通知等待用户操作的超时时间。太短的话，用户过一会儿再点通知中心的通知就点不动了。
/// Web 页面里改「通知显示时长」后，每条通知按实际值走（0 表示用这个默认值）。
const DEFAULT_NOTIFY_TIMEOUT: Duration = Duration::from_secs(3600);
/// 轮询队列的间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 当前还有几条通知在等用户点击。
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// 队列里的一条通知。
#[derive(Serialize, Deserialize, Clone)]
struct QueuedNotice {
    title: String,
    body: String,
    url: String,
    /// 等待用户点击的时长（秒）；0 表示用默认。
    #[serde(default)]
    timeout_secs: u64,
}

/// 队列目录：~/.npa/mail/notify-queue
fn queue_dir() -> PathBuf {
    crate::config::mail_dir().join("notify-queue")
}

/// helper 的 PID 文件：插件靠它判断 helper 是否已经在跑。
fn helper_pid_path() -> PathBuf {
    crate::config::mail_dir().join("notify-helper.pid")
}

/// 上一次显示过的通知：helper 被「点通知」唤起时靠它把链接打开。
fn last_notice_path() -> PathBuf {
    crate::config::mail_dir().join("notify-last.json")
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
        timeout_secs: notice.timeout_secs,
    })?;
    std::fs::write(&tmp, &payload).context("写通知队列失败")?;
    std::fs::rename(&tmp, &target).context("投递通知队列失败")?;

    // helper 已经在跑就不用再 open 了：
    // 每 open 一次就是给系统发一次 rapp 事件，helper 要是没及时回应，系统会弹「选择打开方式」。
    if !helper_running() {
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

        launch_helper(&app).or_else(|e| {
            tracing::warn!("拉起通知 helper 失败，改用 osascript: {e:#}");
            osascript(notice)
        })?;
    }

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

/// helper 是否正在运行。
fn helper_running() -> bool {
    let Ok(text) = std::fs::read_to_string(helper_pid_path()) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<i32>() else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // kill(pid, 0) 只是探活，不会真的发信号。
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    // EPERM 说明进程还在，只是我们没权限发信号。
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 拉起 helper（已运行时会直接激活它，它自己会轮询队列）。
fn launch_helper(app: &Path) -> Result<()> {
    let status = std::process::Command::new("open")
        .arg("-g")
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
/// 由 `open <helper>.app --args notifier` 拉起，也可能是用户点通知时被系统唤起。
pub fn notifier_main() -> Result<()> {
    // 记下自己的 PID，插件侧靠它判断「helper 已经在跑」，避免反复 open 触发系统弹窗。
    let _ = std::fs::write(helper_pid_path(), std::process::id().to_string());

    // 队列处理、权限申请都放后台线程：主线程要留给 AppKit 的事件循环。
    std::thread::spawn(worker_main);

    // 主线程：把 helper 变成一个真正的 Cocoa 应用。
    // 用户点通知时，系统会给应用发 `rapp` 激活事件并等它回应；
    // 没有事件循环的话系统会超时，然后弹出「选择打开方式 / 编辑脚本」的窗口。
    let mtm = MainThreadMarker::new().ok_or_else(|| anyhow!("通知 helper 必须在主线程启动"))?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    tracing::info!("通知 helper 已启动，等待新邮件");
    app.run(); // 正常不会返回
    Ok(())
}

/// 后台线程：申请通知权限 + 轮询队列。
fn worker_main() {
    // 首次运行会弹「是否允许通知」。这个请求放到另一个后台线程：它等的是系统回调，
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

    // 被「点通知」唤起时（不是插件拉起来的），把上次的链接打开。
    handle_launch_by_click();

    let mut idle_since = Instant::now();
    loop {
        let pending = take_pending();
        if pending.is_empty() {
            // 通知还在等用户点击的时候不能退出，退出后用户再点就没人接了。
            if idle_since.elapsed() > HELPER_IDLE_TIMEOUT && IN_FLIGHT.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(POLL_INTERVAL);
            continue;
        }
        idle_since = Instant::now();
        for notice in pending {
            IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                show_and_wait(&notice);
                IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }

    // 空闲退出：清掉 PID 文件，插件下次能重新拉起。
    let _ = std::fs::remove_file(helper_pid_path());
    std::process::exit(0);
}

/// 被通知点击唤起时（队列里没有新通知，但留着上次的通知记录），把链接打开。
fn handle_launch_by_click() {
    if queue_has_pending() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(last_notice_path()) else {
        return;
    };
    let Ok(notice) = serde_json::from_str::<QueuedNotice>(&text) else {
        return;
    };
    let _ = std::fs::remove_file(last_notice_path());
    if !notice.url.trim().is_empty() {
        tracing::info!("通知被点击，打开链接: {}", notice.url);
        open_url(&notice.url);
    }
}

/// 队列里还有没有待处理的条目。
fn queue_has_pending() -> bool {
    std::fs::read_dir(queue_dir())
        .map(|entries| entries.flatten().next().is_some())
        .unwrap_or(false)
}

/// 记下刚显示的通知（helper 被点通知唤起时要用）。
fn write_last_notice(notice: &QueuedNotice) {
    if let Ok(text) = serde_json::to_vec_pretty(notice) {
        let _ = std::fs::write(last_notice_path(), text);
    }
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
///
/// 通知的回调在主线程派发，所以这里必须有一个正在跑的主 run loop（主线程在 NSApp.run() 里）。
fn show_and_wait(notice: &QueuedNotice) {
    write_last_notice(notice);
    let url = notice.url.clone();

    // 主 run loop 起来的瞬间可能比队列处理晚一点，失败就重试一会儿。
    let timeout = if notice.timeout_secs == 0 {
        DEFAULT_NOTIFY_TIMEOUT
    } else {
        Duration::from_secs(notice.timeout_secs)
    };
    for _ in 0..100 {
        let title = notice.title.clone();
        let body = notice.body.clone();
        let result = mac_usernotifications::block_on_current(async move {
            let notification = mac_usernotifications::Notification::new()
                .title(title)
                .message(body)
                .action(mac_usernotifications::Action::button("open", "打开"))
                .default_sound()
                .timeout(timeout);
            let handle = notification.send().await?;
            handle.response().await
        });

        match result {
            Ok(Ok(resp)) => {
                if resp.is_default_action() || resp.action_identifier == "open" {
                    let _ = std::fs::remove_file(last_notice_path());
                    tracing::info!("通知被点击，打开链接: {url}");
                    open_url(&url);
                }
                return;
            }
            Ok(Err(e)) => {
                tracing::warn!("显示通知失败: {e:?}");
                return;
            }
            Err(_) => {
                // 主 run loop 还没跑起来，等一下再试。
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    tracing::warn!("主线程事件循环一直没起来，放弃这条通知");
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
