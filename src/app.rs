// 插件运行期状态：账号、凭据、缓存、参数、事件广播。
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::{broadcast, Mutex, RwLock};

use crate::config::{self, Account, AccountsFile, Secrets};
use crate::store::Store;

static STATE: OnceLock<Arc<AppState>> = OnceLock::new();

/// 注册全局状态（MCP 工具与 Web API 都从这里拿）。
pub fn set_state(state: Arc<AppState>) {
    let _ = STATE.set(state);
}

/// 取全局状态。
pub fn state() -> Result<Arc<AppState>> {
    STATE
        .get()
        .cloned()
        .ok_or_else(|| anyhow!("插件状态尚未初始化"))
}

/// 插件参数（对应 NPA 设置页，也可以在 Web 页面里改）。
///
/// 参数只有一份真相：AppState.settings。任何一处改动都走
/// `AppState::update_settings`，落盘到 `~/.npa/mail/settings.json`，
/// 插件重启后仍然生效。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 收信轮询间隔（秒）。
    pub poll_interval_secs: u64,
    /// 是否弹系统通知。
    pub notify_enabled: bool,
    /// 通知显示 / 等待用户点击的时长（秒）。
    pub notify_timeout_secs: u64,
    /// 列表每页条数。
    pub page_size: usize,
    /// 是否允许局域网访问 Web 页面（默认只监听回环）。
    pub allow_lan: bool,
    /// 是否加载邮件正文里的远程图片（默认关闭，防追踪）。
    pub load_remote_images: bool,
    /// Web 页面端口。
    pub http_port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            poll_interval_secs: 60,
            notify_enabled: true,
            notify_timeout_secs: 3600,
            page_size: 50,
            allow_lan: false,
            load_remote_images: false,
            http_port: 56756,
        }
    }
}

