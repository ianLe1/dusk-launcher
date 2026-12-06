//! mrpack（Modrinth 整合包）解析与落盘。
//!
//! 一个 mrpack 就是一个 ZIP：
//!
//! ```text
//! modrinth.index.json     清单：files[] / dependencies / versionId
//! overrides/              两端共用的覆盖文件
//! client-overrides/       仅客户端的覆盖文件
//! ```
//!
//! 本模块只负责**读**：解析清单、把 `overrides` 解到目标目录。真正的下载
//! 编排在 `install` 模块里完成——因为下载要经过 Core 的 `Downloader`，
//! 和镜像、并发、进度是同一件事。
//!
//! `files[].path` 与 overrides 条目名都来自远端，全部先过 `path::sanitize_relative`。

pub mod index;
pub mod path;

pub use index::{FileHashes, LoaderSpec, MrpackFile, MrpackIndex};

use index::INDEX_ENTRY;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

/// 两端共用的覆盖目录前缀。
pub const OVERRIDES_PREFIX: &str = "overrides/";
/// 仅客户端的覆盖目录前缀。
pub const CLIENT_OVERRIDES_PREFIX: &str = "client-overrides/";

/// mrpack 读取错误。
#[derive(Debug)]
pub enum MrpackError {
    Io(String),
    Zip(String),
    MissingIndex,
    Json(String),
    /// 某条路径被安全策略拒绝
    UnsafePath { entry: String, reason: path::PathError },
    /// 清单语义不合规
    Invalid(Box<index::IndexError>),
}

impl fmt::Display for MrpackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MrpackError::Io(e) => write!(f, "读取文件失败：{e}"),
            MrpackError::Zip(e) => write!(f, "ZIP 解析失败：{e}"),
            MrpackError::MissingIndex => {
                write!(f, "mrpack 内缺少 {INDEX_ENTRY}，不是合法的 Modrinth 整合包")
            }
            MrpackError::Json(e) => write!(f, "{INDEX_ENTRY} 解析失败：{e}"),
            MrpackError::UnsafePath { entry, reason } => {
                write!(f, "拒绝不安全的路径 `{entry}`：{reason}")
            }
            MrpackError::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for MrpackError {}

impl From<index::IndexError> for MrpackError {
    fn from(value: index::IndexError) -> Self {
        MrpackError::Invalid(Box::new(value))
    }
}

/// overrides 落盘结果。
#[derive(Debug, Default, Clone)]
pub struct OverrideReport {
    /// 写出的文件数
    pub files_written: usize,
    /// 创建（或已存在）的目录数
    pub dirs_touched: usize,
    /// 覆盖掉了 `files[]` 下载内容的条目（相对路径）
    pub overwrote_downloads: Vec<String>,
}

/// 磁盘上的一份 mrpack。
#[derive(Debug, Clone)]
pub struct MrpackArchive {
    path: PathBuf,
}

