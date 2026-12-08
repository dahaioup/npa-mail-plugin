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

/// 插件参数（对应 NPA 设置页）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    /// 收信轮询间隔（秒）。
    pub poll_interval_secs: u64,
    /// 是否弹系统通知。
    pub notify_enabled: bool,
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
        m.insert("page_size".into(), self.page_size.to_string());
        m.insert("allow_lan".into(), self.allow_lan.to_string());
        m.insert(
            "load_remote_images".into(),
            self.load_remote_images.to_string(),
        );
        m.insert("http_port".into(), self.http_port.to_string());
        m
    }

    /// 应用 core 下发的参数变更（未声明的键忽略）。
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
        let (events, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            accounts: RwLock::new(accounts),
            secrets: RwLock::new(secrets),
            store: Mutex::new(store),
            settings: RwLock::new(Settings::default()),
            started: Instant::now(),
            events,
        }))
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
