//! `modrinth.index.json` 的数据模型与语义校验。
//!
//! 只建模启动器真正用到的字段；其余字段（如 `summary`）保留为可选，
//! 以便对未来的格式增量保持宽容。但**用到的**字段一律从严：
//! 缺 SHA1、缺下载地址、`env.client == "unsupported"` 都会让整个包被拒绝。

use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;

/// 本启动器实现的 mrpack 格式版本。
pub const SUPPORTED_FORMAT_VERSION: u32 = 1;

/// mrpack 只描述 Minecraft。
pub const EXPECTED_GAME: &str = "minecraft";

/// 包内清单条目名。
pub const INDEX_ENTRY: &str = "modrinth.index.json";

/// `modrinth.index.json` 根对象。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MrpackIndex {
    pub format_version: u32,
    pub game: String,
    pub version_id: String,
    pub name: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub files: Vec<MrpackFile>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

/// 一条 `files[]` 元素。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MrpackFile {
    /// 相对实例根的路径
    pub path: String,
    pub hashes: FileHashes,
    #[serde(default)]
    pub env: Option<FileEnv>,
    /// 候选下载地址，按顺序尝试
    #[serde(default)]
    pub downloads: Vec<String>,
    #[serde(default)]
    pub file_size: u64,
}

/// 文件哈希。
///
/// mrpack 规范要求 `sha1` 与 `sha512` 同时存在。这里把 `sha512` 做成可选
/// 只是为了让解析不因个别打包器漏字段而整体失败——**校验环节仍然从严**：
/// 有 SHA512 就校验 SHA512，没有就退回 SHA1，绝不会「两个都没有还放行」。
#[derive(Debug, Clone, Deserialize)]
pub struct FileHashes {
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub sha512: Option<String>,
}

/// 安装环境声明。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileEnv {
    #[serde(default)]
    pub client: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
}

impl FileEnv {
    /// 客户端是否需要这个文件。
    pub fn client_supported(&self) -> bool {
        !matches!(self.client.as_deref(), Some("unsupported"))
    }

    pub fn client_is_unsupported(&self) -> bool {
        !self.client_supported()
    }
}

impl MrpackFile {
    /// 客户端是否要安装这个文件。
    pub fn included_on_client(&self) -> bool {
        self.env
            .as_ref()
            .map(FileEnv::client_supported)
            .unwrap_or(true)
    }

    /// 首选下载地址。
    pub fn primary_url(&self) -> Option<&str> {
        self.downloads.iter().map(String::as_str).find(|u| !u.is_empty())
    }
}

/// 加载器种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoaderSpec {
    Vanilla,
    Fabric { version: String },
    NeoForge { version: String },
    Forge { version: String },
    Quilt { version: String },
}

impl LoaderSpec {
    pub fn name(&self) -> &'static str {
        match self {
            LoaderSpec::Vanilla => "vanilla",
            LoaderSpec::Fabric { .. } => "fabric",
            LoaderSpec::NeoForge { .. } => "neoforge",
            LoaderSpec::Forge { .. } => "forge",
            LoaderSpec::Quilt { .. } => "quilt",
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            LoaderSpec::Vanilla => None,
            LoaderSpec::Fabric { version }
            | LoaderSpec::NeoForge { version }
            | LoaderSpec::Forge { version }
            | LoaderSpec::Quilt { version } => Some(version),
        }
    }

    /// Phanerite Core 0.1.1 是否已覆盖该加载器。
    ///
    /// - Fabric：支持（纯元数据合并）
    /// - NeoForge：支持（需要跑官方安装器，因此必须在绑定 Java 之后）
    /// - Forge：**未支持**，`mod_loader::forge` 整个文件被注释掉
    /// - Quilt：**未支持**
    pub fn core_supported(&self) -> bool {
        matches!(self, LoaderSpec::Vanilla | LoaderSpec::Fabric { .. } | LoaderSpec::NeoForge { .. })
    }
}