impl MrpackArchive {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 从 ZIP 里取出清单原始字节。
    pub fn index_bytes(&self) -> Result<Vec<u8>, MrpackError> {
        let file = fs::File::open(&self.path)
            .map_err(|e| MrpackError::Io(format!("{}: {e}", self.path.display())))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| MrpackError::Zip(e.to_string()))?;
        read_entry(&mut zip, INDEX_ENTRY)
    }

    /// 解析清单并做语义校验。
    pub fn read_index(&self) -> Result<MrpackIndex, MrpackError> {
        let bytes = self.index_bytes()?;
        let index = MrpackIndex::parse(&bytes).map_err(|e| MrpackError::Json(e.to_string()))?;
        index.validate()?;
        Ok(index)
    }

    /// 把 `overrides/` 与 `client-overrides/` 解到 `dest`。
    ///
    /// 顺序是有语义的：先 `overrides/`，再 `client-overrides/`。后者覆盖前者，
    /// 两者都覆盖 `files[]` 下载下来的同名文件——这就是 mrpack 的既定语义，
    /// 也是「同一路径上以包内静态文件为准」的保证。
    ///
    /// `downloaded` 是已下载文件的相对路径集合，用于统计「哪些下载被覆盖了」。
    pub fn extract_overrides(
        &self,
        dest: &Path,
        downloaded: &HashSet<PathBuf>,
    ) -> Result<OverrideReport, MrpackError> {
        let file = fs::File::open(&self.path)
            .map_err(|e| MrpackError::Io(format!("{}: {e}", self.path.display())))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| MrpackError::Zip(e.to_string()))?;

        let mut report = OverrideReport::default();

        // 两遍扫描：overrides 先，client-overrides 后。
        for prefix in [OVERRIDES_PREFIX, CLIENT_OVERRIDES_PREFIX] {
            for i in 0..zip.len() {
                let mut entry = zip
                    .by_index(i)
                    .map_err(|e| MrpackError::Zip(e.to_string()))?;
                let name = entry.name().to_string();
                let Some(relative_raw) = name.strip_prefix(prefix) else {
                    continue;
                };
                if relative_raw.is_empty() || entry.is_dir() {
                    continue;
                }

                let relative = path::sanitize_relative(relative_raw).map_err(|reason| {
                    MrpackError::UnsafePath {
                        entry: name.clone(),
                        reason,
                    }
                })?;
                let target = path::join_under(dest, relative_raw).map_err(|reason| {
                    MrpackError::UnsafePath {
                        entry: name.clone(),
                        reason,
                    }
                })?;

                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        MrpackError::Io(format!("创建目录 {} 失败：{e}", parent.display()))
                    })?;
                    report.dirs_touched += 1;
                }

                let mut buffer = Vec::with_capacity(entry.size() as usize);
                entry
                    .read_to_end(&mut buffer)
                    .map_err(|e| MrpackError::Io(format!("读取 {name} 失败：{e}")))?;

                // `fs::write` 会截断，因此天然实现「覆盖」语义。
                fs::write(&target, &buffer)
                    .map_err(|e| MrpackError::Io(format!("写入 {} 失败：{e}", target.display())))?;
                report.files_written += 1;

                if downloaded.contains(&relative) {
                    report.overwrote_downloads.push(relative.to_string_lossy().into_owned());
                }
            }
        }

        Ok(report)
    }

    /// 列出 `overrides` 中会被落盘的全部相对路径（不写入磁盘）。
    ///
    /// 用于在下载**之前**预知覆盖关系，便于日志与冲突提示。
    pub fn override_paths(&self) -> Result<Vec<PathBuf>, MrpackError> {
        let file = fs::File::open(&self.path)
            .map_err(|e| MrpackError::Io(format!("{}: {e}", self.path.display())))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| MrpackError::Zip(e.to_string()))?;
        let mut out = Vec::new();
        for i in 0..zip.len() {
            let entry = zip
                .by_index(i)
                .map_err(|e| MrpackError::Zip(e.to_string()))?;
            let name = entry.name().to_string();
            let stripped = name
                .strip_prefix(CLIENT_OVERRIDES_PREFIX)
                .or_else(|| name.strip_prefix(OVERRIDES_PREFIX));
            let Some(relative_raw) = stripped else { continue };
            if relative_raw.is_empty() || entry.is_dir() {
                continue;
            }
            let relative = path::sanitize_relative(relative_raw).map_err(|reason| {
                MrpackError::UnsafePath {
                    entry: name.clone(),
                    reason,
                }
            })?;
            out.push(relative);
        }
        Ok(out)
    }
}

/// 从 ZIP 中按名读出一个小条目。
fn read_entry<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>, MrpackError> {
    let found = zip
        .index_for_name(name)
        .ok_or(MrpackError::MissingIndex)?;
    let mut entry = zip
        .by_index(found)
        .map_err(|e| MrpackError::Zip(e.to_string()))?;
    let mut buffer = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut buffer)
        .map_err(|e| MrpackError::Io(format!("读取 {name} 失败：{e}")))?;
    Ok(buffer)
}

/// 从内存里的 ZIP 字节解析清单（下载后不必先落盘）。
pub fn parse_index_from_bytes(bytes: &[u8]) -> Result<MrpackIndex, MrpackError> {
    let cursor = io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor).map_err(|e| MrpackError::Zip(e.to_string()))?;
    let index_bytes = read_entry(&mut zip, INDEX_ENTRY)?;
    let index = MrpackIndex::parse(&index_bytes).map_err(|e| MrpackError::Json(e.to_string()))?;
    index.validate()?;
    Ok(index)
}

