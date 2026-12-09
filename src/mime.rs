// MIME 解析与构造。
//
// 收：mail-parser 解析 → 结构化信封 + 净化后的 HTML + 附件（含内容）。
// 发：mail-builder 组装 → RFC5322 原始字节。
// HTML 净化用 ammonia：去掉 <script>、on* 事件、<iframe>、外链图片默认拦截由 Web UI 负责。
//
// 附件这块踩过的坑（真实企业邮箱的邮件长这样）：
//   Content-Type: application/octet-stream; \r\n\tname="=?UTF-8?B?...?="
//   Content-Disposition: attachment; \r\n\tfilename="=?UTF-8?B?...?="
//   → 文件名是 RFC 2047 编码字，mail-parser 不会解；类型是 octet-stream，得自己嗅探；
//   → 内嵌图片（Content-Disposition: inline + Content-ID）也要收，否则正文里的图全是裂图。
use anyhow::{anyhow, Result};
use mail_builder::headers::address::Address;
use mail_builder::MessageBuilder;
use serde::Serialize;

/// 附件元信息（给 API / UI 用，不含内容）。
#[derive(Clone, Debug, Serialize)]
pub struct AttachmentMeta {
    /// 在附件列表里的序号（从 0 开始）。
    pub idx: usize,
    /// 已解码、已清理的文件名。
    pub name: String,
    ///  MIME 类型（声明类型不可信时会按内容嗅探修正）。
    pub mime: String,
    /// 字节数。
    pub size: usize,
    /// 是否是内嵌资源（Content-Disposition: inline）。
    pub inline: bool,
    /// Content-ID（正文里用 cid: 引用时用来对应）。
    pub cid: Option<String>,
}

/// 附件（元信息 + 内容）。
#[derive(Clone, Debug)]
pub struct Attachment {
    pub meta: AttachmentMeta,
    pub data: Vec<u8>,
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
    pub attachments: Vec<Attachment>,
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

