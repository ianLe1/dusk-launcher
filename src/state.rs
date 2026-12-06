//! 本地状态与「是否需要安装/更新」的判定。
//!
//! 判定必须**保守**：宁可多装一次，也不能让玩家带着过期整合包进服。
//! 因此下面任何一种情况都判为「需要安装/更新」：
//!
//! 1. 本地没有记录（首次运行、状态文件丢失）
//! 2. 实例目录或 `modrinth.index.json` 不存在
//! 3. 本地 `versionId` 为空
//! 4. 本地清单哈希校验失败（被改过 / 半截写入）
//! 5. 本地 `versionId` 与远端不一致
//!
//! 只有「versionId 相同 **且** 本地清单哈希校验通过」才判定为已对齐。
//! 远端若没有可用的 `versionId`，则退化为清单哈希比对。

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::INSTALLED_INDEX_NAME;
use crate::hash;

/// 落盘的启动器状态。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherState {
    /// 当前生效实例的 mrpack `versionId`
    pub version_id: Option<String>,
    /// 当前生效实例的目录名（`versions/{instance_id}`）
    pub instance_id: Option<String>,
    /// 远端 mrpack 整包的 SHA512
    pub mrpack_sha512: Option<String>,
    /// 实例根下 `modrinth.index.json` 的 SHA512（用于下次校验本地清单）
    pub index_sha512: Option<String>,
    /// HTTP `ETag`，用于条件请求
    pub etag: Option<String>,
    /// HTTP `Last-Modified`，用于条件请求
    pub last_modified: Option<String>,
    /// 安装完成时间（RFC3339）
    pub installed_at: Option<String>,
}

impl LauncherState {
    /// 读取状态；文件缺失或损坏都返回 `None`（一律按「需要安装」处理）。
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// 原子写入：先写临时文件再 rename，避免半截 JSON。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::other(format!("状态序列化失败：{e}")))?;
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, path)
    }
}

/// 本地已安装实例的观测结果。
#[derive(Debug, Clone)]
pub struct LocalInstall {
    /// 实例根下 `modrinth.index.json` 里的 `versionId`
    pub version_id: Option<String>,
    /// 该清单**实际**算出来的 SHA512（读不到时为空串）
    pub index_sha512: String,
    /// 该清单的 SHA512 是否与安装时的记录一致（无记录则视为不通过）
    pub index_hash_ok: bool,
    /// 实例目录（`versions/{instance_id}`）
    pub instance_dir: PathBuf,
    /// 实例目录名
    pub instance_id: String,
}

impl LocalInstall {
    /// 观测本地实例。
    ///
    /// `expected_index_sha512` 来自上次成功安装后写下的状态；缺失即视为
    /// 「无法确认完整性」，判为不通过。
    pub fn observe(instance_dir: PathBuf, expected_index_sha512: Option<&str>) -> Self {
        let instance_id = instance_dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let index_path = instance_dir.join(INSTALLED_INDEX_NAME);

        let (version_id, index_sha512, index_hash_ok) = match std::fs::read(&index_path) {
            Ok(bytes) => {
                let parsed = crate::mrpack::MrpackIndex::parse(&bytes).ok();
                let version_id = parsed.map(|i| i.version_id).filter(|v| !v.trim().is_empty());
                let actual = hash::sha512_hex(&bytes);
                let ok = match expected_index_sha512 {
                    Some(expected) => actual.eq_ignore_ascii_case(expected),
                    None => false,
                };
                (version_id, actual, ok)
            }
            Err(_) => (None, String::new(), false),
        };

        Self {
            version_id,
            index_sha512,
            index_hash_ok,
            instance_dir,
            instance_id,
        }
    }
}

/// 远端整合包的观测结果。
#[derive(Debug, Clone)]
pub struct RemoteInfo {
    pub version_id: String,
    pub index_sha512: String,
}

/// 判定结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// 已对齐，可直接启动
    UpToDate,
    /// 需要全新安装
    Install,
    /// 版本不同，需要更新
    Update,
}

impl Decision {
    pub fn needs_install(self) -> bool {
        !matches!(self, Decision::UpToDate)
    }
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Decision::UpToDate => "已是最新",
            Decision::Install => "需要安装",
            Decision::Update => "需要更新",
        };
        f.write_str(text)
    }
}

/// 判定结果 + 可读原因（原因会直接打给玩家看）。
#[derive(Debug, Clone)]
pub struct Verdict {
    pub decision: Decision,
    pub reason: String,
}

impl Verdict {
    fn new(decision: Decision, reason: impl Into<String>) -> Self {
        Self {
            decision,
            reason: reason.into(),
        }
    }
}

