// 后台收信：按设定间隔轮询 IMAP，收到新邮件就广播事件 + 弹系统通知。
//
// 轮询而不是 IMAP IDLE 的原因：IDLE 在很多国内企业邮箱服务器上不稳（连接被回收、
// 心跳超时），而 60 秒一轮的 POLL 在实测中更可靠。IDLE 留作后续可选优化。
use std::sync::Arc;
use std::time::Duration;

use crate::app::{AppState, ServerEvent};

/// 启动后台同步任务。
pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        // 启动后先缓一下：让 NPA 的握手和 Web 服务先就绪。
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            let accounts = state.accounts().await;
            for account in accounts {
                let folder = account.inbox.clone();
                match crate::service::sync_account(&state, &account.id, &folder).await {
                    Ok(report) => {
                        tracing::info!(
                            account = %account.email,
                            folder = %report.folder,
                            new = report.new_count,
                            total = report.total,
                            "同步完成"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(account = %account.email, error = %e, "同步失败");
                        state.emit(ServerEvent::Error {
                            message: format!("{} 同步失败: {e}", account.email),
                            at: ServerEvent::now(),
                        });
                    }
                }
            }
            // 等下一轮。参数（在 Web 页面里改了轮询间隔）会立刻打断这个等待，
            // 所以新间隔不用等旧间隔走完才生效。
            let interval = {
                let s = state.settings.read().await;
                s.poll_interval_secs.clamp(10, 3600)
            };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
                _ = state.settings_changed.notified() => {
                    tracing::info!("参数变了，重新按新间隔计时");
                }
            }
        }
    });
}
