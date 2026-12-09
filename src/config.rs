// 账号配置与凭据。
//
// 目录布局（默认 ~/.npa/mail，可用 NPA_DATA_DIR 改数据目录）：
//   accounts.json  账号配置（不含密码，明文可读）
//   secrets.enc    加密后的密码（AES-256-GCM）
//   mail.key       加密密钥（0600）
//   cache.sqlite3  本地邮件缓存
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 数据目录：NPA_DATA_DIR > $HOME/.npa
pub fn data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("NPA_DATA_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v.trim());
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".npa");
        }
    }
    PathBuf::from(".npa")
}

/// 插件自己的数据目录。
pub fn mail_dir() -> PathBuf {
    data_dir().join("mail")
}

pub fn accounts_path() -> PathBuf {
    mail_dir().join("accounts.json")
}

pub fn secrets_path() -> PathBuf {
    mail_dir().join("secrets.enc")
}

pub fn key_path() -> PathBuf {
    mail_dir().join("mail.key")
}

pub fn db_path() -> PathBuf {
    mail_dir().join("cache.sqlite3")
}

/// 插件参数文件（Web 页面与 NPA 设置页共用的那份落地位置）。
pub fn settings_path() -> PathBuf {
    mail_dir().join("settings.json")
}

/// TLS 模式。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    /// 隐式 TLS（IMAP 993 / SMTP 465）：连接即加密。
    Implicit,
    /// STARTTLS（IMAP 143 / SMTP 587）：先明文握手再升级。
    Starttls,
    /// 不加密（仅本机调试用）。
    None,
}

impl TlsMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            TlsMode::Implicit => "implicit",
            TlsMode::Starttls => "starttls",
            TlsMode::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "implicit" | "tls" | "ssl" | "465" | "993" => Some(TlsMode::Implicit),
            "starttls" | "587" | "143" => Some(TlsMode::Starttls),
            "none" | "plain" | "25" => Some(TlsMode::None),
            _ => None,
        }
    }

    /// 是否需要我们自己套 TLS（隐式模式）。
    #[allow(dead_code)]
    pub fn is_implicit(&self) -> bool {
        matches!(self, TlsMode::Implicit)
    }
}

/// 收/发服务器配置。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// TLS 模式。
    #[serde(default = "default_tls_mode")]
    pub tls: TlsMode,
    /// 登录用户名；空 = 用账号邮箱。
    #[serde(default)]
    pub username: String,
    /// TLS 证书校验用的域名；空 = 用 host。
    ///
    /// 有些企业邮箱的接入域名只是 CNAME（如 imap.example.com → mail.example.net），
    /// 服务器证书只对真实域名有效，这时把真实域名填这里即可。
    #[serde(default)]
    pub server_name: String,
}

fn default_tls_mode() -> TlsMode {
    TlsMode::Implicit
}

impl ServerConfig {
    pub fn effective_username(&self, email: &str) -> String {
        if self.username.trim().is_empty() {
            email.to_string()
        } else {
            self.username.trim().to_string()
        }
    }

    /// 证书校验用的域名（server_name 优先）。
    pub fn tls_name(&self) -> &str {
        let s = self.server_name.trim();
        if s.is_empty() {
            self.host.trim()
        } else {
            s
        }
    }
}

/// 一个邮箱账号。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    /// 稳定 id（用于 URL 深链与缓存主键）。
    pub id: String,
    /// 邮箱地址。
    pub email: String,
    /// 显示名。
    #[serde(default)]
    pub name: String,
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    /// 该账号是否发系统通知。
    #[serde(default = "default_true")]
    pub notify: bool,
    /// 默认收件夹。
    #[serde(default = "default_inbox")]
    pub inbox: String,
}

fn default_true() -> bool {
    true
}

fn default_inbox() -> String {
    "INBOX".to_string()
}

impl Account {
    pub fn display(&self) -> String {
        if self.name.trim().is_empty() {
            self.email.clone()
        } else {
            format!("{} <{}>", self.name, self.email)
        }
    }
}

