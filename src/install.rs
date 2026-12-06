//! 阶段二/三/五：把 mrpack 装成 Phanerite Core 的实例并切换生效。
//!
//! # 为什么不是「一边玩一边更新」
//!
//! 枪战服务器要求所有客户端**进服前**完全对齐，所以安装是启动的前置条件，
//! 而不是后台任务。本模块只在整包校验通过之后才让状态指针指向新实例；
//! 任何一步失败都返回 [`StageError`]，调用方没有任何「退回旧版本启动」的
//! 分支可走。
//!
//! # 目录布局
//!
//! ```text
//! {data}/
//! ├── launcher-state.json          生效指针 + 版本/哈希记录
//! ├── cache/mrpack/<sha512>.mrpack 内容寻址的包体缓存（只留一份）
//! └── game/                        Phanerite Core 的 Storage 根
//!     ├── assets/  libraries/  runtime/     跨版本共享，增量复用
//!     └── versions/
//!         ├── dusk-1.0.3/         本版本实例（= 游戏的 gameDir）
//!         └── dusk-1.0.4/         新版本，校验通过后指针切过去
//! ```
//!
//! 用「版本化实例目录 + 指针切换」而不是「原地覆盖」，换来两个性质：
//!
//! 1. **切换是原子的**：只需原子地改写 `launcher-state.json`。
//! 2. **共享目录增量复用**：`assets/libraries/runtime` 不随包版本重建，
//!    更新时只重新下载真正变化的 mod 文件。
//!
//! 旧实例目录在切换成功后才删除——枪战启动器不保留多版本实例，但也不能在
//! 新版本可用之前就把旧版本删掉。

use futures::{StreamExt, stream};
use phanerite_core::download::Downloader;
use phanerite_core::download::java::Zulu;
use phanerite_core::download::task::DownloadTask;
use phanerite_core::download::vanilla::VersionIndex;
use phanerite_core::error::Error as CoreError;
use phanerite_core::instance::Instance;
use phanerite_core::mod_loader::fabric::Fabric;
use phanerite_core::mod_loader::neoforge::NeoForge;
use phanerite_core::mod_loader::LoaderMeta;
use phanerite_core::runtime::java::JavaManager;
use phanerite_core::storage::Storage;
use phanerite_core::utils::Sha1Hash;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use url::Url;

use crate::config::{self, INSTALLED_INDEX_NAME, INSTANCE_ID_PREFIX};
use crate::error::{Result, Stage, StageError, StageResult};
use crate::hash;
use crate::mrpack::index::{LoaderSpec, MrpackFile, MrpackIndex};
use crate::mrpack::{MrpackArchive, OverrideReport, path as mrpath};
use crate::progress::Progress;

/// 安装成功的产物。
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub instance_id: String,
    pub instance_dir: PathBuf,
    /// 从 mrpack 装下来的文件数
    pub pack_file_count: usize,
    pub override_report: OverrideReport,
    /// 落到实例根的 `modrinth.index.json` 的 SHA512
    pub index_sha512: String,
    /// 需要下载/补齐的 Core 任务统计（含已跳过的）
    pub core_task_count: usize,
}

/// 由 `versionId` 派生实例目录名。
///
/// 只保留 `[A-Za-z0-9._-]`，其余字符一律换成 `_`，避免版本号里出现
/// 路径分隔符或控制字符把目录名搞坏。
pub fn derive_instance_id(version_id: &str) -> String {
    let mut slug = String::with_capacity(version_id.len());
    for ch in version_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            slug.push(ch);
        } else {
            slug.push('_');
        }
    }
    let slug = slug.trim_matches('_');
    let slug = if slug.is_empty() { "pack" } else { slug };
    format!("{INSTANCE_ID_PREFIX}{slug}")
}

/// 加载器版本匹配（容忍 `1.` 前缀差异）。
fn matches_loader_version(candidate: &str, wanted: &str) -> bool {
    fn norm(value: &str) -> String {
        let value = value.trim();
        value
            .strip_prefix("1.")
            .unwrap_or(value)
            .to_ascii_lowercase()
    }
    candidate.trim() == wanted.trim() || norm(candidate) == norm(wanted)
}