    let attachments = collect_attachments(&msg);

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

// ---------------------------------------------------------------------------
// 附件
// ---------------------------------------------------------------------------

/// 收集一封邮件里的所有附件。
///
/// 不用 `msg.attachments()`：它是 RFC 8621 语义，**不含正文里用 cid: 引用的内嵌图片**，
/// 而国内企业邮箱的「应急研发平台」通知就是把截图作为 inline 附件插进正文的，
/// 少了它们正文里就是一排裂图。
fn collect_attachments(msg: &mail_parser::Message) -> Vec<Attachment> {
    let mut out: Vec<Attachment> = Vec::new();
    for part in msg.root().parts() {
        // 容器本身（multipart）与嵌套邮件不算附件
        if part.is_multipart() || part.is_message() {
            continue;
        }
        let name_raw = part.attachment_name().map(|s| s.to_string());
        let disp_type = part
            .content_disposition()
            .map(|d| d.ctype().to_ascii_lowercase());
        let declared_attachment = disp_type.as_deref() == Some("attachment");
        // 纯文本且没有文件名、也没声明 attachment → 那是正文
        let is_body = part.is_text() && name_raw.is_none() && !declared_attachment;
        if is_body {
            continue;
        }

        let data = part.decoded().to_vec();
        let declared = part
            .content_type()
            .map(|ct| {
                let sub = ct.subtype().unwrap_or("");
                format!("{}/{}", ct.ctype(), sub)
            })
            .unwrap_or_default();

        let decoded_name = name_raw
            .as_deref()
            .map(decode_header_value)
            .unwrap_or_default();
        let mut name = sanitize_filename(&decoded_name);
        let mime = sniff_mime(&data, &declared, &name);
        if !has_extension(&name) {
            if let Some(ext) = extension_for(&mime) {
                name = format!("{name}.{ext}");
            }
        }

        let cid = part
            .content_id()
            .map(|s| {
                s.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string()
            })
            .filter(|s| !s.is_empty());
        let inline = disp_type.as_deref() == Some("inline") || cid.is_some();

        out.push(Attachment {
            meta: AttachmentMeta {
                idx: out.len(),
                name,
                mime,
                size: data.len(),
                inline,
                cid,
            },
            data,
        });
    }
    out
}

/// 解码 MIME 头里的编码字：RFC 2047 的 `=?charset?B|Q?text?=`。
///
/// mail-parser 只解 RFC 2231 的扩展参数（`filename*=UTF-8''%E4%B8%AD...`），
/// 不解 2047 编码字，而真实邮件里两种都有。
pub fn decode_header_value(raw: &str) -> String {
    let raw = raw.trim();
    if !raw.contains("=?") {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // 两个编码字之间的空白按 RFC 要丢掉
        if bytes[i].is_ascii_whitespace() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if raw[j..].starts_with("=?") {
                i = j;
                continue;
            }
        }
        if bytes[i] == b'=' && raw[i..].starts_with("=?") {
            if let Some((text, next)) = decode_encoded_word(raw, i) {
                out.push_str(&text);
                i = next;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.trim().to_string()
}

/// 解码一个 `=?charset?B|Q?text?=` 编码字，返回 (解码结果, 结束位置)。
fn decode_encoded_word(raw: &str, start: usize) -> Option<(String, usize)> {
    let rest = raw.get(start..)?;
    let rest = rest.strip_prefix("=?")?;
    let (charset, rest) = rest.split_once('?')?;
    let (encoding, rest) = rest.split_once('?')?;
    let (text, rest) = rest.split_once("?=")?;
    let end = start + raw.len() - rest.len();

    let bytes = match encoding.to_ascii_uppercase().as_str() {
        "B" => {
            let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(cleaned.as_bytes())
                .or_else(|_| {
                    base64::engine::general_purpose::STANDARD_NO_PAD.decode(cleaned.as_bytes())
                })
                .ok()?
        }
        "Q" => decode_q_text(text),
        _ => text.as_bytes().to_vec(),
    };
    Some((decode_bytes(&bytes, charset), end))
}

/// RFC 2047 的 Q 编码：`_` 是空格，`=XX` 是字节。
fn decode_q_text(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// 按字符集解码字节（UTF-8 / GB18030 / GBK / Big5 / ISO-8859-1 等）。
fn decode_bytes(bytes: &[u8], charset: &str) -> String {
    let label = charset.trim().trim_matches('"').to_ascii_lowercase();
    let enc = encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = enc.decode(bytes);
    text.into_owned()
}

/// 清理文件名：去掉路径成分、控制字符、引号；空了就叫 attachment。
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\r' && *c != '\n')
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_string();
    if cleaned.is_empty() {
        "attachment".to_string()
    } else if cleaned.chars().count() > 180 {
        cleaned.chars().take(180).collect()
    } else {
        cleaned
    }
}

/// 文件名里有没有扩展名。
fn has_extension(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.chars().all(|c| c.is_alphanumeric() || c == '-')
        }
        None => false,
    }
}

/// MIME 类型是不是「什么都可能是」的泛型类型（这种要靠嗅探修正）。
fn is_generic_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "" | "application/octet-stream"
            | "application/binary"
            | "application/x-binary"
            | "application/unknown"
            | "application/force-download"
            | "application/download"
    )
}

/// 把 MIME 类型归一化（有些邮件写的是非标准类型，浏览器不认）。
fn normalize_mime(mime: &str) -> String {
    let m = mime.trim().to_ascii_lowercase();
    match m.as_str() {
        "image/jpg" | "image/pjpeg" | "image/x-png" => "image/jpeg".to_string(),
        "text/xml" => "application/xml".to_string(),
        "application/x-zip-compressed" => "application/zip".to_string(),
        "application/x-rar-compressed" => "application/vnd.rar".to_string(),
        _ => m,
    }
}

/// 按内容嗅探 MIME 类型；声明类型泛型时优先用扩展名，其次 magic number，最后当纯文本。
pub fn sniff_mime(data: &[u8], declared: &str, name: &str) -> String {
    let declared = declared
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !is_generic_mime(&declared) {
        return normalize_mime(&declared);
    }
    // 扩展名优先（xlsx/docx 这类 OOXML 的 magic number 只是 zip）
    if let Some(ext) = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) {
        if let Some(mime) = mime_for_extension(&ext) {
            return mime.to_string();
        }
    }
    if let Some(mime) = sniff_by_magic(data) {
        return mime.to_string();
    }
    if std::str::from_utf8(data).is_ok() {
        return "text/plain".to_string();
    }
    if declared.is_empty() {
        "application/octet-stream".to_string()
    } else {
        declared
    }
}

