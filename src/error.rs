//! 阶段化错误。
//!
//! 枪战服务器的硬约束是「要么带着**完全一致**的整合包进游戏，要么不进」。
//! 因此这里的错误不是一句 `Box<dyn Error>`，而是显式带上失败的**阶段**，
//! 让使用者一眼看出卡在拉取、校验、Java、还是启动，并且**没有任何**「失败
//! 以后偷偷用旧版本启动」的表示法——`StageError` 只能被上报，不能被吞掉。

use std::fmt;

/// 启动器流水线上的阶段。
///
/// 顺序即真实执行顺序；`label` 会直接出现在面向玩家的错误信息里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// 拉取远端 mrpack / 远端清单
    RemoteFetch,
    /// 解析 mrpack（ZIP、modrinth.index.json、路径校验）
    MrpackParse,
    /// 版本比对与更新判定
    VersionCheck,
    /// 在 Core 中创建实例（原版清单、assets 索引）
    InstanceCreate,
    /// 安装 Java 运行时
    JavaInstall,
    /// 安装模组加载器
    LoaderInstall,
    /// 下载 mrpack `files` 与 Core 生成的下载任务
    FileDownload,
    /// 落盘校验（SHA1 / SHA512）
    Verification,
    /// 应用 `overrides/` 与 `client-overrides/`
    OverrideApply,
    /// 切换生效实例
    InstanceSwitch,
    /// 构造账号凭据
    Account,
    /// 生成启动命令并 spawn 游戏进程
    Launch,
}

impl Stage {
    /// 面向玩家的中文阶段名。
    pub const fn label(self) -> &'static str {
        match self {
            Stage::RemoteFetch => "阶段一 · 拉取远端整合包",
            Stage::MrpackParse => "阶段二 · 解析 mrpack",
            Stage::VersionCheck => "阶段一 · 版本比对",
            Stage::InstanceCreate => "阶段二 · 创建实例",
            Stage::JavaInstall => "阶段四 · 安装 Java",
            Stage::LoaderInstall => "阶段二 · 安装加载器",
            Stage::FileDownload => "阶段三 · 下载文件",
            Stage::Verification => "阶段三 · 校验文件",
            Stage::OverrideApply => "阶段二 · 应用 overrides",
            Stage::InstanceSwitch => "阶段五 · 切换实例",
            Stage::Account => "阶段四 · 账号凭据",
            Stage::Launch => "阶段四 · 启动游戏",
        }
    }

    /// 稳定的英文标识，便于日志检索与脚本判定。
    pub const fn code(self) -> &'static str {
        match self {
            Stage::RemoteFetch => "remote-fetch",
            Stage::MrpackParse => "mrpack-parse",
            Stage::VersionCheck => "version-check",
            Stage::InstanceCreate => "instance-create",
            Stage::JavaInstall => "java-install",
            Stage::LoaderInstall => "loader-install",
            Stage::FileDownload => "file-download",
            Stage::Verification => "verification",
            Stage::OverrideApply => "override-apply",
            Stage::InstanceSwitch => "instance-switch",
            Stage::Account => "account",
            Stage::Launch => "launch",
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 带阶段的失败。
#[derive(Debug, Clone)]
pub struct StageError {
    pub stage: Stage,
    pub reason: String,
}

impl StageError {
    pub fn new(stage: Stage, reason: impl Into<String>) -> Self {
        Self {
            stage,
            reason: reason.into(),
        }
    }

    /// 追加一句上下文，保持原有的阶段。
    pub fn with_context(mut self, extra: impl fmt::Display) -> Self {
        self.reason = format!("{}（{}）", self.reason, extra);
        self
    }
}

impl fmt::Display for StageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} 失败：{}", self.stage.label(), self.reason)
    }
}

impl std::error::Error for StageError {}

pub type Result<T> = std::result::Result<T, StageError>;

/// 把任意错误贴上阶段标签的糖。
///
/// ```ignore
/// storage.save().await.stage(Stage::InstanceSwitch)?;
/// ```
pub trait StageResult<T> {
    fn stage(self, stage: Stage) -> Result<T>;
    fn stage_ctx(self, stage: Stage, ctx: impl fmt::Display) -> Result<T>;
}

impl<T, E: fmt::Display> StageResult<T> for std::result::Result<T, E> {
    fn stage(self, stage: Stage) -> Result<T> {
        self.map_err(|e| StageError::new(stage, e.to_string()))
    }

    fn stage_ctx(self, stage: Stage, ctx: impl fmt::Display) -> Result<T> {
        self.map_err(|e| StageError::new(stage, format!("{ctx}：{e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_carries_both_stage_and_reason() {
        let err = StageError::new(Stage::Verification, "mods/a.jar 的 SHA512 不匹配");
        let text = err.to_string();
        assert!(text.contains("校验文件"), "{text}");
        assert!(text.contains("SHA512"), "{text}");
    }

    #[test]
    fn every_stage_has_distinct_code() {
        let all = [
            Stage::RemoteFetch,
            Stage::MrpackParse,
            Stage::VersionCheck,
            Stage::InstanceCreate,
            Stage::JavaInstall,
            Stage::LoaderInstall,
            Stage::FileDownload,
            Stage::Verification,
            Stage::OverrideApply,
            Stage::InstanceSwitch,
            Stage::Account,
            Stage::Launch,
        ];
        let mut codes: Vec<_> = all.iter().map(|s| s.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
    }

    #[test]
    fn stage_result_attaches_stage() {
        let failed: std::result::Result<(), std::io::Error> =
            Err(std::io::Error::other("disk full"));
        let err = failed.stage(Stage::FileDownload).unwrap_err();
        assert_eq!(err.stage, Stage::FileDownload);
        assert!(err.reason.contains("disk full"));
    }
}