/// 从内存里的 ZIP 字节抽出清单原始 JSON（用于落到实例根做下次比对）。
pub fn index_bytes_from_bytes(bytes: &[u8]) -> Result<Vec<u8>, MrpackError> {
    let cursor = io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor).map_err(|e| MrpackError::Zip(e.to_string()))?;
    read_entry(&mut zip, INDEX_ENTRY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 用最小的 index + 指定条目造一个 mrpack，返回路径。
    fn build_pack(dir: &Path, index_json: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("pack.mrpack");
        let file = fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(INDEX_ENTRY, options).unwrap();
        zip.write_all(index_json.as_bytes()).unwrap();
        for (name, body) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dusk-mrpack-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const INDEX: &str = r#"{
        "formatVersion": 1, "game": "minecraft", "versionId": "9.9.9", "name": "test",
        "files": [], "dependencies": { "minecraft": "1.20.1" }
    }"#;

    #[test]
    fn reads_index_from_archive() {
        let dir = scratch("read");
        let pack = build_pack(&dir, INDEX, &[]);
        let index = MrpackArchive::new(&pack).read_index().unwrap();
        assert_eq!(index.version_id, "9.9.9");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_missing_index() {
        let dir = scratch("noidx");
        let path = dir.join("bad.mrpack");
        let file = fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("random.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"hi").unwrap();
        zip.finish().unwrap();

        let err = MrpackArchive::new(&path).read_index().unwrap_err();
        assert!(matches!(err, MrpackError::MissingIndex), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_overrides_and_client_overrides_in_order() {
        let dir = scratch("overrides");
        let pack = build_pack(
            &dir,
            INDEX,
            &[
                ("overrides/config/a.toml", b"shared"),
                ("client-overrides/config/a.toml", b"client"),
                ("overrides/mods/b.jar", b"mod"),
                ("unrelated/x.txt", b"ignored"),
            ],
        );
        let dest = dir.join("instance");
        fs::create_dir_all(&dest).unwrap();

        let report = MrpackArchive::new(&pack)
            .extract_overrides(&dest, &HashSet::new())
            .unwrap();

        assert_eq!(report.files_written, 3);
        // client-overrides 覆盖 overrides
        assert_eq!(
            fs::read(dest.join("config/a.toml")).unwrap(),
            b"client".to_vec()
        );
        assert_eq!(fs::read(dest.join("mods/b.jar")).unwrap(), b"mod".to_vec());
        assert!(!dest.join("unrelated/x.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overrides_win_over_downloaded_files() {
        let dir = scratch("collide");
        let pack = build_pack(&dir, INDEX, &[("overrides/config/a.toml", b"from-override")]);
        let dest = dir.join("instance");
        fs::create_dir_all(&dest).unwrap();
        // 模拟 files[] 已经下载了同名文件
        fs::create_dir_all(dest.join("config")).unwrap();
        fs::write(dest.join("config/a.toml"), b"from-download").unwrap();

        let mut downloaded = HashSet::new();
        downloaded.insert(PathBuf::from("config/a.toml"));

        let report = MrpackArchive::new(&pack)
            .extract_overrides(&dest, &downloaded)
            .unwrap();

        assert_eq!(
            fs::read(dest.join("config/a.toml")).unwrap(),
            b"from-override".to_vec()
        );
        assert_eq!(report.overwrote_downloads, vec!["config/a.toml".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_traversal_in_override_entry() {
        let dir = scratch("slip");
        let pack = build_pack(&dir, INDEX, &[("overrides/../../escaped.txt", b"pwned")]);
        let dest = dir.join("instance");
        fs::create_dir_all(&dest).unwrap();

        let err = MrpackArchive::new(&pack)
            .extract_overrides(&dest, &HashSet::new())
            .unwrap_err();
        assert!(
            matches!(err, MrpackError::UnsafePath { .. }),
            "路径穿越必须被拒绝，实际 {err}"
        );
        // 关键断言：什么都没写到实例根之外
        assert!(!dir.join("escaped.txt").exists());
        assert!(!dest.join("../escaped.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_override_paths_without_writing() {
        let dir = scratch("list");
        let pack = build_pack(
            &dir,
            INDEX,
            &[("overrides/mods/a.jar", b"1"), ("client-overrides/config/b.toml", b"2")],
        );
        let paths = MrpackArchive::new(&pack).override_paths().unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&PathBuf::from("mods/a.jar")));
        assert!(paths.contains(&PathBuf::from("config/b.toml")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_index_from_memory_and_validates() {
        let dir = scratch("mem");
        let pack = build_pack(&dir, INDEX, &[]);
        let bytes = fs::read(&pack).unwrap();
        let index = parse_index_from_bytes(&bytes).unwrap();
        assert_eq!(index.name, "test");
        let raw = index_bytes_from_bytes(&bytes).unwrap();
        assert!(MrpackIndex::parse(&raw).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_parse_propagates_invalid_index() {
        let dir = scratch("mem-invalid");
        let bad = r#"{
            "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [ { "path": "mods/server.jar", "hashes": { "sha1": "aa" },
                         "downloads": ["https://x/a.jar"], "env": { "client": "unsupported" } } ]
        }"#;
        let pack = build_pack(&dir, bad, &[]);
        let bytes = fs::read(&pack).unwrap();
        let err = parse_index_from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, MrpackError::Invalid(_)), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }
}
