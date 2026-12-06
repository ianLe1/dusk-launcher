//! mrpack 路径安全。
//!
//! mrpack 里的 `files[].path` 与 `overrides/` 下的 ZIP 条目名都来自**远端**，
//! 而我们要把它们直接落到实例根目录下。这是典型的 ZIP 路径穿越（Zip Slip）
//! 入口：`../../.bashrc`、`/etc/cron.d/x`、`C:\Windows\...` 一旦通过，远端
//! 就等于拿到了任意写文件的能力。
//!
//! 这里的策略是**拒绝**而不是「修复」：
//!
//! - 空路径、NUL 字节 → 拒绝
//! - 以 `/` 或 `\` 开头（绝对路径）→ 拒绝
//! - 带盘符（`C:`）或任何含 `:` 的片段（NTFS 备用数据流）→ 拒绝
//! - 任何 `..` 片段 → 拒绝（不做「消解后仍在内部就算安全」的让步）
//! - Windows 保留设备名（`CON`、`NUL`、`COM1`……）→ 拒绝
//!
//! 只放行干净的相对路径；分隔符统一按 `/` 处理，但反斜杠一律先归一再判定，
//! 否则 `..\..\x` 在 Linux 上会被当成一个普通文件名而漏过去。

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// 路径被拒绝的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    /// 空路径
    Empty,
    /// 含 NUL 字节
    NulByte,
    /// 绝对路径（以 `/` 或 `\` 开头）
    Absolute,
    /// 盘符或含 `:` 的片段
    DrivePrefix,
    /// 含 `..` 片段
    ParentTraversal,
    /// Windows 保留设备名
    ReservedName,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            PathError::Empty => "路径为空",
            PathError::NulByte => "路径含 NUL 字节",
            PathError::Absolute => "路径是绝对路径",
            PathError::DrivePrefix => "路径含盘符或冒号",
            PathError::ParentTraversal => "路径含 `..` 片段",
            PathError::ReservedName => "路径含 Windows 保留设备名",
        };
        f.write_str(text)
    }
}

impl std::error::Error for PathError {}

/// Windows 保留设备名。
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_reserved_name(component: &str) -> bool {
    // `NUL.txt`、`CON ` 在 Windows 上同样命中保留名，所以先去掉扩展名与空白。
    let stem: String = component
        .split('.')
        .next()
        .unwrap_or(component)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    RESERVED_NAMES.contains(&stem.as_str())
}

/// 校验并规范化一条 mrpack 相对路径。
///
/// 成功时返回**可以安全 join 到实例根**的相对路径。
pub fn sanitize_relative(raw: &str) -> std::result::Result<PathBuf, PathError> {
    if raw.is_empty() {
        return Err(PathError::Empty);
    }
    if raw.contains('\0') {
        return Err(PathError::NulByte);
    }

    // 反斜杠先归一，防止 `..\..\x` 在 POSIX 上被当作单个文件名混过去。
    let unified = raw.replace('\\', "/");

    if unified.starts_with('/') {
        return Err(PathError::Absolute);
    }

    // 盘符：`C:/x`、`C:x`
    let bytes = unified.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(PathError::DrivePrefix);
    }

    let mut out = PathBuf::new();
    for component in unified.split('/') {
        if component.is_empty() || component == "." {
            // `a//b`、`a/./b` 属于无害的冗余，直接归一。
            continue;
        }
        if component == ".." {
            return Err(PathError::ParentTraversal);
        }
        if component.contains(':') {
            return Err(PathError::DrivePrefix);
        }
        if is_reserved_name(component) {
            return Err(PathError::ReservedName);
        }
        out.push(component);
    }

    if out.as_os_str().is_empty() {
        return Err(PathError::Empty);
    }
    Ok(out)
}

/// 只判断安全性，不关心结果。
pub fn is_safe_relative(raw: &str) -> bool {
    sanitize_relative(raw).is_ok()
}

/// 校验后拼接到 `base` 之下，并做一次词法层面的纵深防御。
///
/// `sanitize_relative` 已经保证没有 `..`，这里再确认拼接结果确实以 `base`
/// 开头，防止将来有人改动规范化逻辑时悄悄打开穿越口子。
pub fn join_under(base: &Path, raw: &str) -> std::result::Result<PathBuf, PathError> {
    let relative = sanitize_relative(raw)?;
    let joined = base.join(&relative);
    if !lexically_under(base, &joined) {
        return Err(PathError::ParentTraversal);
    }
    Ok(joined)
}

