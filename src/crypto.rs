// 凭据加密：AES-256-GCM。
//
// 账号密码不落在明文文件里。密钥单独放在 mail.key（0600），密文放 secrets.enc
// （格式：12 字节 nonce || 密文 || 16 字节 tag）。
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, Context, Result};
use std::path::Path;

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

/// 生成随机字节。
pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("随机数生成失败: {e}"))?;
    Ok(buf)
}

/// 生成随机字节的十六进制字符串。
// 目前只有 macOS 的通知队列文件名用它；别的平台用不到就别报死代码。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn random_hex(n: usize) -> String {
    random_bytes(n)
        .map(|b| b.iter().map(|x| format!("{x:02x}")).collect())
        .unwrap_or_default()
}

/// 读取密钥；没有就生成一个并落盘（0600）。
pub fn load_or_create_key(path: &Path) -> Result<[u8; KEY_LEN]> {
    if path.exists() {
        let data =
            std::fs::read(path).with_context(|| format!("读取密钥失败: {}", path.display()))?;
        if data.len() >= KEY_LEN {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&data[..KEY_LEN]);
            return Ok(key);
        }
    }
    let key = random_bytes(KEY_LEN)?;
    let mut arr = [0u8; KEY_LEN];
    arr.copy_from_slice(&key);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    std::fs::write(path, arr).with_context(|| format!("写入密钥失败: {}", path.display()))?;
    restrict_permissions(path);
    Ok(arr)
}

/// 加密：返回 nonce || 密文。
pub fn seal(key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(GenericArray::from_slice(key));
    let nonce_bytes = random_bytes(NONCE_LEN)?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| anyhow!("加密失败"))?;
    let mut out = nonce_bytes;
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 解密：输入 nonce || 密文。
pub fn open(key: &[u8; KEY_LEN], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() <= NONCE_LEN {
        anyhow::bail!("密文长度不足，可能文件已损坏");
    }
    let (nonce_bytes, ciphertext) = data.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new(GenericArray::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| anyhow!("解密失败：密钥不匹配或数据已损坏"))
}

/// 把文件权限收紧到仅当前用户可读写（Unix）。
pub fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let key = [7u8; KEY_LEN];
        let msg = b"dummy-password-for-test".to_vec();
        let ct = seal(&key, &msg).unwrap();
        assert!(ct.len() > msg.len());
        assert_eq!(open(&key, &ct).unwrap(), msg);
    }

    #[test]
    fn wrong_key_fails() {
        let ct = seal(&[1u8; KEY_LEN], b"secret").unwrap();
        assert!(open(&[2u8; KEY_LEN], &ct).is_err());
    }
}