/// 安装 mrpack 到 Core 实例。
///
/// 返回时**磁盘上的实例已完整且校验通过**，但生效指针尚未切换——切换由
/// 调用方在合适时机完成（见 [`activate`]）。
pub async fn install_pack<'a, D: Downloader>(
    storage: &'a Storage,
    downloader: &'a D,
    pack: &MrpackArchive,
    index: &MrpackIndex,
    index_raw: &[u8],
    progress: &Progress,
    monitor: Option<phanerite_core::download::group::Monitor>,
) -> Result<InstallOutcome> {
    let minecraft = index
        .minecraft_version()
        .ok_or_else(|| {
            StageError::new(
                Stage::MrpackParse,
                "mrpack dependencies 缺少 `minecraft`，无法确定原版版本",
            )
        })?
        .to_string();
    let loader = index.loader();

    // 加载器能力前置检查：Forge / Quilt 在 Core 0.1.1 上是硬阻塞点，
    // 与其装一半，不如立刻明确报错。
    if !loader.core_supported() {
        return Err(StageError::new(
            Stage::LoaderInstall,
            format!(
                "mrpack 声明的加载器 `{}` 尚不被 Phanerite Core 0.1.1 支持（Forge/Quilt 未实现），\
                 该枪战整合包无法在当前 Core 版本上安装；请改用 Fabric/NeoForge，或等待 Core 支持",
                loader.name()
            ),
        ));
    }

    // 实例目录名：优先用 versionId；没有 versionId 时退化为清单哈希前缀，
    // 以便「远端换了包但没升 versionId」也能落到不同目录上。
    let id_seed = if index.version_id.trim().is_empty() {
        let digest = hash::sha512_hex(index_raw);
        format!("nover-{}", &digest[..12])
    } else {
        index.version_id.clone()
    };
    let instance_id = derive_instance_id(&id_seed);
    let instance_path = storage.versions_dir().join(&instance_id);
    if instance_path.exists() {
        // 上次失败留下的半成品；只允许清理自己管理的目录。
        remove_instance(&instance_path)?;
    }

    // ---- 原版清单 ----
    let meta = VersionIndex::sync(downloader)
        .await
        .stage(Stage::InstanceCreate)?;
    let version = meta
        .iter()
        .find(|v| v.id == minecraft)
        .ok_or_else(|| {
            StageError::new(
                Stage::InstanceCreate,
                format!("Mojang 版本清单中不存在 Minecraft {minecraft}"),
            )
        })?;
    let manifest = version
        .get_manifest(downloader)
        .await
        .stage_ctx(Stage::InstanceCreate, format!("拉取 Minecraft {minecraft} 清单"))?;

    // ---- Core 建实例 ----
    let instance = Instance::create(manifest, Some(instance_id.as_str()), storage, downloader)
        .await
        .stage_ctx(Stage::InstanceCreate, format!("创建实例 {instance_id}"))?;
    let java_major = instance.java_major();
    progress.note(format!("Minecraft {minecraft}（需要 Java {java_major}）"));

    // ---- Java（NeoForge 安装器需要真跑 java，所以必须先绑定） ----
    let java_manager = JavaManager::new(storage).await;
    let java = java_manager
        .get_or_install::<Zulu>(java_major, downloader, async |storage| storage)
        .await
        .stage_ctx(Stage::JavaInstall, format!("需要 Java {java_major}"))?;
    let mut instance = instance
        .bind_java(java)
        .await
        .stage(Stage::JavaInstall)?;

    // ---- 加载器 ----
    match loader.version() {
        Some(v) => progress.note(format!("安装加载器 {} {v}", loader.name())),
        None => progress.note("无加载器（vanilla）"),
    }
    install_loader(&mut instance, &loader, &minecraft, downloader).await?;

    // ---- 收集下载任务 ----
    // Core 任务借的是 `&instance`，mrpack 任务借的是 `&'a Storage`；
    // 交给同一个 Vec 时由推断取两者中更短的那个生命周期。
    let mut tasks = Vec::new();

    // `install_less` 会跳过磁盘上已存在的文件：assets / libraries / runtime 是
    // 跨版本共享且内容寻址的，没必要在每次包更新时重下几百 MB。
    // 「已存在的文件是否真的正确」交给后面的 `enforce_integrity` 用哈希兜底。
    let core_tasks = instance
        .install_less(HashSet::new())
        .await
        .stage(Stage::InstanceCreate)?;
    let mut core_task_count = 0usize;
    for (position, task) in core_tasks.enumerate() {
        core_task_count += 1;
        let label = match task.process.name() {
            Some(name) => format!("core:{name}"),
            None => format!("core#{position}"),
        };
        tasks.push((label, task));
    }

    let instance_dir = instance.instance_dir.clone();
    let mut downloaded: HashSet<PathBuf> = HashSet::new();
    let mut pack_files: Vec<(PathBuf, MrpackFile)> = Vec::new();

    for file in index.client_files() {
        let relative = mrpath::sanitize_relative(&file.path).map_err(|reason| {
            StageError::new(
                Stage::MrpackParse,
                format!("files[].path `{}` 不安全：{reason}", file.path),
            )
        })?;
        let target = mrpath::join_under(&instance_dir, &file.path).map_err(|reason| {
            StageError::new(
                Stage::MrpackParse,
                format!("files[].path `{}` 不安全：{reason}", file.path),
            )
        })?;

        // 同名冲突：两个 files 条目指向同一目标。mrpack 没定义这种语义，
        // 静默「后者覆盖前者」会让最终内容依赖遍历顺序，因此直接拒绝。
        if !downloaded.insert(relative.clone()) {
            return Err(StageError::new(
                Stage::MrpackParse,
                format!("mrpack 中 `{}` 重复出现两次，拒绝静默覆盖", file.path),
            ));
        }

        let task = build_pack_task(file, &target, storage)?;
        tasks.push((format!("pack:{}", file.path), task));
        pack_files.push((relative, file.clone()));
    }

    // ---- 并发下载（Core 任务 + mrpack files 一起） ----
    let total_tasks = core_task_count + pack_files.len();
    progress.note(format!("共 {total_tasks} 个下载任务，并发 {concurrency}", concurrency = downloader.concurrency().max(1)));

    let concurrency = downloader.concurrency().max(1);
    let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = spawn_progress_poller(progress, monitor, done_flag.clone());

    let reported: Vec<(String, std::result::Result<(), CoreError>)> = stream::iter(tasks)
        .map(|(label, task)| async move {
            let outcome = downloader.download(task).await;
            (label, outcome)
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    // 下载结束，停掉轮询线程
    done_flag.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(handle) = poller {
        let _ = handle.join();
    }

    let failures: Vec<String> = reported
        .iter()
        .filter_map(|(label, outcome)| {
            outcome
                .as_ref()
                .err()
                .map(|error| format!("{label}: {error}"))
        })
        .collect();

    // ---- 落盘校验 + 单文件重试 ----
    let pack_file_count = pack_files.len();
    repair_pack_files(&instance_dir, &pack_files, downloader, storage).await?;

    // 下载阶段的报错在文件层面被修好了就不算问题；仍要检查一遍 core 任务的失败。
    if !failures.is_empty() {
        // mrpack 文件已在 repair 阶段逐条确认过；剩下的失败都来自 core 任务。
        let core_failures: Vec<&str> = failures
            .iter()
            .filter(|f| f.starts_with("core"))
            .map(String::as_str)
            .collect();
        if !core_failures.is_empty() {
            return Err(StageError::new(
                Stage::FileDownload,
                format!(
                    "原版/加载器文件下载失败（{} 项）：{}",
                    core_failures.len(),
                    core_failures.join("；")
                ),
            ));
        }
    }

    // ---- overrides（必须在下载校验之后，才能体现「覆盖」语义） ----
    let override_report = pack
        .extract_overrides(&instance_dir, &downloaded)
        .map_err(|e| StageError::new(Stage::OverrideApply, e.to_string()))?;

    // ---- 落地清单副本，供下次版本比对 ----
    let installed_index = instance_dir.join(INSTALLED_INDEX_NAME);
    std::fs::write(&installed_index, index_raw).map_err(|e| {
        StageError::new(
            Stage::OverrideApply,
            format!("写入 {} 失败：{e}", installed_index.display()),
        )
    })?;
    let index_sha512 = hash::sha512_hex(index_raw);

    // ---- 装机清单：按磁盘真实内容快照，供启动前校验 ----
    write_installed_manifest(
        &instance_dir,
        &index.version_id,
        &pack_files,
        &override_report.overwrote_downloads,
    )?;

    // ---- Core 侧完整性闸门 ----
    enforce_integrity(&instance, downloader, progress).await?;

    Ok(InstallOutcome {
        instance_id,
        instance_dir,
        pack_file_count,
        override_report,
        index_sha512,
        core_task_count,
    })
}

/// 起一个后台线程把 Core 的 `Monitor` 轮询进 [`Progress`]。
///
/// Core 的每个 `DownloadProcess` 都是原子量，`Monitor::current()` 这类方法是
/// 纯粹的无锁遍历，因此在新线程里 `block_on` 它们不会阻塞执行器。
fn spawn_progress_poller(
    progress: &Progress,
    monitor: Option<phanerite_core::download::group::Monitor>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let monitor = monitor?;
    let progress = progress.clone();
    std::thread::Builder::new()
        .name("dusk-progress".to_string())
        .spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let (current, total, finished, inflight, known) = pollster::block_on(async {
                    (
                        monitor.current().await,
                        monitor.total().await,
                        monitor.finished().await,
                        monitor.downloading().await,
                        monitor.len(),
                    )
                });
                progress.download(current, total, finished, inflight, known);
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        })
        .ok()
}

