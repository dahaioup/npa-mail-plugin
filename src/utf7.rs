//! IMAP 改良版 UTF-7 编解码（RFC 3501 §5.1.3）。
//!
//! 国内企业邮箱的文件夹名（已发送、垃圾邮件、草稿…）在 IMAP 协议里是
//! modified UTF-7：`&XfJT0ZAB-` 这样的形式。不解码的话，用户在界面里看到的
//! 就是一串 `&` 开头的乱码。

/// 解码 modified UTF-7 字符串。
pub fn decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'&' {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }
        // '&' 之后到下一个 '-' 之间是一段 base64；"&-" 表示字面的 '&'。
        let start = i + 1;
        match input[start..].find('-') {
            None => {
                // 没有结束符：原样保留。
                out.push('&');
                i += 1;
            }
            Some(offset) => {
                let end = start + offset;
                let chunk = &input[start..end];
                if chunk.is_empty() {
                    out.push('&');
                } else {
                    match decode_utf16be(chunk) {
                        Some(text) => out.push_str(&text),
                        None => out.push_str(&input[i..=end]),
                    }
                }
                i = end + 1;
            }
        }
    }
    out
}

/// 编码成 modified UTF-7。
pub fn encode(input: &str) -> String {
    if input.is_ascii() && !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut pending = String::new(); // 暂存非 ASCII 字符
    let flush = |pending: &mut String, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let units: Vec<u16> = pending.encode_utf16().collect();
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in units {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        out.push('&');
        out.push_str(&encode_b64(&bytes));
        out.push('-');
        pending.clear();
    };
    for ch in input.chars() {
        match ch {
            '&' => {
                flush(&mut pending, &mut out);
                out.push_str("&-");
            }
            c if c.is_ascii() => {
                flush(&mut pending, &mut out);
                out.push(c);
            }
            c => pending.push(c),
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// base64 解码（标准字母表，',' 表示 '/'），结果按 UTF-16BE 解释。
fn decode_utf16be(chunk: &str) -> Option<String> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut units: Vec<u16> = Vec::new();
    for ch in chunk.chars() {
        let value = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            'a'..='z' => ch as u32 - 'a' as u32 + 26,
            '0'..='9' => ch as u32 - '0' as u32 + 52,
            '+' => 62,
            ',' => 63,
            _ => return None,
        };
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 16 {
            bits -= 16;
            units.push(((acc >> bits) & 0xFFFF) as u16);
            acc &= (1u32 << bits) - 1;
        }
    }
    if bits >= 6 {
        return None; // 末尾不是完整的 16 位单元
    }
    String::from_utf16(&units).ok()
}

/// base64 编码（标准字母表，'/' 换成 ','，去掉补位）。
fn encode_b64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        let count = chunk.len();
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if count > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        }
        if count > 2 {
            out.push(ALPHABET[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_chinese_folder_names() {
        // 263 企业邮箱真实返回的文件夹名。
        assert_eq!(decode("&XfJT0ZAB-"), "已发送");
        assert_eq!(decode("&XfJSIJZk-"), "已删除");
        assert_eq!(decode("&g0l6P3ux-"), "草稿箱");
        assert_eq!(decode("&XfJfUmhj-"), "已归档");
        assert_eq!(decode("&V4NXPnux-"), "垃圾箱");
        assert_eq!(decode("&V4NXPpCuTvY-"), "垃圾邮件");
        assert_eq!(decode("&bYhgb3bSW1A-"), "消息盒子");
        assert_eq!(decode("INBOX"), "INBOX");
    }

    #[test]
    fn encodes_chinese_folder_names() {
        assert_eq!(encode("已发送"), "&XfJT0ZAB-");
        assert_eq!(encode("垃圾邮件"), "&V4NXPpCuTvY-");
        assert_eq!(encode("INBOX"), "INBOX");
        assert_eq!(encode("a&b"), "a&-b");
    }

    #[test]
    fn round_trips() {
        for name in [
            "已发送",
            "垃圾邮件",
            "草稿箱",
            "201212",
            "a&b",
            "混合 mixed 目录",
        ] {
            assert_eq!(decode(&encode(name)), name);
        }
    }

    #[test]
    fn keeps_undecodable_input() {
        // '_' 不在 base64 字母表里，整段原样保留。
        assert_eq!(decode("&not_base64!"), "&not_base64!");
        // 没有结束符的 '&' 原样保留。
        assert_eq!(decode("R&D"), "R&D");
    }
}