/// magic number 嗅探。
fn sniff_by_magic(data: &[u8]) -> Option<&'static str> {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const PDF: &[u8] = b"%PDF-";
    const ZIP: &[u8] = b"PK\x03\x04";
    const RAR: &[u8] = b"Rar!\x1A\x07";
    const SEVENZ: &[u8] = &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
    const GZIP: &[u8] = &[0x1F, 0x8B];
    const ICO: &[u8] = &[0x00, 0x00, 0x01, 0x00];
    const OGG: &[u8] = b"OggS";
    if data.starts_with(PNG) {
        Some("image/png")
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.starts_with(PDF) {
        Some("application/pdf")
    } else if data.starts_with(ZIP) {
        Some("application/zip")
    } else if data.starts_with(RAR) {
        Some("application/vnd.rar")
    } else if data.starts_with(SEVENZ) {
        Some("application/x-7z-compressed")
    } else if data.starts_with(GZIP) {
        Some("application/gzip")
    } else if data.starts_with(ICO) {
        Some("image/x-icon")
    } else if data.starts_with(b"BM") {
        Some("image/bmp")
    } else if data.starts_with(b"RIFF") && data.len() > 12 && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.starts_with(OGG) {
        Some("application/ogg")
    } else if data.starts_with(b"%!PS") {
        Some("application/postscript")
    } else {
        None
    }
}

/// 常见扩展名 → MIME。
fn mime_for_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "gz" | "tar" => "application/gzip",
        "rar" => "application/vnd.rar",
        "7z" => "application/x-7z-compressed",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "eml" => "message/rfc822",
        "msg" => "application/vnd.ms-outlook",
        _ => return None,
    })
}

/// MIME → 扩展名（给没有扩展名的文件名补一个）。
pub fn extension_for(mime: &str) -> Option<&'static str> {
    Some(match mime.trim().to_ascii_lowercase().as_str() {
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/html" => "html",
        "application/pdf" => "pdf",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/x-icon" => "ico",
        "image/svg+xml" => "svg",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/vnd.rar" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "video/mp4" => "mp4",
        "message/rfc822" => "eml",
        _ => return None,
    })
}

/// 这个类型能不能直接在新标签里预览（浏览器自己会渲染）。
pub fn is_previewable(mime: &str) -> bool {
    let m = mime.trim().to_ascii_lowercase();
    m.starts_with("image/")
        || m.starts_with("video/")
        || m.starts_with("audio/")
        || matches!(
            m.as_str(),
            "application/pdf" | "text/plain" | "text/csv" | "text/html" | "text/markdown"
        )
}

/// HTTP 头里用的文件名：ASCII 兜底 + RFC 5987 的 `filename*`。
pub fn content_disposition_filename(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ascii = if ascii.trim().is_empty() {
        "attachment".to_string()
    } else {
        ascii
    };
    let mut pct = String::new();
    for byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~') {
            pct.push(*byte as char);
        } else {
            pct.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("filename=\"{ascii}\"; filename*=UTF-8''{pct}")
}