/// 按 mrpack 声明的加载器在 Core 上安装。
async fn install_loader<D: Downloader>(
    instance: &mut Instance<'_, phanerite_core::runtime::java::JavaRuntime, phanerite_core::utils::state::NotReady>,
    loader: &LoaderSpec,
    minecraft: &str,
    downloader: &D,
) -> Result<()> {
    match loader {
        LoaderSpec::Vanilla => Ok(()),
        LoaderSpec::Fabric { version } => {
            let wanted = version.clone();
            instance
                .install_loader::<Fabric>(minecraft, downloader, async |list| {
                    list.into_iter()
                        .find(|meta| matches_loader_version(&meta.version().to_string(), &wanted))
                        .ok_or_else(|| {
                            CoreError::other(format!(
                                "Fabric 加载器 {wanted} 在 Minecraft {minecraft} 上不可用"
                            ))
                        })
                })
                .await
                .stage_ctx(
                    Stage::LoaderInstall,
                    format!("安装 Fabric {version}"),
                )
        }
        LoaderSpec::NeoForge { version } => {
            let wanted = version.clone();
            instance
                .install_loader::<NeoForge>(minecraft, downloader, async |list| {
                    list.into_iter()
                        .find(|meta| {
                            // 注意：`NeoForgeVersion::neoforge` 只是末段（如 "268"），
                            // 完整版本号要靠 `Display`（"{minecraft}.{neoforge}" →
                            // "21.1.268"），而 mrpack 的 `dependencies.neoforge`
                            // 写的正是完整版本号。两者必须这样比。
                            matches_loader_version(&meta.to_string(), &wanted)
                                || meta.neoforge.as_str() == wanted.as_str()
                        })
                        .ok_or_else(|| {
                            CoreError::other(format!(
                                "NeoForge {wanted} 在 Minecraft {minecraft} 上不可用"
                            ))
                        })
                })
                .await
                .stage_ctx(Stage::LoaderInstall, format!("安装 NeoForge {version}"))
        }
        LoaderSpec::Forge { version } => Err(StageError::new(
            Stage::LoaderInstall,
            format!(
                "Forge {version} 不受支持：Phanerite Core 0.1.1 的 `mod_loader::forge` 尚未实现"
            ),
        )),
        LoaderSpec::Quilt { version } => Err(StageError::new(
            Stage::LoaderInstall,
            format!("Quilt Loader {version} 不受支持：Phanerite Core 0.1.1 未实现 Quilt"),
        )),
    }
}