/// 核心判定函数。
pub fn decide(local: Option<&LocalInstall>, remote: &RemoteInfo) -> Verdict {
    let Some(local) = local else {
        return Verdict::new(Decision::Install, "本地没有已安装实例");
    };

    if !local.instance_dir.exists() {
        return Verdict::new(
            Decision::Install,
            format!("实例目录 {} 不存在", local.instance_dir.display()),
        );
    }

    // 本地清单被改动或写入不完整 → 宁可重装
    if !local.index_hash_ok {
        return Verdict::new(
            Decision::Install,
            "本地 modrinth.index.json 哈希校验失败或缺少安装记录",
        );
    }

    let remote_version = remote.version_id.trim();

    // 远端没有稳定的 versionId（URI 指向的文件不保证带 versionId）：
    // 退化为「远端清单哈希 vs 本地清单哈希」。
    if remote_version.is_empty() {
        if !local.index_sha512.is_empty()
            && local.index_sha512.eq_ignore_ascii_case(remote.index_sha512.trim())
        {
            return Verdict::new(Decision::UpToDate, "远端无 versionId，两份清单哈希一致");
        }
        return Verdict::new(
            Decision::Update,
            "远端无 versionId，退化为清单哈希比对后不一致",
        );
    }

    let local_version = local.version_id.as_deref().unwrap_or("").trim();
    if local_version.is_empty() {
        return Verdict::new(Decision::Install, "本地 versionId 为空");
    }

    if local_version == remote_version {
        Verdict::new(
            Decision::UpToDate,
            format!("versionId 一致：{local_version}"),
        )
    } else {
        Verdict::new(
            Decision::Update,
            format!("本地 {local_version} → 远端 {remote_version}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(version_id: &str) -> RemoteInfo {
        RemoteInfo {
            version_id: version_id.to_string(),
            index_sha512: "deadbeef".to_string(),
        }
    }

    fn local(dir: &Path, version_id: Option<&str>, hash_ok: bool) -> LocalInstall {
        LocalInstall {
            version_id: version_id.map(str::to_string),
            index_sha512: "local-index-hash".into(),
            index_hash_ok: hash_ok,
            instance_dir: dir.to_path_buf(),
            instance_id: "dusk-x".into(),
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dusk-state-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn no_local_install_means_install() {
        let v = decide(None, &remote("1.0.0"));
        assert_eq!(v.decision, Decision::Install);
        assert!(v.decision.needs_install());
    }

    #[test]
    fn matching_version_and_hash_is_up_to_date() {
        let dir = temp_dir("utd");
        let v = decide(Some(&local(&dir, Some("1.0.0"), true)), &remote("1.0.0"));
        assert_eq!(v.decision, Decision::UpToDate);
        assert!(!v.decision.needs_install());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn different_version_is_update() {
        let dir = temp_dir("upd");
        let v = decide(Some(&local(&dir, Some("1.0.0"), true)), &remote("1.0.1"));
        assert_eq!(v.decision, Decision::Update);
        assert!(v.reason.contains("1.0.0") && v.reason.contains("1.0.1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_local_version_forces_install() {
        let dir = temp_dir("empty");
        let v = decide(Some(&local(&dir, Some("   "), true)), &remote("1.0.0"));
        assert_eq!(v.decision, Decision::Install);
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_dir("none");
        let v = decide(Some(&local(&dir, None, true)), &remote("1.0.0"));
        assert_eq!(v.decision, Decision::Install);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_local_hash_forces_install_even_if_version_matches() {
        let dir = temp_dir("badhash");
        let v = decide(Some(&local(&dir, Some("1.0.0"), false)), &remote("1.0.0"));
        assert_eq!(v.decision, Decision::Install);
        assert!(v.reason.contains("哈希校验失败"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_instance_dir_forces_install() {
        let dir = temp_dir("gone");
        let gone = dir.join("not-there");
        let v = decide(Some(&local(&gone, Some("1.0.0"), true)), &remote("1.0.0"));
        assert_eq!(v.decision, Decision::Install);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_without_version_id_falls_back_to_hash_comparison() {
        let dir = temp_dir("noversion");
        // 远端没有 versionId → 比对清单哈希；此处不一致 → 需要更新
        let v = decide(Some(&local(&dir, Some("abc"), true)), &remote(""));
        assert_eq!(v.decision, Decision::Update);
        assert!(v.reason.contains("哈希"));

        // 清单哈希一致 → 视为对齐（与 versionId 无关）
        let remote_hash = RemoteInfo {
            version_id: String::new(),
            index_sha512: "LOCAL-INDEX-HASH".into(),
        };
        let v = decide(Some(&local(&dir, Some("abc"), true)), &remote_hash);
        assert_eq!(v.decision, Decision::UpToDate);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn observe_reads_version_and_hash_from_instance_dir() {
        let dir = temp_dir("observe");
        let json = r#"{ "formatVersion": 1, "game": "minecraft", "versionId": "2.3.4",
                        "name": "n", "files": [], "dependencies": { "minecraft": "1.20.1" } }"#;
        std::fs::write(dir.join(INSTALLED_INDEX_NAME), json).unwrap();

        let expected = hash::sha512_hex(json.as_bytes());
        let observed = LocalInstall::observe(dir.clone(), Some(&expected));
        assert_eq!(observed.version_id.as_deref(), Some("2.3.4"));
        assert!(observed.index_hash_ok);
        assert_eq!(observed.instance_id, dir.file_name().unwrap().to_string_lossy());

        // 哈希不符 → 不通过
        let observed = LocalInstall::observe(dir.clone(), Some("00"));
        assert!(!observed.index_hash_ok);

        // 没有记录 → 不通过（保守）
        let observed = LocalInstall::observe(dir.clone(), None);
        assert!(!observed.index_hash_ok);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_roundtrips_atomically() {
        let dir = temp_dir("state");
        let path = dir.join("launcher-state.json");
        let state = LauncherState {
            version_id: Some("1.2.3".into()),
            instance_id: Some("dusk-1.2.3".into()),
            mrpack_sha512: Some("aa".into()),
            index_sha512: Some("bb".into()),
            etag: Some("\"xyz\"".into()),
            last_modified: None,
            installed_at: Some("2026-01-01T00:00:00Z".into()),
        };
        state.save(&path).unwrap();
        let loaded = LauncherState::load(&path).unwrap();
        assert_eq!(loaded.version_id.as_deref(), Some("1.2.3"));
        assert_eq!(loaded.etag.as_deref(), Some("\"xyz\""));
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_state_is_treated_as_missing() {
        let dir = temp_dir("corrupt");
        let path = dir.join("launcher-state.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(LauncherState::load(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