// ---------------------------------------------------------------------------
// 正文
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// 组装
// ---------------------------------------------------------------------------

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

    /// 一封带附件的邮件：文件名是 RFC 2047 编码字，类型是 octet-stream，内嵌图用 cid 引用。
    fn raw_with_attachments() -> Vec<u8> {
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        let xlsx_name = "=?UTF-8?B?5bel5L2c5b6u5Y2aKDIwMjYuMTEuMjMtMjAyNi4xMS4yNykueGxzeA==?=";
        let mut raw = String::new();
        raw.push_str("From: Alice <alice@example.com>\r\n");
        raw.push_str("To: Bob <bob@example.com>\r\n");
        raw.push_str("Subject: 带附件\r\n");
        raw.push_str("Content-Type: multipart/mixed; boundary=\"BND\"\r\n\r\n");
        raw.push_str("--BND\r\n");
        raw.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\n");
        raw.push_str("正文里有图：<img src=\"cid:img1\">\r\n");
        raw.push_str("--BND\r\n");
        raw.push_str("Content-Type: image/png\r\nContent-ID: <img1>\r\n");
        raw.push_str("Content-Disposition: inline; filename=\"inline.png\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        raw.push_str(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &png,
        ));
        raw.push_str("\r\n--BND\r\n");
        raw.push_str("Content-Type: application/octet-stream;\r\n\tname=\"");
        raw.push_str(xlsx_name);
        raw.push_str("\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n");
        raw.push_str("Content-Disposition: attachment;\r\n\tfilename=\"");
        raw.push_str(xlsx_name);
        raw.push_str("\"\r\n\r\n");
        raw.push_str(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"PK\x03\x04fake-xlsx",
        ));
        raw.push_str("\r\n--BND--\r\n");
        raw.into_bytes()
    }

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

    #[test]
    fn decodes_rfc2047_filename() {
        // =?UTF-8?B?...?= → 工作微博(2026.11.23-2026.11.27).xlsx
        let raw = "=?UTF-8?B?5bel5L2c5b6u5Y2aKDIwMjYuMTEuMjMtMjAyNi4xMS4yNykueGxzeA==?=";
        assert_eq!(
            decode_header_value(raw),
            "工作微博(2026.11.23-2026.11.27).xlsx"
        );
    }

    #[test]
    fn decodes_gb18030_filename() {
        // =?GB18030?B?1tDOxA==?= → 中文（字节是 GB18030 编码的）
        assert_eq!(decode_header_value("=?GB18030?B?1tDOxA==?="), "中文");
        // 同一个串按 UTF-8 解出来是「测试」
        assert_eq!(decode_header_value("=?UTF-8?B?5rWL6K+V?="), "测试");
    }

    #[test]
    fn keeps_plain_filename() {
        assert_eq!(decode_header_value("report.pdf"), "report.pdf");
    }

    #[test]
    fn sanitizes_path_in_filename() {
        assert_eq!(sanitize_filename(r"C:\Users\x\a.txt"), "a.txt");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(""), "attachment");
    }

    #[test]
    fn sniffs_mime_by_magic_and_extension() {
        assert_eq!(
            sniff_mime(
                &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
                "application/octet-stream",
                "x"
            ),
            "image/png"
        );
        assert_eq!(
            sniff_mime(b"%PDF-1.7", "application/octet-stream", "x"),
            "application/pdf"
        );
        assert_eq!(
            sniff_mime(b"PK\x03\x04", "application/octet-stream", "表格.xlsx"),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
        // 声明类型可靠时不做嗅探
        assert_eq!(sniff_mime(b"whatever", "text/html", "a.html"), "text/html");
        // 非标准类型归一化
        assert_eq!(sniff_mime(b"x", "image/jpg", "a.jpg"), "image/jpeg");
        assert_eq!(sniff_mime(b"x", "IMAGE/PNG", "a.png"), "image/png");
    }

    #[test]
    fn collects_attachments_with_names_and_types() {
        let m = parse(&raw_with_attachments()).unwrap();
        assert_eq!(m.attachments.len(), 2, "应收到内嵌图 + 附件各一个");

        // 内嵌图：cid 引用，类型按内容嗅探成 png
        let inline = &m.attachments[0];
        assert_eq!(inline.meta.cid.as_deref(), Some("img1"));
        assert_eq!(inline.meta.mime, "image/png");
        assert!(inline.meta.inline);

        // 附件：文件名是 2047 编码字，解出来应是中文 + .xlsx
        let att = &m.attachments[1];
        assert_eq!(att.meta.name, "工作微博(2026.11.23-2026.11.27).xlsx");
        assert!(att.meta.mime.contains("spreadsheetml"));
        assert!(!att.meta.inline);
        assert_eq!(att.meta.size, att.data.len());
    }

    #[test]
    fn builds_content_disposition() {
        let out = content_disposition_filename("工作微博.xlsx");
        assert!(out.contains("filename*=UTF-8''"));
        assert!(out.contains("%E5%B7%A5"));
    }
}