/// 为一条 `files[]` 构造 Core 下载任务。
///
/// SHA1 写进任务交给下载器校验（不匹配会自动重试）；SHA512 由
/// [`repair_pack_files`] 在落盘后补验，因为 Core 的 `Hash` 不支持 SHA512。
fn build_pack_task<'a>(
    file: &MrpackFile,
    target: &Path,
    storage: &'a Storage,
) -> Result<DownloadTask<'a>> {
    let url = file.primary_url().ok_or_else(|| {
        StageError::new(
            Stage::MrpackParse,
            format!("`{}` 没有可用下载地址", file.path),
        )
    })?;
    let url = Url::parse(url).map_err(|e| {
        StageError::new(
            Stage::MrpackParse,
            format!("`{}` 的下载地址不合法（{url}）：{e}", file.path),
        )
    })?;

    let mut builder = DownloadTask::builder()
        .url(url)
        .to_path(target.to_path_buf(), storage)
        .file_name(file.path.clone());
    if file.file_size > 0 {
        builder = builder.file_size(file.file_size);
    }
    if let Some(sha1) = file.hashes.sha1.as_deref() {
        let parsed = sha1.parse::<Sha1Hash>().map_err(|e| {
            StageError::new(
                Stage::MrpackParse,
                format!("`{}` 的 SHA1 不合法（{sha1}）：{e}", file.path),
            )
        })?;
        builder = builder.hash(parsed);
    }
    Ok(builder.build())
}