/// 账号配置文件内容（明文部分）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountsFile {
    #[serde(default)]
    pub accounts: Vec<Account>,
}

/// 单个账号的机密信息。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountSecrets {
    #[serde(default)]
    pub imap_password: String,
    #[serde(default)]
    pub smtp_password: String,
}

/// 机密信息集合：account id → 机密。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountSecrets>,
}

impl Secrets {
    pub fn get(&self, account_id: &str) -> AccountSecrets {
        self.accounts.get(account_id).cloned().unwrap_or_default()
    }

    pub fn set_passwords(&mut self, account_id: &str, imap: Option<&str>, smtp: Option<&str>) {
        let entry = self.accounts.entry(account_id.to_string()).or_default();
        if let Some(p) = imap {
            entry.imap_password = p.to_string();
        }
        if let Some(p) = smtp {
            entry.smtp_password = p.to_string();
        }
    }
}

/// 生成一个短 id（时间戳 + 随机后缀）。
pub fn new_account_id() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let rand = crate::crypto::random_bytes(3).unwrap_or_default();
    format!(
        "acc_{ts}_{}",
        rand.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

/// 读账号配置；文件不存在返回空配置。
pub fn load_accounts() -> anyhow::Result<AccountsFile> {
    let path = accounts_path();
    if !path.exists() {
        return Ok(AccountsFile::default());
    }
    let raw = std::fs::read(&path)?;
    if raw.is_empty() {
        return Ok(AccountsFile::default());
    }
    let parsed: AccountsFile = serde_json::from_slice(&raw)?;
    Ok(parsed)
}

/// 写账号配置。
pub fn save_accounts(file: &AccountsFile) -> anyhow::Result<()> {
    let dir = mail_dir();
    std::fs::create_dir_all(&dir)?;
    let path = accounts_path();
    let raw = serde_json::to_vec_pretty(file)?;
    std::fs::write(&path, raw)?;
    crate::crypto::restrict_permissions(&path);
    Ok(())
}

/// 读机密信息（解密）。
pub fn load_secrets() -> anyhow::Result<Secrets> {
    let path = secrets_path();
    if !path.exists() {
        return Ok(Secrets::default());
    }
    let key = crate::crypto::load_or_create_key(&key_path())?;
    let raw = std::fs::read(&path)?;
    if raw.is_empty() {
        return Ok(Secrets::default());
    }
    let plain = crate::crypto::open(&key, &raw)?;
    Ok(serde_json::from_slice(&plain)?)
}

/// 写机密信息（加密）。
pub fn save_secrets(secrets: &Secrets) -> anyhow::Result<()> {
    let dir = mail_dir();
    std::fs::create_dir_all(&dir)?;
    let key = crate::crypto::load_or_create_key(&key_path())?;
    let plain = serde_json::to_vec_pretty(secrets)?;
    let cipher = crate::crypto::seal(&key, &plain)?;
    let path = secrets_path();
    std::fs::write(&path, cipher)?;
    crate::crypto::restrict_permissions(&path);
    Ok(())
}

/// 删除账号时清理它的机密。
pub fn purge_account_secrets(secrets: &mut Secrets, account_id: &str) {
    secrets.accounts.remove(account_id);
}

/// 从配置里找账号。
pub fn find_account<'a>(file: &'a AccountsFile, id: &str) -> Option<&'a Account> {
    file.accounts.iter().find(|a| a.id == id)
}

/// 从配置里找账号（按邮箱）。
pub fn find_account_by_email<'a>(file: &'a AccountsFile, email: &str) -> Option<&'a Account> {
    let needle = email.trim().to_ascii_lowercase();
    file.accounts
        .iter()
        .find(|a| a.email.trim().to_ascii_lowercase() == needle)
}

/// 目录是否存在（读配置前先确保）。
pub fn ensure_mail_dir(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(path)?;
    Ok(())
}