/// 清单语义错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexError {
    UnsupportedFormatVersion(u32),
    UnexpectedGame(String),
    MissingMinecraftDependency,
    /// 客户端存在 `env.client == "unsupported"` 的条目
    ClientUnsupportedFiles(Vec<String>),
    /// 文件缺下载地址
    MissingDownloads(String),
    /// 文件两个哈希都没有
    MissingHashes(String),
    /// 路径不安全（穿越/绝对路径/盘符/保留名）
    UnsafePath {
        path: String,
        reason: super::path::PathError,
    },
    /// 同一路径出现两次
    DuplicatePath(String),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::UnsupportedFormatVersion(v) => write!(
                f,
                "不支持 mrpack formatVersion={v}（本启动器只支持 {SUPPORTED_FORMAT_VERSION}）"
            ),
            IndexError::UnexpectedGame(g) => {
                write!(f, "mrpack game 字段应为 `{EXPECTED_GAME}`，实际为 `{g}`")
            }
            IndexError::MissingMinecraftDependency => {
                f.write_str("mrpack dependencies 缺少 `minecraft` 版本")
            }
            IndexError::ClientUnsupportedFiles(list) => write!(
                f,
                "整合包含有标记为 env.client=unsupported 的条目，枪战服务器禁止客户端缺件进服：{}",
                list.join(", ")
            ),
            IndexError::MissingDownloads(p) => write!(f, "文件 `{p}` 缺少可用下载地址"),
            IndexError::MissingHashes(p) => write!(f, "文件 `{p}` 既没有 SHA1 也没有 SHA512，无法校验"),
            IndexError::UnsafePath { path, reason } => {
                write!(f, "文件路径 `{path}` 不安全：{reason}")
            }
            IndexError::DuplicatePath(p) => {
                write!(f, "路径 `{p}` 在同一整合包中出现了两次，拒绝静默覆盖")
            }
        }
    }
}

impl std::error::Error for IndexError {}

impl MrpackIndex {
    /// 从字节解析。
    pub fn parse(bytes: &[u8]) -> std::result::Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// `dependencies.minecraft`
    pub fn minecraft_version(&self) -> Option<&str> {
        self.dependencies.get("minecraft").map(String::as_str)
    }

    /// 从 `dependencies` 解析加载器。
    pub fn loader(&self) -> LoaderSpec {
        // 规范里的键名：forge / neoforge / fabric-loader / quilt-loader
        if let Some(v) = self.dependencies.get("fabric-loader") {
            return LoaderSpec::Fabric { version: v.clone() };
        }
        if let Some(v) = self.dependencies.get("neoforge") {
            return LoaderSpec::NeoForge { version: v.clone() };
        }
        if let Some(v) = self.dependencies.get("forge") {
            return LoaderSpec::Forge { version: v.clone() };
        }
        if let Some(v) = self.dependencies.get("quilt-loader") {
            return LoaderSpec::Quilt { version: v.clone() };
        }
        LoaderSpec::Vanilla
    }