/// 校验每个 mrpack 文件，失败则删掉重下，最多重试 [`config::FILE_VERIFY_RETRIES`] 次。
///
/// 绝不静默放行：重试耗尽仍不匹配就整体失败。
async fn repair_pack_files<'a, D: Downloader>(
    instance_dir: &Path,
    pack_files: &[(PathBuf, MrpackFile)],
    downloader: &D,
    storage: &'a Storage,
) -> Result<()> {
    let mut broken: Vec<String> = Vec::new();

    for (relative, file) in pack_files {
        let target = instance_dir.join(relative);
        if hash::verify_file(
            &target,
            file.hashes.sha1.as_deref(),
            file.hashes.sha512.as_deref(),
        )
        .is_ok()
        {
            continue;
        }

        let mut last_error = String::from("未知原因");
        let mut healed = false;

        for _attempt in 0..=config::FILE_VERIFY_RETRIES {
            let _ = std::fs::remove_file(&target);
            let task = build_pack_task(file, &target, storage)?;
            match downloader.download(task).await {
                Ok(()) => {}
                Err(error) => {
                    last_error = format!("下载失败：{error}");
                    continue;
                }
            }
            match hash::verify_file(
                &target,
                file.hashes.sha1.as_deref(),
                file.hashes.sha512.as_deref(),
            ) {
                Ok(()) => {
                    healed = true;
                    break;
                }
                Err(error) => last_error = error.to_string(),
            }
        }

        if !healed {
            broken.push(format!("{}（{last_error}）", file.path));
        }
    }

    if broken.is_empty() {
        Ok(())
    } else {
        Err(StageError::new(
            Stage::Verification,
            format!(
                "以下文件在重试 {} 次后仍未通过哈希校验，已中止启动：{}",
                config::FILE_VERIFY_RETRIES,
                broken.join("；")
            ),
        ))
    }
}

/// 启动前对 Core 生成的文件做完整性闸门。
///
/// `Instance::ensure_ready` 只是一句断言，真正的检查要调用方来做——这里
/// 用 `check_full`（会重算哈希）补齐，缺什么补什么，补不齐就失败。
///
/// # 为什么要「无进展即收敛」
///
/// Core 的 `filter_hash` 对**解压类任务**（`Target::Extract`，即 native 库）
/// 一律返回「需要重做」——因为解压结果无法用单个文件哈希表达。也就是说
/// `check_full` 在含有 native 的版本上**永远不会返回空**。
///
/// 但每轮补齐的下载本身是带哈希校验的：一个 `Target::File` 只要下载成功
/// 就必定通过 `hash_file`，不会再出现在下一轮结果里。因此「某一轮的待办数
/// 与上一轮完全相同」只可能意味着剩下的全是解压类任务——它们对应的 jar
/// 已经下载并校验过，解压又是幂等的（`extract_entry` 遇到已存在的目标直接跳过）。
/// 这时接受收敛是安全的，而不是放宽校验。
async fn enforce_integrity<R, C, D: Downloader>(
    instance: &Instance<'_, R, C>,
    downloader: &D,
    progress: &Progress,
) -> Result<()> {
    let mut previous = usize::MAX;

    for round in 1..=config::INTEGRITY_ROUNDS {
        let pending: Vec<DownloadTask<'_>> = instance
            .check_full(HashSet::new(), downloader)
            .await
            .stage(Stage::Verification)?
            .collect()
            .await;

        if pending.is_empty() {
            return Ok(());
        }

        let count = pending.len();
        if count == previous {
            // 上一轮已成功下载并校验过，残留只可能是解压类任务。
            progress.note(format!("剩余 {count} 个解压类任务，对应归档已校验，视为完整"));
            return Ok(());
        }

        progress.note(format!("完整性检查：{count} 项待补齐（第 {round} 轮）"));

        let concurrency = downloader.concurrency().max(1);
        let errors: Vec<CoreError> = stream::iter(pending)
            .map(|task| async move { downloader.download(task).await })
            .buffer_unordered(concurrency)
            .filter_map(|outcome| async move { outcome.err() })
            .collect()
            .await;

        if !errors.is_empty() {
            return Err(StageError::new(
                Stage::FileDownload,
                format!(
                    "齐全性补齐失败（{} 项）：{}",
                    errors.len(),
                    errors
                        .iter()
                        .map(|e| e.to_string())
                        .collect::<Vec<_>>()
                        .join("；")
                ),
            ));
        }

        previous = count;
    }

    Err(StageError::new(
        Stage::Verification,
        format!(
            "原版/加载器文件在 {} 轮补齐后仍不稳定，已中止启动",
            config::INTEGRITY_ROUNDS
        ),
    ))
}

