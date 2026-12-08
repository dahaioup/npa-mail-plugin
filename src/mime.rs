// MIME 解析与构造。
//
// 收：mail-parser 解析 → 结构化信封 + 净化后的 HTML。
// 发：mail-builder 组装 → RFC5322 原始字节。
// HTML 净化用 ammonia：去掉 <script>、on* 事件、<iframe>、外链图片默认拦截由 Web UI 负责。
use anyhow::{anyhow, Result};
use mail_builder::headers::address::Address;
use mail_builder::MessageBuilder;
use serde::Serialize;

/// 附件元信息。
#[derive(Clone, Debug, Serialize)]
pub struct AttachmentMeta {
    pub name: String,
    pub mime: String,
    pub size: usize,
}

/// 解析后的邮件。
#[derive(Clone, Debug, Default)]
pub struct ParsedMail {
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub date: i64,
    pub message_id: String,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<AttachmentMeta>,
}

impl ParsedMail {
    /// 列表页摘要。
    pub fn snippet(&self) -> String {
        let src = if !self.text.trim().is_empty() {
            self.text.clone()
        } else if let Some(h) = &self.html {
            strip_tags(h)
        } else {
            String::new()
        };
        let flat: String = src
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        let trimmed = flat.trim();
        if trimmed.chars().count() > 140 {
            let head: String = trimmed.chars().take(140).collect();
            format!("{head}…")
        } else {
            trimmed.to_string()
        }
    }
}

/// 解析一封原始邮件。
pub fn parse(raw: &[u8]) -> Result<ParsedMail> {
    let msg = mail_parser::MessageParser::default()
        .parse(raw)
        .ok_or_else(|| anyhow!("邮件解析失败：内容不是合法的 MIME 消息"))?;

    let subject = msg.subject().unwrap_or("").trim().to_string();

    let (from_name, from_addr) = match msg.from().and_then(|l| l.first()) {
        Some(mb) => (
            mb.name().unwrap_or("").trim().to_string(),
            mb.address().unwrap_or("").trim().to_string(),
        ),
        None => (String::new(), String::new()),
    };

    let to = msg
        .to()
        .map(|list| {
            list.mailboxes()
                .filter_map(|mb| mb.address().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let cc = msg
        .cc()
        .map(|list| {
            list.mailboxes()
                .filter_map(|mb| mb.address().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let date = msg.date().map(|d| d.to_timestamp()).unwrap_or(0);
    let message_id = msg.message_id().unwrap_or("").trim().to_string();

    let text = msg.body_text(0).map(|t| t.to_string()).unwrap_or_default();
    let html_raw = msg.body_html(0).map(|h| h.to_string());

    let mut attachments = Vec::new();
    for part in msg.attachments() {
        let name = part
            .attachment_name()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "attachment".to_string());
        let mime = part
            .content_type()
            .map(|ct| {
                let sub = ct.subtype().unwrap_or("");
                format!("{}/{}", ct.ctype(), sub)
            })
            .unwrap_or_else(|| "application/octet-stream".to_string());
        attachments.push(AttachmentMeta {
            name,
            mime,
            size: part.decoded_len(),
        });
    }

    Ok(ParsedMail {
        subject,
        from_name,
        from_addr,
        to,
        cc,
        date,
        message_id,
        text,
        html: html_raw,
        attachments,
    })
}

/// HTML 净化：白名单标签/属性，剔除脚本与危险链接。
pub fn sanitize_html(html: &str) -> String {
    ammonia::Builder::new()
        // ammonia 默认白名单已允许 a[rel]，这里只补 target。
        .add_tag_attributes("a", ["target"])
        .add_tag_attributes("img", ["alt", "width", "height"])
        .add_generic_attributes(["style"])
        .url_relative(ammonia::UrlRelative::PassThrough)
        .clean(html)
        .to_string()
}

/// 去掉 HTML 标签，得到纯文本摘要。
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    // 常见实体
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// 组装一封待发邮件（UTF-8）。
pub fn build(
    from_name: Option<&str>,
    from_addr: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    text: &str,
    html: Option<&str>,
) -> Result<Vec<u8>> {
    if to.is_empty() {
        anyhow::bail!("收件人不能为空");
    }
    let mut builder = MessageBuilder::new();
    builder = builder.from(Address::new_address(
        from_name.filter(|s| !s.trim().is_empty()),
        from_addr.trim(),
    ));
    for addr in to {
        builder = builder.to(Address::new_address(None::<&str>, addr.trim()));
    }
    for addr in cc {
        builder = builder.cc(Address::new_address(None::<&str>, addr.trim()));
    }
    builder = builder.subject(subject.to_string());
    builder = builder.text_body(text.to_string());
    if let Some(h) = html {
        if !h.trim().is_empty() {
            builder = builder.html_body(h.to_string());
        }
    }
    builder
        .write_to_vec()
        .map_err(|e| anyhow!("构造邮件失败: {e}"))
}

/// 粗略校验邮箱地址。
pub fn is_valid_email(addr: &str) -> bool {
    let a = addr.trim();
    if a.is_empty() || a.len() > 320 {
        return false;
    }
    let mut parts = a.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return false;
    }
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !a.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "From: Alice <alice@example.com>\r\n\
                       To: Bob <bob@example.com>\r\n\
                       Subject: 你好\r\n\
                       Date: Mon, 01 Jan 2024 10:00:00 +0800\r\n\
                       Content-Type: text/plain; charset=utf-8\r\n\
                       \r\n\
                       正文内容\r\n";

    #[test]
    fn parses_headers_and_body() {
        let m = parse(RAW.as_bytes()).unwrap();
        assert_eq!(m.subject, "你好");
        assert_eq!(m.from_addr, "alice@example.com");
        assert_eq!(m.from_name, "Alice");
        assert_eq!(m.to, vec!["bob@example.com".to_string()]);
        assert!(m.text.contains("正文内容"));
        assert!(m.date > 0);
    }

    #[test]
    fn builds_message() {
        let raw = build(
            Some("我"),
            "me@example.com",
            &["you@example.com".to_string()],
            &[],
            "主题",
            "内容",
            None,
        )
        .unwrap();
        let m = parse(&raw).unwrap();
        assert_eq!(m.subject, "主题");
        assert_eq!(m.from_addr, "me@example.com");
        assert_eq!(m.to, vec!["you@example.com".to_string()]);
    }

    #[test]
    fn rejects_bad_email() {
        assert!(!is_valid_email("no-at-sign"));
        assert!(!is_valid_email("a@b@c.com"));
        assert!(is_valid_email("a@b.com"));
    }

    #[test]
    fn sanitizes_script() {
        let out = sanitize_html("<script>alert(1)</script><p>ok</p>");
        assert!(!out.contains("script"));
        assert!(out.contains("<p>ok</p>"));
    }
}
