//! 文件哈希与落盘校验。
//!
//! Phanerite Core 的 [`Hash`](phanerite_core::utils::Hash) 只覆盖
//! `Empty / Blake3 / Sha1 / Sha256`——**没有 SHA512**。而 mrpack 规范要求
//! `files[].hashes` 同时给出 `sha1` 与 `sha512`，所以：
//!
//! - SHA1 交给 Core：写进 `DownloadTask::hash()`，由下载器在下载过程中校验
//!   并在不匹配时重试；
//! - SHA512 由本模块在落盘后补验，作为独立的一道闸门。
//!
//! 两道闸门都过才算「对齐」。任何一道失败都不会被静默放行。

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// 单个文件的校验结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    /// 文件不存在
    Missing,
    /// IO 失败
    Io(String),
    /// SHA1 不匹配
    Sha1Mismatch { expected: String, actual: String },
    /// SHA512 不匹配
    Sha512Mismatch { expected: String, actual: String },
    /// 两个哈希都没有，无法校验
    NoHashes,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifyError::Missing => f.write_str("文件不存在"),
            VerifyError::Io(e) => write!(f, "读取失败：{e}"),
            VerifyError::Sha1Mismatch { expected, actual } => {
                write!(f, "SHA1 不匹配（期望 {expected}，实际 {actual}）")
            }
            VerifyError::Sha512Mismatch { expected, actual } => {
                write!(f, "SHA512 不匹配（期望 {expected}，实际 {actual}）")
            }
            VerifyError::NoHashes => f.write_str("没有可用的哈希，拒绝放行"),
        }
    }
}

impl std::error::Error for VerifyError {}

pub fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::Digest;
    let mut hasher = sha1::Sha1::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

pub fn sha512_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha512::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 流式计算文件 SHA1。
pub fn sha1_file(path: &Path) -> io::Result<String> {
    use sha1::Digest;
    let mut hasher = sha1::Sha1::new();
    feed(path, |chunk| hasher.update(chunk))?;
    Ok(hex(&hasher.finalize()))
}

/// 流式计算文件 SHA512。
pub fn sha512_file(path: &Path) -> io::Result<String> {
    use sha2::Digest;
    let mut hasher = sha2::Sha512::new();
    feed(path, |chunk| hasher.update(chunk))?;
    Ok(hex(&hasher.finalize()))
}

fn feed(path: &Path, mut sink: impl FnMut(&[u8])) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sink(&buffer[..read]);
    }
    Ok(())
}

/// 按 mrpack 语义校验一个文件。
///
/// 有 SHA512 就校验 SHA512；没有则回退 SHA1；两者都没有视为失败
/// （而不是「跳过」）。
pub fn verify_file(
    path: &Path,
    sha1: Option<&str>,
    sha512: Option<&str>,
) -> Result<(), VerifyError> {
    if !path.exists() {
        return Err(VerifyError::Missing);
    }
    if sha1.is_none() && sha512.is_none() {
        return Err(VerifyError::NoHashes);
    }

    if let Some(expected) = sha1 {
        let actual = sha1_file(path).map_err(|e| VerifyError::Io(e.to_string()))?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(VerifyError::Sha1Mismatch {
                expected: expected.to_owned(),
                actual,
            });
        }
    }

    if let Some(expected) = sha512 {
        let actual = sha512_file(path).map_err(|e| VerifyError::Io(e.to_string()))?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(VerifyError::Sha512Mismatch {
                expected: expected.to_owned(),
                actual,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // 已知向量（`abc`）
    const SHA1_ABC: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const SHA512_ABC: &str = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";

    #[test]
    fn hashes_bytes_correctly() {
        assert_eq!(sha1_hex(b"abc"), SHA1_ABC);
        assert_eq!(sha512_hex(b"abc"), SHA512_ABC);
    }

    #[test]
    fn hashes_files_correctly() {
        let dir = std::env::temp_dir().join(format!("dusk-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.bin");
        let mut f = File::create(&path).unwrap();
        f.write_all(b"abc").unwrap();
        drop(f);

        assert_eq!(sha1_file(&path).unwrap(), SHA1_ABC);
        assert_eq!(sha512_file(&path).unwrap(), SHA512_ABC);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_accepts_matching_hash() {
        let dir = std::env::temp_dir().join(format!("dusk-verify-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.bin");
        std::fs::write(&path, b"abc").unwrap();

        assert!(verify_file(&path, Some(SHA1_ABC), Some(SHA512_ABC)).is_ok());
        // 大小写不敏感
        assert!(verify_file(&path, Some(&SHA1_ABC.to_uppercase()), None).is_ok());
        // 只有 SHA512 也放行
        assert!(verify_file(&path, None, Some(SHA512_ABC)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_detects_mismatch() {
        let dir = std::env::temp_dir().join(format!("dusk-verify-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.bin");
        std::fs::write(&path, b"abd").unwrap();

        assert!(matches!(
            verify_file(&path, Some(SHA1_ABC), None),
            Err(VerifyError::Sha1Mismatch { .. })
        ));
        assert!(matches!(
            verify_file(&path, None, Some(SHA512_ABC)),
            Err(VerifyError::Sha512Mismatch { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_rejects_when_no_hashes_available() {
        let dir = std::env::temp_dir().join(format!("dusk-verify-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.bin");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(verify_file(&path, None, None), Err(VerifyError::NoHashes));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_reports_missing_file() {
        let path = std::env::temp_dir().join("dusk-definitely-not-here.bin");
        assert_eq!(verify_file(&path, Some(SHA1_ABC), None), Err(VerifyError::Missing));
    }
}