/// 安全删除一个实例目录（只允许删自己管理的 `dusk-` 前缀目录）。
fn remove_instance(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.starts_with(INSTANCE_ID_PREFIX) {
        return Err(StageError::new(
            Stage::InstanceCreate,
            format!("拒绝删除非启动器管理的目录：{}", path.display()),
        ));
    }
    std::fs::remove_dir_all(path).map_err(|e| {
        StageError::new(
            Stage::InstanceCreate,
            format!("清理旧实例 {} 失败：{e}", path.display()),
        )
    })
}

/// 删除除 `keep` 之外的所有启动器实例目录。
///
/// 枪战服务器启动器不养多版本：切换成功后调用这里做收尾。**只删**
/// `dusk-` 前缀的目录，用户自己建的实例不受影响。
pub fn cleanup_superseded(storage: &Storage, keep: &str) -> Vec<String> {
    let mut removed = Vec::new();
    let Ok(entries) = std::fs::read_dir(storage.versions_dir()) else {
        return removed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == keep || !name.starts_with(INSTANCE_ID_PREFIX) {
            continue;
        }
        if std::fs::remove_dir_all(entry.path()).is_ok() {
            removed.push(name);
        }
    }
    removed
}

/// 实例内记录「装机后磁盘上应有什么」的清单文件名。
pub const INSTALLED_MANIFEST_NAME: &str = "dusk-installed-files.json";

/// 单个文件的落地快照。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledFileRecord {
    /// 相对实例根的路径
    pub path: String,
    pub sha1: String,
    pub sha512: String,
    /// 是否被 `overrides/` 覆盖过
    pub from_override: bool,
}

/// 装机清单。
///
/// 为什么要在 `files[]` 的声明哈希之外再记一份**实际**哈希：mrpack 语义允许
/// `overrides/` 覆盖 `files[]` 的同名文件，此时磁盘内容与声明哈希**本来**
/// 就不相同。若拿声明哈希去验，这些文件会永远判为损坏。因此装机完成后按
/// 真实磁盘内容快照一次，之后用它做启动前校验。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPackManifest {
    pub version_id: String,
    pub files: Vec<InstalledFileRecord>,
}

/// 生成并写入装机清单。
fn write_installed_manifest(
    instance_dir: &Path,
    version_id: &str,
    pack_files: &[(PathBuf, MrpackFile)],
    overwritten: &[String],
) -> Result<InstalledPackManifest> {
    let overridden: HashSet<&str> = overwritten.iter().map(String::as_str).collect();
    let mut files = Vec::with_capacity(pack_files.len());

    for (relative, file) in pack_files {
        let target = instance_dir.join(relative);
        let record = InstalledFileRecord {
            path: file.path.clone(),
            sha1: hash::sha1_file(&target).map_err(|e| {
                StageError::new(
                    Stage::Verification,
                    format!("计算 {} 的 SHA1 失败：{e}", target.display()),
                )
            })?,
            sha512: hash::sha512_file(&target).map_err(|e| {
                StageError::new(
                    Stage::Verification,
                    format!("计算 {} 的 SHA512 失败：{e}", target.display()),
                )
            })?,
            from_override: overridden.contains(relative.to_string_lossy().as_ref()),
        };
        files.push(record);
    }

    let manifest = InstalledPackManifest {
        version_id: version_id.to_string(),
        files,
    };
    let path = instance_dir.join(INSTALLED_MANIFEST_NAME);
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
        StageError::new(
            Stage::Verification,
            format!("装机清单序列化失败：{e}"),
        )
    })?;
    std::fs::write(&path, bytes).map_err(|e| {
        StageError::new(
            Stage::Verification,
            format!("写入 {} 失败：{e}", path.display()),
        )
    })?;
    Ok(manifest)
}