/// 纯词法比较：`joined` 是否落在 `base` 之下（不触碰文件系统）。
fn lexically_under(base: &Path, joined: &Path) -> bool {
    let base_components: Vec<Component<'_>> = base.components().collect();
    let joined_components: Vec<Component<'_>> = joined.components().collect();
    joined_components.len() >= base_components.len()
        && joined_components[..base_components.len()] == base_components[..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ordinary_pack_paths() {
        for raw in [
            "mods/tacz-1.0.0.jar",
            "config/tacz-client.toml",
            "resourcepacks/gun/assets/x.json",
            "shaderpacks/a.zip",
            "mods/deep/nested/dir/file.jar",
        ] {
            let path = sanitize_relative(raw).unwrap_or_else(|e| panic!("{raw} 应被接受：{e}"));
            assert!(!path.is_absolute());
        }
    }

    #[test]
    fn normalises_redundant_separators() {
        assert_eq!(sanitize_relative("a//b").unwrap(), PathBuf::from("a/b"));
        assert_eq!(sanitize_relative("a/./b").unwrap(), PathBuf::from("a/b"));
        assert_eq!(sanitize_relative("mods/").unwrap(), PathBuf::from("mods"));
        assert_eq!(sanitize_relative("./mods/x.jar").unwrap(), PathBuf::from("mods/x.jar"));
    }

    #[test]
    fn rejects_parent_traversal() {
        for raw in [
            "..",
            "../",
            "../etc/passwd",
            "mods/../../etc/passwd",
            "mods/../../../root/.ssh/authorized_keys",
            "a/b/../../..",
        ] {
            assert_eq!(
                sanitize_relative(raw),
                Err(PathError::ParentTraversal),
                "{raw} 必须被拒绝"
            );
        }
    }

    #[test]
    fn rejects_backslash_traversal() {
        // POSIX 上 `..\..\x` 只是文件名，必须先归一再判定。
        for raw in ["..\\..\\windows\\system32\\x.dll", "mods\\..\\..\\evil.jar"] {
            assert_eq!(
                sanitize_relative(raw),
                Err(PathError::ParentTraversal),
                "{raw} 必须被拒绝"
            );
        }
    }

    #[test]
    fn rejects_absolute_paths() {
        for raw in ["/etc/passwd", "\\windows\\x", "//server/share/x"] {
            let result = sanitize_relative(raw);
            assert!(
                matches!(result, Err(PathError::Absolute)),
                "{raw} 应被判为绝对路径，实际 {result:?}"
            );
        }
    }

    #[test]
    fn rejects_drive_prefixes_and_ads() {
        for raw in ["C:/Windows/System32/x.dll", "C:evil.txt", "mods/file.jar:stream"] {
            assert_eq!(
                sanitize_relative(raw),
                Err(PathError::DrivePrefix),
                "{raw} 必须被拒绝"
            );
        }
    }

    #[test]
    fn rejects_nul_bytes() {
        assert_eq!(sanitize_relative("mods/a\0.jar"), Err(PathError::NulByte));
    }

    #[test]
    fn rejects_empty_paths() {
        for raw in ["", "/", "./", "///"] {
            let result = sanitize_relative(raw);
            assert!(result.is_err(), "{raw:?} 必须被拒绝");
        }
    }

    #[test]
    fn rejects_windows_reserved_names() {
        for raw in ["CON", "mods/NUL.jar", "AUX.txt", "com1/x", "LPT9"] {
            assert_eq!(
                sanitize_relative(raw),
                Err(PathError::ReservedName),
                "{raw} 必须被拒绝"
            );
        }
        // 不是保留名的近似拼写要放行。
        assert!(sanitize_relative("mods/CONFIG.jar").is_ok());
        assert!(sanitize_relative("mods/COM10.jar").is_ok());
    }

    #[test]
    fn join_under_stays_inside_base() {
        let base = Path::new("/srv/instances/dusk-1");
        let joined = join_under(base, "mods/x.jar").unwrap();
        assert_eq!(joined, PathBuf::from("/srv/instances/dusk-1/mods/x.jar"));
        assert!(joined.starts_with(base));

        assert!(join_under(base, "../escape.jar").is_err());
        assert!(join_under(base, "/etc/passwd").is_err());
    }

    #[test]
    fn lexically_under_rejects_sibling_prefix() {
        // `/a/bc` 不是 `/a/b` 的子路径，纯字符串前缀比较会误判。
        assert!(!lexically_under(Path::new("/a/b"), Path::new("/a/bc/x")));
        assert!(lexically_under(Path::new("/a/b"), Path::new("/a/b/x")));
        assert!(lexically_under(Path::new("/a/b"), Path::new("/a/b")));
    }
}