impl Settings {
    /// 自报给 core 的参数值（全部是字符串）。
    pub fn values(&self) -> std::collections::BTreeMap<String, String> {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "poll_interval_secs".into(),
            self.poll_interval_secs.to_string(),
        );
        m.insert("notify_enabled".into(), self.notify_enabled.to_string());
        m.insert(
            "notify_timeout_secs".into(),
            self.notify_timeout_secs.to_string(),
        );
        m.insert("page_size".into(), self.page_size.to_string());
        m.insert("allow_lan".into(), self.allow_lan.to_string());
        m.insert(
            "load_remote_images".into(),
            self.load_remote_images.to_string(),
        );
        m.insert("http_port".into(), self.http_port.to_string());
        m
    }

    /// 应用参数变更（未声明的键忽略）。
    pub fn apply(&mut self, values: &std::collections::BTreeMap<String, String>) {
        for (key, raw) in values {
            let v = raw.trim();
            match key.as_str() {
                "poll_interval_secs" => {
                    if let Ok(n) = v.parse::<u64>() {
                        self.poll_interval_secs = n.clamp(10, 3600);
                    }
                }
                "notify_enabled" => self.notify_enabled = parse_bool(v),
                "notify_timeout_secs" => {
                    if let Ok(n) = v.parse::<u64>() {
                        self.notify_timeout_secs = n.clamp(30, 86400);
                    }
                }
                "page_size" => {
                    if let Ok(n) = v.parse::<usize>() {
                        self.page_size = n.clamp(10, 500);
                    }
                }
                "allow_lan" => self.allow_lan = parse_bool(v),
                "load_remote_images" => self.load_remote_images = parse_bool(v),
                "http_port" => {
                    if let Ok(n) = v.parse::<u16>() {
                        if n > 1024 {
                            self.http_port = n;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// 从磁盘读参数（文件不存在或坏了就用默认值）。
    pub fn load() -> Result<Self> {
        let path = config::settings_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => return Ok(Self::default()),
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(s) => Ok(s),
            Err(e) => {
                tracing::warn!("参数文件读不了（用默认值）: {e}");
                Ok(Self::default())
            }
        }
    }

    /// 落盘（先写临时文件再改名，避免写一半被读到）。
    pub fn save(&self) -> Result<()> {
        let path = config::settings_path();
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(self)?;
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, &path)?;
        crate::crypto::restrict_permissions(&path);
        Ok(())
    }
}

fn parse_bool(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// 服务器推给 Web 页面的事件（用 SSE 推送）。
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// 收到新邮件。
    NewMail {
        account_id: String,
        uid: u32,
        folder: String,
        subject: String,
        from: String,
        at: i64,
    },
    /// 一次同步完成。
    Synced {
        account_id: String,
        folder: String,
        new_count: usize,
        at: i64,
    },
    /// 出错。
    Error { message: String, at: i64 },
}

impl ServerEvent {
    pub fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

/// 全局状态。
pub struct AppState {
    pub accounts: RwLock<AccountsFile>,
    pub secrets: RwLock<Secrets>,
    pub store: Mutex<Store>,
    pub settings: RwLock<Settings>,
    /// 参数变了就敲一下：后台同步循环会立刻重新计时，新的轮询间隔马上生效。
    pub settings_changed: tokio::sync::Notify,
    pub started: Instant,
    pub events: broadcast::Sender<ServerEvent>,
}

impl AppState {
    /// 从磁盘载入状态。
    pub async fn load() -> Result<Arc<Self>> {
        config::ensure_mail_dir(&config::mail_dir())?;
        let accounts = config::load_accounts()?;
        let secrets = config::load_secrets()?;
        let store = Store::open(&config::db_path())?;
        let settings = Settings::load()?;
        let (events, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            accounts: RwLock::new(accounts),
            secrets: RwLock::new(secrets),
            store: Mutex::new(store),
            settings: RwLock::new(settings),
            settings_changed: tokio::sync::Notify::new(),
            started: Instant::now(),
            events,
        }))
    }

    /// 改参数：应用 → 落盘 → 通知后台任务。
    ///
    /// Web 页面与 NPA 设置页都走这里，两边看到的是同一份参数。
    pub async fn update_settings(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<Settings> {
        let updated = {
            let mut cur = self.settings.write().await;
            cur.apply(values);
            cur.save()?;
            cur.clone()
        };
        tracing::info!("参数已更新: {:?}", updated.values());
        self.settings_changed.notify_one();
        Ok(updated)
    }

    /// 同上，但入参是 JSON（Web 页面直接 POST 一个对象）。
    pub async fn update_settings_json(&self, values: &serde_json::Value) -> Result<Settings> {
        let mut map = std::collections::BTreeMap::new();
        if let Some(obj) = values.as_object() {
            for (k, v) in obj {
                let s = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                map.insert(k.clone(), s);
            }
        }
        self.update_settings(&map).await
    }

    /// 账号列表。
    pub async fn accounts(&self) -> Vec<Account> {
        self.accounts.read().await.accounts.clone()
    }

    /// 取账号。
    pub async fn account(&self, id: &str) -> Result<Account> {
        let file = self.accounts.read().await;
        config::find_account(&file, id)
            .cloned()
            .ok_or_else(|| anyhow!("账号不存在: {id}"))
    }

    /// 按邮箱取账号。
    pub async fn account_by_email(&self, email: &str) -> Option<Account> {
        let file = self.accounts.read().await;
        config::find_account_by_email(&file, email).cloned()
    }

    /// 新增或更新账号，并保存密码。
    pub async fn upsert_account(
        &self,
        account: Account,
        imap_password: Option<String>,
        smtp_password: Option<String>,
    ) -> Result<Account> {
        let id = account.id.clone();
        {
            let mut file = self.accounts.write().await;
            match file.accounts.iter_mut().find(|a| a.id == id) {
                Some(existing) => *existing = account.clone(),
                None => file.accounts.push(account.clone()),
            }
            config::save_accounts(&file)?;
        }
        if imap_password.is_some() || smtp_password.is_some() {
            let mut secrets = self.secrets.write().await;
            secrets.set_passwords(&id, imap_password.as_deref(), smtp_password.as_deref());
            config::save_secrets(&secrets)?;
        }
        Ok(account)
    }

    /// 删除账号（连同凭据与缓存）。
    pub async fn remove_account(&self, id: &str) -> Result<()> {
        {
            let mut file = self.accounts.write().await;
            file.accounts.retain(|a| a.id != id);
            config::save_accounts(&file)?;
        }
        {
            let mut secrets = self.secrets.write().await;
            config::purge_account_secrets(&mut secrets, id);
            config::save_secrets(&secrets)?;
        }
        let store = self.store.lock().await;
        store.purge_account(id)?;
        Ok(())
    }

    /// 取账号密码。
    pub async fn passwords(&self, account_id: &str) -> config::AccountSecrets {
        let secrets = self.secrets.read().await;
        secrets.get(account_id)
    }

    /// 广播事件（没有订阅者也不报错）。
    pub fn emit(&self, event: ServerEvent) {
        let _ = self.events.send(event);
    }

    /// 运行了多少秒。
    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn applies_poll_and_notify_timeout() {
        let mut s = Settings::default();
        s.apply(&map(&[
            ("poll_interval_secs", "30"),
            ("notify_timeout_secs", "120"),
            ("notify_enabled", "false"),
        ]));
        assert_eq!(s.poll_interval_secs, 30);
        assert_eq!(s.notify_timeout_secs, 120);
        assert!(!s.notify_enabled);
    }

    #[test]
    fn clamps_out_of_range_values() {
        let mut s = Settings::default();
        s.apply(&map(&[
            ("poll_interval_secs", "1"),      // 太小
            ("notify_timeout_secs", "99999"), // 太大
            ("page_size", "9999"),
        ]));
        assert_eq!(s.poll_interval_secs, 10);
        assert_eq!(s.notify_timeout_secs, 86400);
        assert_eq!(s.page_size, 500);
    }

    #[test]
    fn ignores_unknown_keys() {
        let mut s = Settings::default();
        let before = s.values();
        s.apply(&map(&[("nope", "1")]));
        assert_eq!(s.values(), before);
    }

    #[test]
    fn settings_round_trip_through_disk() {
        let mut s = Settings::default();
        s.apply(&map(&[
            ("poll_interval_secs", "45"),
            ("notify_timeout_secs", "900"),
        ]));
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.poll_interval_secs, 45);
        assert_eq!(back.notify_timeout_secs, 900);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        // 老版本写的参数文件没有 notify_timeout_secs，反序列化要能兜住。
        let s: Settings = serde_json::from_str(r#"{"poll_interval_secs": 90}"#).unwrap();
        assert_eq!(s.poll_interval_secs, 90);
        assert_eq!(
            s.notify_timeout_secs,
            Settings::default().notify_timeout_secs
        );
        assert_eq!(s.http_port, Settings::default().http_port);
    }
}