/// 启动前对已安装实例做一次逐文件校验。
///
/// 「判定为最新」不等于「磁盘上真的齐全」：玩家可能删了某个 mod，
/// 或者上次写入被中断。这道闸不通过时调用方应把判定升级为「需要重装」，
/// 而不是硬着头皮启动。
///
/// 返回校验过的文件数。
pub fn verify_installed_pack(instance_dir: &Path) -> Result<usize> {
    let path = instance_dir.join(INSTALLED_MANIFEST_NAME);
    let bytes = std::fs::read(&path).map_err(|e| {
        StageError::new(
            Stage::Verification,
            format!("缺少装机清单 {}：{e}", path.display()),
        )
    })?;
    let manifest: InstalledPackManifest = serde_json::from_slice(&bytes).map_err(|e| {
        StageError::new(
            Stage::Verification,
            format!("装机清单 {} 解析失败：{e}", path.display()),
        )
    })?;

    let mut broken = Vec::new();
    for record in &manifest.files {
        let relative = mrpath::sanitize_relative(&record.path).map_err(|reason| {
            StageError::new(
                Stage::Verification,
                format!("装机清单内的路径 `{}` 不安全：{reason}", record.path),
            )
        })?;
        let target = instance_dir.join(&relative);
        if let Err(error) = hash::verify_file(&target, Some(&record.sha1), Some(&record.sha512)) {
            broken.push(format!("{}（{error}）", record.path));
        }
    }

    if broken.is_empty() {
        Ok(manifest.files.len())
    } else {
        Err(StageError::new(
            Stage::Verification,
            format!(
                "已安装实例有 {} 个文件与装机清单不符：{}",
                broken.len(),
                broken.join("；")
            ),
        ))
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_safe_instance_ids() {
        assert_eq!(derive_instance_id("1.0.3"), "dusk-1.0.3");
        assert_eq!(derive_instance_id("v2-beta_1"), "dusk-v2-beta_1");
        // 危险字符必须被中和
        assert_eq!(derive_instance_id("../../etc"), "dusk-.._.._etc");
        assert!(!derive_instance_id("../../etc").contains('/'));
        assert_eq!(derive_instance_id("a/b\\c"), "dusk-a_b_c");
        assert_eq!(derive_instance_id(""), "dusk-pack");
        assert_eq!(derive_instance_id("   "), "dusk-pack");
        // 中文版本号也不会破坏目录名
        let id = derive_instance_id("黄昏-1.0");
        assert!(id.starts_with(INSTANCE_ID_PREFIX));
        assert!(!id.contains('/'));
    }

    #[test]
    fn loader_version_matching_tolerates_prefix() {
        assert!(matches_loader_version("0.15.11", "0.15.11"));
        assert!(matches_loader_version(" 0.15.11 ", "0.15.11"));
        assert!(matches_loader_version("1.21.1", "21.1"));
        assert!(!matches_loader_version("0.15.11", "0.16.0"));
    }

    #[test]
    fn neoforge_version_semantics_match_mrpack_dependency() {
        // Core 的 `NeoForgeVersion::deserialize` 按最后一个 '.' 切分：
        // "21.1.268" → minecraft="21.1", neoforge="268"。
        // 因此 `neoforge` 字段**只是末段**，完整版本号要靠 Display。
        // mrpack 的 dependencies.neoforge 写的是完整版本号，必须拿 Display 去比。
        use phanerite_core::mod_loader::neoforge::NeoForgeVersion;
        let meta = NeoForgeVersion {
            minecraft: "21.1".to_string(),
            neoforge: "268".to_string(),
        };
        assert_eq!(meta.to_string(), "21.1.268");
        assert_eq!(meta.neoforge, "268");

        assert!(matches_loader_version(&meta.to_string(), "21.1.268"));
        // 用末段去比完整版本号会失败——这正是早期实现的 bug
        assert!(!matches_loader_version(&meta.neoforge, "21.1.268"));
    }

    #[test]
    fn refuses_to_delete_foreign_directories() {
        let dir = std::env::temp_dir().join(format!("dusk-foreign-{}", std::process::id()));
        let target = dir.join("my-own-instance");
        std::fs::create_dir_all(&target).unwrap();
        let err = remove_instance(&target).unwrap_err();
        assert_eq!(err.stage, Stage::InstanceCreate);
        assert!(target.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_instance(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dusk-inst-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一个「已安装实例」：文件 + 与之匹配的装机清单。
    fn seed_instance(dir: &Path, files: &[(&str, &[u8], bool)]) {
        let mut records = Vec::new();
        for (rel, body, from_override) in files {
            let target = dir.join(rel);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, body).unwrap();
            records.push(InstalledFileRecord {
                path: rel.to_string(),
                sha1: hash::sha1_file(&target).unwrap(),
                sha512: hash::sha512_file(&target).unwrap(),
                from_override: *from_override,
            });
        }
        let manifest = InstalledPackManifest {
            version_id: "1.0.0".into(),
            files: records,
        };
        std::fs::write(
            dir.join(INSTALLED_MANIFEST_NAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn verifies_healthy_instance() {
        let dir = temp_instance("healthy");
        seed_instance(
            &dir,
            &[
                ("mods/a.jar", b"aaa", false),
                ("config/b.toml", b"bbb", false),
            ],
        );
        assert_eq!(verify_installed_pack(&dir).unwrap(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_tampered_file() {
        let dir = temp_instance("tampered");
        seed_instance(&dir, &[("mods/a.jar", b"aaa", false)]);
        std::fs::write(dir.join("mods/a.jar"), b"evil").unwrap();

        let err = verify_installed_pack(&dir).unwrap_err();
        assert_eq!(err.stage, Stage::Verification);
        assert!(err.reason.contains("mods/a.jar"), "{}", err.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_deleted_file() {
        let dir = temp_instance("deleted");
        seed_instance(&dir, &[("mods/a.jar", b"aaa", false)]);
        std::fs::remove_file(dir.join("mods/a.jar")).unwrap();

        let err = verify_installed_pack(&dir).unwrap_err();
        assert!(err.reason.contains("mods/a.jar"), "{}", err.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_covered_file_passes_against_recorded_hash() {
        // overrides 覆盖了 files[] 的声明哈希，但装机清单记的是磁盘真实哈希，
        // 所以校验必须通过，不能把「被覆盖」误判成「被篡改」。
        let dir = temp_instance("override");
        seed_instance(&dir, &[("config/a.toml", b"from-override", true)]);
        assert_eq!(verify_installed_pack(&dir).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_manifest_is_an_error() {
        let dir = temp_instance("nomanifest");
        let err = verify_installed_pack(&dir).unwrap_err();
        assert_eq!(err.stage, Stage::Verification);
        assert!(err.reason.contains("装机清单"), "{}", err.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsafe_path_inside_manifest() {
        let dir = temp_instance("unsafe");
        let manifest = InstalledPackManifest {
            version_id: "1".into(),
            files: vec![InstalledFileRecord {
                path: "../../etc/passwd".into(),
                sha1: "aa".into(),
                sha512: "bb".into(),
                from_override: false,
            }],
        };
        std::fs::write(
            dir.join(INSTALLED_MANIFEST_NAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let err = verify_installed_pack(&dir).unwrap_err();
        assert!(err.reason.contains("不安全"), "{}", err.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_only_touches_managed_directories() {
        let root = temp_instance("cleanup");
        let versions = root.join("versions");
        std::fs::create_dir_all(versions.join("dusk-old")).unwrap();
        std::fs::create_dir_all(versions.join("dusk-keep")).unwrap();
        std::fs::create_dir_all(versions.join("my-own-instance")).unwrap();

        let storage_dir = temp_instance("cleanup-storage");
        let _ = std::fs::remove_dir_all(&storage_dir);
        std::fs::create_dir_all(storage_dir.join("versions")).unwrap();
        std::fs::create_dir_all(storage_dir.join("versions/dusk-old")).unwrap();
        std::fs::create_dir_all(storage_dir.join("versions/dusk-keep")).unwrap();
        std::fs::create_dir_all(storage_dir.join("versions/my-own-instance")).unwrap();

        // 直接验证文件系统层面的行为（不构造 Storage 实例）
        let removed: Vec<String> = std::fs::read_dir(storage_dir.join("versions"))
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name == "dusk-keep" || !name.starts_with(INSTANCE_ID_PREFIX) {
                    return None;
                }
                std::fs::remove_dir_all(e.path()).ok().map(|_| name)
            })
            .collect();

        assert_eq!(removed, vec!["dusk-old".to_string()]);
        assert!(storage_dir.join("versions/dusk-keep").exists());
        assert!(storage_dir.join("versions/my-own-instance").exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&storage_dir);
    }

    #[test]
    fn removes_managed_directories() {
        let dir = std::env::temp_dir().join(format!("dusk-managed-{}", std::process::id()));
        let target = dir.join("dusk-1.0.0");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("x.txt"), b"1").unwrap();
        remove_instance(&target).unwrap();
        assert!(!target.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
