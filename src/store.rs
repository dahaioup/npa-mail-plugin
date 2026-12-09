// 本地缓存（SQLite）。
//
// IMAP 服务器上的邮件是权威源，这里缓存是为了：秒开列表、离线可读、按账号分文件夹查看、
// 以及在没有 IMAP 连接时也能给出概览。缓存只存信封 + 正文纯文本/净化后的 HTML 摘要。
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

/// 缓存里的一封邮件。
#[derive(Clone, Debug, Serialize)]
pub struct CachedMessage {
    pub account_id: String,
    pub folder: String,
    pub uid: i64,
    pub message_id: String,
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    pub to_addr: String,
    pub date: i64,
    pub snippet: String,
    pub has_html: bool,
    pub size: i64,
    pub read: bool,
    pub flagged: bool,
    pub attachments: i64,
    pub received_at: i64,
}

/// SQLite 句柄（内部包 Mutex 由上层负责）。
pub struct Store {
    conn: Connection,
}

impl Store {
    /// 打开（并在必要时创建）缓存库。
    pub fn open(path: &std::path::Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS messages (
                account_id  TEXT NOT NULL,
                folder      TEXT NOT NULL,
                uid         INTEGER NOT NULL,
                message_id  TEXT NOT NULL DEFAULT '',
                subject     TEXT NOT NULL DEFAULT '',
                from_name   TEXT NOT NULL DEFAULT '',
                from_addr   TEXT NOT NULL DEFAULT '',
                to_addr     TEXT NOT NULL DEFAULT '',
                date        INTEGER NOT NULL DEFAULT 0,
                snippet     TEXT NOT NULL DEFAULT '',
                has_html    INTEGER NOT NULL DEFAULT 0,
                size        INTEGER NOT NULL DEFAULT 0,
                read        INTEGER NOT NULL DEFAULT 0,
                flagged     INTEGER NOT NULL DEFAULT 0,
                attachments INTEGER NOT NULL DEFAULT 0,
                received_at INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (account_id, folder, uid)
            );
            CREATE INDEX IF NOT EXISTS idx_msg_acct_folder_date
                ON messages(account_id, folder, date DESC);
            CREATE TABLE IF NOT EXISTS meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS bodies (
                account_id TEXT NOT NULL,
                folder     TEXT NOT NULL,
                uid        INTEGER NOT NULL,
                text       TEXT NOT NULL DEFAULT '',
                html       TEXT NOT NULL DEFAULT '',
                cc         TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (account_id, folder, uid)
            );
            CREATE TABLE IF NOT EXISTS attachments (
                account_id TEXT NOT NULL,
                folder     TEXT NOT NULL,
                uid        INTEGER NOT NULL,
                idx        INTEGER NOT NULL,
                name       TEXT NOT NULL DEFAULT '',
                mime       TEXT NOT NULL DEFAULT '',
                size       INTEGER NOT NULL DEFAULT 0,
                inline     INTEGER NOT NULL DEFAULT 0,
                cid        TEXT NOT NULL DEFAULT '',
                data       BLOB,
                PRIMARY KEY (account_id, folder, uid, idx)
            );
            "#,
        )?;
        Ok(Self { conn })
    }

    /// 写入/更新一封邮件。
    pub fn upsert(&self, m: &CachedMessage) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO messages
                (account_id, folder, uid, message_id, subject, from_name, from_addr, to_addr,
                 date, snippet, has_html, size, read, flagged, attachments, received_at)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
               ON CONFLICT(account_id, folder, uid) DO UPDATE SET
                 message_id=excluded.message_id, subject=excluded.subject,
                 from_name=excluded.from_name, from_addr=excluded.from_addr,
                 to_addr=excluded.to_addr, date=excluded.date, snippet=excluded.snippet,
                 has_html=excluded.has_html, size=excluded.size,
                 read=excluded.read, flagged=excluded.flagged,
                 attachments=excluded.attachments"#,
            params![
                m.account_id,
                m.folder,
                m.uid,
                m.message_id,
                m.subject,
                m.from_name,
                m.from_addr,
                m.to_addr,
                m.date,
                m.snippet,
                m.has_html as i64,
                m.size,
                m.read as i64,
                m.flagged as i64,
                m.attachments,
                m.received_at
            ],
        )?;
        Ok(())
    }

    /// 列出邮件（按时间倒序）。
    pub fn list(
        &self,
        account_id: &str,
        folder: &str,
        limit: usize,
        offset: usize,
        unread_only: bool,
        search: Option<&str>,
    ) -> Result<Vec<CachedMessage>> {
        let mut sql = String::from(
            "SELECT account_id, folder, uid, message_id, subject, from_name, from_addr, to_addr, \
             date, snippet, has_html, size, read, flagged, attachments, received_at \
             FROM messages WHERE account_id = ?1 AND folder = ?2",
        );
        if unread_only {
            sql.push_str(" AND read = 0");
        }
        if let Some(q) = search {
            let q = q.trim();
            if !q.is_empty() {
                sql.push_str(" AND (subject LIKE ?3 OR from_addr LIKE ?3 OR from_name LIKE ?3 OR snippet LIKE ?3)");
            }
        }
        sql.push_str(" ORDER BY date DESC, uid DESC LIMIT ?4 OFFSET ?5");

        let mut stmt = self.conn.prepare(&sql)?;
        let like = format!("%{}%", search.unwrap_or("").trim());
        let rows = stmt.query_map(
            params![account_id, folder, like, limit as i64, offset as i64],
            |row| {
                Ok(CachedMessage {
                    account_id: row.get::<_, String>(0)?,
                    folder: row.get::<_, String>(1)?,
                    uid: row.get::<_, i64>(2)?,
                    message_id: row.get::<_, String>(3)?,
                    subject: row.get::<_, String>(4)?,
                    from_name: row.get::<_, String>(5)?,
                    from_addr: row.get::<_, String>(6)?,
                    to_addr: row.get::<_, String>(7)?,
                    date: row.get::<_, i64>(8)?,
                    snippet: row.get::<_, String>(9)?,
                    has_html: row.get::<_, i64>(10)? != 0,
                    size: row.get::<_, i64>(11)?,
                    read: row.get::<_, i64>(12)? != 0,
                    flagged: row.get::<_, i64>(13)? != 0,
                    attachments: row.get::<_, i64>(14)?,
                    received_at: row.get::<_, i64>(15)?,
                })
            },
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 取一封缓存邮件。
    pub fn get(&self, account_id: &str, folder: &str, uid: i64) -> Result<Option<CachedMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT account_id, folder, uid, message_id, subject, from_name, from_addr, to_addr, \
             date, snippet, has_html, size, read, flagged, attachments, received_at \
             FROM messages WHERE account_id=?1 AND folder=?2 AND uid=?3",
        )?;
        let mut rows = stmt.query(params![account_id, folder, uid])?;
        if let Some(row) = rows.next()? {
            Ok(Some(CachedMessage {
                account_id: row.get::<_, String>(0)?,
                folder: row.get::<_, String>(1)?,
                uid: row.get::<_, i64>(2)?,
                message_id: row.get::<_, String>(3)?,
                subject: row.get::<_, String>(4)?,
                from_name: row.get::<_, String>(5)?,
                from_addr: row.get::<_, String>(6)?,
                to_addr: row.get::<_, String>(7)?,
                date: row.get::<_, i64>(8)?,
                snippet: row.get::<_, String>(9)?,
                has_html: row.get::<_, i64>(10)? != 0,
                size: row.get::<_, i64>(11)?,
                read: row.get::<_, i64>(12)? != 0,
                flagged: row.get::<_, i64>(13)? != 0,
                attachments: row.get::<_, i64>(14)?,
                received_at: row.get::<_, i64>(15)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// 设置已读/星标状态。
    pub fn set_flag(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
        column: &str,
        value: bool,
    ) -> Result<()> {
        let sql = match column {
            "read" => "UPDATE messages SET read=?4 WHERE account_id=?1 AND folder=?2 AND uid=?3",
            "flagged" => {
                "UPDATE messages SET flagged=?4 WHERE account_id=?1 AND folder=?2 AND uid=?3"
            }
            other => anyhow::bail!("未知标记列: {other}"),
        };
        self.conn
            .execute(sql, params![account_id, folder, uid, value as i64])?;
        Ok(())
    }

    /// 删除一封缓存邮件。
    #[allow(dead_code)]
    pub fn delete(&self, account_id: &str, folder: &str, uid: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM messages WHERE account_id=?1 AND folder=?2 AND uid=?3",
            params![account_id, folder, uid],
        )?;
        Ok(())
    }

    /// 某账号某文件夹的邮件总数。
    pub fn count(&self, account_id: &str, folder: &str) -> Result<i64> {
        let mut stmt = self
            .conn
            .prepare("SELECT COUNT(*) FROM messages WHERE account_id=?1 AND folder=?2")?;
        Ok(stmt.query_row(params![account_id, folder], |r| r.get(0))?)
    }

    /// 某账号所有文件夹的邮件数（概览用）。
    pub fn counts_by_folder(&self, account_id: &str) -> Result<Vec<(String, i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT folder, COUNT(*), SUM(CASE WHEN read=0 THEN 1 ELSE 0 END) \
             FROM messages WHERE account_id=?1 GROUP BY folder",
        )?;
        let rows = stmt.query_map(params![account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 读取元数据。
    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare("SELECT value FROM meta WHERE key=?1")?;
        Ok(stmt
            .query_row(params![key], |r| r.get::<_, String>(0))
            .optional()?)
    }

    /// 写入元数据。
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// 清理某个账号的全部缓存。
    pub fn purge_account(&self, account_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM messages WHERE account_id=?1",
            params![account_id],
        )?;
        self.conn.execute(
            "DELETE FROM bodies WHERE account_id=?1",
            params![account_id],
        )?;
        self.conn.execute(
            "DELETE FROM attachments WHERE account_id=?1",
            params![account_id],
        )?;
        Ok(())
    }

    /// 写入正文缓存。
    pub fn put_body(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
        text: &str,
        html: Option<&str>,
        cc: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO bodies(account_id, folder, uid, text, html, cc) VALUES(?1,?2,?3,?4,?5,?6) \
             ON CONFLICT(account_id, folder, uid) DO UPDATE SET text=excluded.text, html=excluded.html, cc=excluded.cc",
            params![account_id, folder, uid, text, html.unwrap_or(""), cc],
        )?;
        Ok(())
    }

    /// 读取正文缓存。
    pub fn get_body(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
    ) -> Result<Option<(String, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT text, html, cc FROM bodies WHERE account_id=?1 AND folder=?2 AND uid=?3",
        )?;
        let mut rows = stmt.query(params![account_id, folder, uid])?;
        if let Some(row) = rows.next()? {
            Ok(Some((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            )))
        } else {
            Ok(None)
        }
    }

    /// 写入一封邮件的附件（先清掉旧记录，再整份写入）。
    pub fn put_attachments(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
        attachments: &[crate::mime::Attachment],
    ) -> Result<()> {
        self.conn.execute(
            "DELETE FROM attachments WHERE account_id=?1 AND folder=?2 AND uid=?3",
            params![account_id, folder, uid],
        )?;
        let mut stmt = self.conn.prepare(
            "INSERT INTO attachments(account_id, folder, uid, idx, name, mime, size, inline, cid, data) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        )?;
        for att in attachments {
            stmt.execute(params![
                account_id,
                folder,
                uid,
                att.meta.idx as i64,
                att.meta.name,
                att.meta.mime,
                att.meta.size as i64,
                att.meta.inline as i64,
                att.meta.cid.clone().unwrap_or_default(),
                att.data,
            ])?;
        }
        Ok(())
    }

    /// 列出某封邮件的附件元信息（不含内容）。
    pub fn list_attachments(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
    ) -> Result<Vec<crate::mime::AttachmentMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT idx, name, mime, size, inline, cid FROM attachments \
             WHERE account_id=?1 AND folder=?2 AND uid=?3 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![account_id, folder, uid], |r| {
            let cid: String = r.get(5)?;
            Ok(crate::mime::AttachmentMeta {
                idx: r.get::<_, i64>(0)? as usize,
                name: r.get(1)?,
                mime: r.get(2)?,
                size: r.get::<_, i64>(3)? as usize,
                inline: r.get::<_, i64>(4)? != 0,
                cid: if cid.is_empty() { None } else { Some(cid) },
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 取一个附件的内容。
    pub fn get_attachment(
        &self,
        account_id: &str,
        folder: &str,
        uid: i64,
        idx: usize,
    ) -> Result<Option<(crate::mime::AttachmentMeta, Vec<u8>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT idx, name, mime, size, inline, cid, data FROM attachments \
             WHERE account_id=?1 AND folder=?2 AND uid=?3 AND idx=?4",
        )?;
        let mut rows = stmt.query(params![account_id, folder, uid, idx as i64])?;
        if let Some(row) = rows.next()? {
            let cid: String = row.get(5)?;
            let meta = crate::mime::AttachmentMeta {
                idx: row.get::<_, i64>(0)? as usize,
                name: row.get(1)?,
                mime: row.get(2)?,
                size: row.get::<_, i64>(3)? as usize,
                inline: row.get::<_, i64>(4)? != 0,
                cid: if cid.is_empty() { None } else { Some(cid) },
            };
            let data: Vec<u8> = row.get(6).unwrap_or_default();
            Ok(Some((meta, data)))
        } else {
            Ok(None)
        }
    }
}