    /// 客户端被标记为 `unsupported` 的条目路径。
    pub fn client_unsupported_paths(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| !f.included_on_client())
            .map(|f| f.path.clone())
            .collect()
    }

    /// 需要安装到客户端的文件。
    pub fn client_files(&self) -> impl Iterator<Item = &MrpackFile> {
        self.files.iter().filter(|f| f.included_on_client())
    }

    /// 语义校验。
    ///
    /// 这一步在**任何下载动作之前**执行，属于「快速失败」：包一旦不合规，
    /// 玩家不会先花十分钟下完再被告知不能进服。
    pub fn validate(&self) -> std::result::Result<(), IndexError> {
        if self.format_version != SUPPORTED_FORMAT_VERSION {
            return Err(IndexError::UnsupportedFormatVersion(self.format_version));
        }
        if self.game != EXPECTED_GAME {
            return Err(IndexError::UnexpectedGame(self.game.clone()));
        }
        if self.minecraft_version().map(str::is_empty).unwrap_or(true) {
            return Err(IndexError::MissingMinecraftDependency);
        }

        let unsupported = self.client_unsupported_paths();
        if !unsupported.is_empty() {
            return Err(IndexError::ClientUnsupportedFiles(unsupported));
        }

        // 路径安全必须在**任何下载动作之前**判定：一个带 `../` 的包应该在
        // 刚解析出来时就被拒绝，而不是等装完 Java 再报错。
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for file in &self.files {
            if let Err(reason) = super::path::sanitize_relative(&file.path) {
                return Err(IndexError::UnsafePath {
                    path: file.path.clone(),
                    reason,
                });
            }
            if !seen.insert(file.path.as_str()) {
                return Err(IndexError::DuplicatePath(file.path.clone()));
            }
        }

        for file in &self.files {
            if file.primary_url().is_none() {
                return Err(IndexError::MissingDownloads(file.path.clone()));
            }
            if file.hashes.sha1.is_none() && file.hashes.sha512.is_none() {
                return Err(IndexError::MissingHashes(file.path.clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"{
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": "1.0.3",
        "name": "黄昏枪战包",
        "files": [],
        "dependencies": { "minecraft": "1.20.1", "fabric-loader": "0.15.11" }
    }"#;

    #[test]
    fn parses_minimal_index() {
        let index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        assert_eq!(index.version_id, "1.0.3");
        assert_eq!(index.minecraft_version(), Some("1.20.1"));
        assert_eq!(
            index.loader(),
            LoaderSpec::Fabric {
                version: "0.15.11".into()
            }
        );
        assert!(index.validate().is_ok());
    }

    #[test]
    fn detects_loader_kinds() {
        let mut index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        assert_eq!(index.loader().name(), "fabric");

        index.dependencies.remove("fabric-loader");
        index.dependencies.insert("neoforge".into(), "21.1.9".into());
        assert_eq!(index.loader().name(), "neoforge");
        assert!(index.loader().core_supported());

        index.dependencies.remove("neoforge");
        index.dependencies.insert("forge".into(), "47.2.0".into());
        assert_eq!(index.loader().name(), "forge");
        // Forge 在 Core 0.1.1 里是硬阻塞点。
        assert!(!index.loader().core_supported());

        index.dependencies.remove("forge");
        assert_eq!(index.loader(), LoaderSpec::Vanilla);
        assert!(index.loader().core_supported());
    }

    #[test]
    fn rejects_unsupported_client_files() {
        let json = r#"{
            "formatVersion": 1, "game": "minecraft",
            "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [
                { "path": "mods/ok.jar", "hashes": { "sha1": "aa", "sha512": "bb" },
                  "downloads": ["https://cdn.modrinth.com/a.jar"], "env": { "client": "required" } },
                { "path": "mods/serveronly.jar", "hashes": { "sha1": "cc", "sha512": "dd" },
                  "downloads": ["https://cdn.modrinth.com/b.jar"], "env": { "client": "unsupported" } }
            ]
        }"#;
        let index = MrpackIndex::parse(json.as_bytes()).unwrap();
        assert_eq!(index.client_files().count(), 1);
        match index.validate() {
            Err(IndexError::ClientUnsupportedFiles(list)) => {
                assert_eq!(list, vec!["mods/serveronly.jar".to_string()]);
            }
            other => panic!("应拒绝含 unsupported 条目的包，实际 {other:?}"),
        }
    }

    #[test]
    fn env_defaults_to_client_required() {
        let json = r#"{
            "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [ { "path": "mods/a.jar", "hashes": { "sha1": "aa" },
                         "downloads": ["https://x/a.jar"] } ]
        }"#;
        let index = MrpackIndex::parse(json.as_bytes()).unwrap();
        assert_eq!(index.client_files().count(), 1);
        assert!(index.validate().is_ok());
    }

    #[test]
    fn rejects_bad_format_version_and_game() {
        let mut index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        index.format_version = 2;
        assert_eq!(
            index.validate(),
            Err(IndexError::UnsupportedFormatVersion(2))
        );

        let mut index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        index.game = "other".into();
        assert_eq!(
            index.validate(),
            Err(IndexError::UnexpectedGame("other".into()))
        );
    }

    #[test]
    fn rejects_missing_minecraft_dependency() {
        let mut index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        index.dependencies.remove("minecraft");
        assert_eq!(index.validate(), Err(IndexError::MissingMinecraftDependency));
    }

    #[test]
    fn tolerates_missing_version_id() {
        // 远端 URI 指向的文件不保证带稳定的 versionId；
        // 这种情况不该在解析阶段就拒绝，而是交给哈希比对判定。
        let mut index = MrpackIndex::parse(MINIMAL.as_bytes()).unwrap();
        index.version_id = String::new();
        assert!(index.validate().is_ok());
    }

    #[test]
    fn rejects_unsafe_file_paths() {
        fn pack_with_path(path: &str) -> MrpackIndex {
            // 用 json! 构造，避免手写 JSON 时被反斜杠转义坑到
            let value = serde_json::json!({
                "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
                "dependencies": { "minecraft": "1.20.1" },
                "files": [{
                    "path": path,
                    "hashes": { "sha1": "aa" },
                    "downloads": ["https://x/a.jar"]
                }]
            });
            MrpackIndex::parse(value.to_string().as_bytes()).unwrap()
        }

        for (path, expected) in [
            ("mods/../../etc/passwd", super::super::path::PathError::ParentTraversal),
            ("/etc/passwd", super::super::path::PathError::Absolute),
            ("..\\..\\x.dll", super::super::path::PathError::ParentTraversal),
            ("C:/Windows/x.dll", super::super::path::PathError::DrivePrefix),
        ] {
            let index = pack_with_path(path);
            match index.validate() {
                Err(IndexError::UnsafePath { path: got, reason }) => {
                    assert_eq!(got, path);
                    assert_eq!(reason, expected, "{path}");
                }
                other => panic!("`{path}` 必须被拒绝，实际 {other:?}"),
            }
        }

        // 正常路径依旧放行
        assert!(pack_with_path("mods/ok.jar").validate().is_ok());
    }

    #[test]
    fn rejects_duplicate_paths() {
        let json = r#"{
            "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [
                { "path": "mods/a.jar", "hashes": { "sha1": "aa" }, "downloads": ["https://x/1.jar"] },
                { "path": "mods/a.jar", "hashes": { "sha1": "bb" }, "downloads": ["https://x/2.jar"] }
            ]
        }"#;
        let index = MrpackIndex::parse(json.as_bytes()).unwrap();
        assert_eq!(
            index.validate(),
            Err(IndexError::DuplicatePath("mods/a.jar".into()))
        );
    }

    #[test]
    fn rejects_file_without_download_or_hashes() {
        let json = r#"{
            "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [ { "path": "mods/a.jar", "hashes": { "sha1": "aa" }, "downloads": [] } ]
        }"#;
        let index = MrpackIndex::parse(json.as_bytes()).unwrap();
        assert_eq!(
            index.validate(),
            Err(IndexError::MissingDownloads("mods/a.jar".into()))
        );

        let json = r#"{
            "formatVersion": 1, "game": "minecraft", "versionId": "x", "name": "n",
            "dependencies": { "minecraft": "1.20.1" },
            "files": [ { "path": "mods/a.jar", "hashes": {}, "downloads": ["https://x/a.jar"] } ]
        }"#;
        let index = MrpackIndex::parse(json.as_bytes()).unwrap();
        assert_eq!(
            index.validate(),
            Err(IndexError::MissingHashes("mods/a.jar".into()))
        );
    }
}
