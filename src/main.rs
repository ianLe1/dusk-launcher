//! 入口：把五个阶段串成一条「不对齐就不启动」的直线。
//!
//! 整条流水线没有任何「后台更新」分支：远端版本一变，安装与校验必须在
//! `launch` 返回之前完成。任何阶段失败都只上报，不尝试用旧版本启动。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use phanerite_core::download::DownloaderExt;
use phanerite_core::download::downloader::RawDownloader;
use phanerite_core::download::mirror::Mirror;
use phanerite_core::storage::Storage;
use url::Url;

use dusk_launcher::config;
use dusk_launcher::error::{Result, Stage, StageError, StageResult};
use dusk_launcher::hash;
use dusk_launcher::install;
use dusk_launcher::launch::{self, AccountConfig};
use dusk_launcher::mirror::{DuskMirror, PathPrefixProxy};
use dusk_launcher::remote;
use dusk_launcher::state::{self, Decision, LauncherState, LocalInstall, RemoteInfo};

fn main() {
    match run() {
        Ok(code) => {
            if code != 0 {
                eprintln!("\n游戏进程退出码：{code}");
                std::process::exit(code);
            }
        }
        Err(error) => {
            // 只有一条出口：明确告知阶段与原因，绝不「悄悄退回旧版本」。
            eprintln!("\n✗ 启动失败");
            eprintln!("  阶段：{}（{}）", error.stage.label(), error.stage.code());
            eprintln!("  原因：{}", error.reason);
            eprintln!("  已中止。不会以过期或未校验的整合包进入服务器。");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32> {
    let args = Args::parse()?;
    if args.help {
        Args::print_help();
        return Ok(0);
    }
    pollster::block_on(run_async(args))
}

async fn run_async(args: Args) -> Result<i32> {
    let data_dir = args.data_dir.clone();
    let game_dir = data_dir.join("game");
    let state_path = data_dir.join(config::STATE_FILE);
    let cache_dir = data_dir.join(config::MRPACK_CACHE_DIR);

    std::fs::create_dir_all(&data_dir).stage_ctx(
        Stage::InstanceCreate,
        format!("创建数据目录 {}", data_dir.display()),
    )?;

    // ---- 镜像声明（BMCLAPI 使用声明要求标明来源） ----
    println!("黄昏启动器 0.1 —— 枪战服务器专用");
    if args.no_mirror {
        println!("镜像：已禁用（--no-mirror，全部直连源站）");
    } else {
        println!("镜像：{}", <DuskMirror as Mirror>::NAME);
        println!("来源：{}", <DuskMirror as Mirror>::ATTRIBUTION);
        match &args.modrinth_mirror {
            Some(proxy) => println!("Modrinth 代理：{proxy}"),
            None => println!("Modrinth 代理：未配置（cdn.modrinth.com 直连）"),
        }
    }

    // ---- 下载器栈：Raw -> Mirror -> Group（顺序按 Core 文档） ----
    let raw = RawDownloader::builder()
        .concurrency(std::num::NonZeroU8::new(args.concurrency).expect("参数解析已保证非零"))
        .retries(3)
        .user_agent(config::USER_AGENT)
        .build()
        .await
        .stage(Stage::RemoteFetch)?;

    let proxy = match &args.modrinth_mirror {
        Some(uri) => Some(PathPrefixProxy::parse(uri).ok_or_else(|| {
            StageError::new(
                Stage::RemoteFetch,
                format!("--modrinth-mirror 不是合法 URL：{uri}"),
            )
        })?),
        None => None,
    };

    // `with_mirror` / `with_group` 来自 DownloaderExt，返回借用型包装器
    let mirror = if args.no_mirror {
        DuskMirror::direct()
    } else {
        DuskMirror::new(proxy)
    };
    let mirrored = raw.with_mirror(mirror);
    let downloader = mirrored.with_group();

    // ---- Core 存储与本地状态 ----
    let storage = Storage::new(&game_dir).await.stage_ctx(
        Stage::InstanceCreate,
        format!("初始化存储 {}", game_dir.display()),
    )?;
    let current = LauncherState::load(&state_path).unwrap_or_default();

    // ---- 阶段一：拉取远端 ----
    let uri = args.remote_uri()?;
    println!("\n[1/4] 检查远端整合包：{uri}");
    let pack = remote::fetch(&uri, &cache_dir, &storage, &downloader, &current).await?;
    println!(
        "  · 远端 versionId：{}（{}）",
        version_label(&pack),
        if pack.downloaded {
            "已下载"
        } else {
            "命中缓存"
        }
    );
    if pack.index.version_id.trim().is_empty() {
        println!("  ! 远端 mrpack 没有 versionId，将退化为清单哈希比对");
    }

    // ---- 阶段一（续）：版本判定 ----
    let remote_info = RemoteInfo {
        version_id: pack.index.version_id.clone(),
        index_sha512: hash::sha512_hex(&pack.index_raw),
    };
    let local = current.instance_id.as_ref().map(|id| {
        LocalInstall::observe(
            storage.versions_dir().join(id),
            current.index_sha512.as_deref(),
        )
    });

    let verdict = state::decide(local.as_ref(), &remote_info);
    println!("  · 判定：{}（{}）", verdict.decision, verdict.reason);
    let mut decision = verdict.decision;

    // 「判定为最新」还要过一道逐文件校验：玩家可能删了 mod，或者上次写入被中断。
    if decision == Decision::UpToDate && !args.skip_verify {
        match local.as_ref() {
            None => {
                println!("  · 缺少本地实例记录，改判为需要安装");
                decision = Decision::Install;
            }
            Some(local) => match install::verify_installed_pack(&local.instance_dir) {
                Ok(count) => println!("  · 逐文件校验通过（{count} 个文件）"),
                Err(error) => {
                    println!("  ! {error}");
                    println!("  · 已安装实例与装机清单不符，改判为完整重装");
                    decision = Decision::Install;
                }
            },
        }
    }

    finish(args, storage, downloader, current, state_path, decision, pack).await
}

/// 阶段二~五：安装（按需）、切换、启动。
async fn finish(
    args: Args,
    storage: Storage,
    downloader: impl phanerite_core::download::Downloader,
    mut current: LauncherState,
    state_path: PathBuf,
    decision: Decision,
    pack: remote::RemotePack,
) -> Result<i32> {
    if args.check_only {
        println!("\n--check-only：仅检测，不安装、不启动。");
        return Ok(0);
    }

    if decision.needs_install() {
        println!(
            "\n[2/4] 安装并校验整合包（{} → {}）",
            decision, version_label(&pack)
        );
        let declared = pack.index.client_files().count();
        println!("  · 清单声明 {declared} 个文件");

        let outcome = install::install_pack(
            &storage,
            &downloader,
            &pack.archive(),
            &pack.index,
            &pack.index_raw,
        )
        .await?;

        println!("  · 实例目录：{}", outcome.instance_dir.display());
        println!(
            "  · 完成：{} 个 mrpack 文件 + {} 个 Core 任务",
            outcome.pack_file_count, outcome.core_task_count
        );
        if !outcome.override_report.overwrote_downloads.is_empty() {
            println!(
                "  · overrides 覆盖了 {} 个已下载文件（按 mrpack 语义以包内为准）",
                outcome.override_report.overwrote_downloads.len()
            );
        }

        // ---- 阶段五：切换生效指针（原子写） ----
        println!("\n[3/4] 切换生效实例");
        current.version_id = Some(pack.index.version_id.clone());
        current.instance_id = Some(outcome.instance_id.clone());
        current.mrpack_sha512 = Some(pack.mrpack_sha512.clone());
        current.index_sha512 = Some(outcome.index_sha512.clone());
        current.etag = pack.etag.clone();
        current.last_modified = pack.last_modified.clone();
        current.installed_at = Some(now_epoch());
        current.save(&state_path).stage_ctx(
            Stage::InstanceSwitch,
            format!("写入 {}", state_path.display()),
        )?;
        println!("  · 指针已指向 {}", outcome.instance_id);

        let removed = install::cleanup_superseded(&storage, &outcome.instance_id);
        if !removed.is_empty() {
            println!("  · 已清理旧实例：{}", removed.join(", "));
        }
    } else {
        println!("\n[2/4] 已是最新，跳过安装");
        // 已对齐时也要刷新条件请求凭据，避免下次全量下载。
        if current.etag != pack.etag || current.last_modified != pack.last_modified {
            current.etag = pack.etag.clone();
            current.last_modified = pack.last_modified.clone();
            current.mrpack_sha512 = Some(pack.mrpack_sha512.clone());
            let _ = current.save(&state_path);
        }
    }

    // ---- 阶段四：启动 ----
    let instance_id = current
        .instance_id
        .clone()
        .ok_or_else(|| StageError::new(Stage::InstanceSwitch, "状态中没有生效实例，无法启动"))?;

    println!("\n[4/4] 启动游戏");
    println!("  · 账号：{}", args.account.describe());
    let code = launch::launch(&storage, &downloader, &instance_id, &args.account).await?;
    println!("  · 游戏已退出，退出码 {code}");
    Ok(code)
}

/// 版本号的显示名：远端没给 `versionId` 时用清单哈希前 12 位代替。
fn version_label(pack: &remote::RemotePack) -> String {
    let id = pack.index.version_id.trim();
    if id.is_empty() {
        let hash = hash::sha512_hex(&pack.index_raw);
        format!("<无 versionId，清单 {}>", &hash[..12.min(hash.len())])
    } else {
        id.to_string()
    }
}

fn now_epoch() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// 命令行参数。
struct Args {
    data_dir: PathBuf,
    remote: Option<String>,
    modrinth_mirror: Option<String>,
    no_mirror: bool,
    concurrency: u8,
    account: AccountConfig,
    check_only: bool,
    skip_verify: bool,
    help: bool,
}

impl Args {
    fn parse() -> Result<Self> {
        let mut args = Args {
            data_dir: PathBuf::from("dusk-data"),
            remote: None,
            modrinth_mirror: std::env::var(config::MODRINTH_MIRROR_ENV).ok(),
            no_mirror: false,
            concurrency: config::DOWNLOAD_CONCURRENCY,
            account: match config::AUTHLIB_SERVER {
                Some(server) => AccountConfig::External {
                    server: server.to_string(),
                    username: config::DEFAULT_OFFLINE_USERNAME.to_string(),
                    password: String::new(),
                },
                None => AccountConfig::Offline {
                    username: config::DEFAULT_OFFLINE_USERNAME.to_string(),
                },
            },
            check_only: false,
            skip_verify: false,
            help: false,
        };

        let mut server: Option<String> = None;
        let mut username: Option<String> = None;
        let mut password: Option<String> = None;

        let mut iter = std::env::args().skip(1);
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--help" | "-h" => args.help = true,
                "--check-only" => args.check_only = true,
                "--skip-verify" => args.skip_verify = true,
                "--no-mirror" => args.no_mirror = true,
                "--concurrency" => {
                    let raw = next_value(&mut iter, "--concurrency")?;
                    args.concurrency = raw.parse().map_err(|_| {
                        StageError::new(
                            Stage::Launch,
                            format!("--concurrency 需要 1..=255 的整数，实际 `{raw}`"),
                        )
                    })?;
                    if args.concurrency == 0 {
                        return Err(StageError::new(Stage::Launch, "--concurrency 不能为 0"));
                    }
                }
                "--data-dir" => args.data_dir = PathBuf::from(next_value(&mut iter, "--data-dir")?),
                "--remote" => args.remote = Some(next_value(&mut iter, "--remote")?),
                "--modrinth-mirror" => {
                    args.modrinth_mirror = Some(next_value(&mut iter, "--modrinth-mirror")?)
                }
                "--offline" => username = Some(next_value(&mut iter, "--offline")?),
                "--external" => server = Some(next_value(&mut iter, "--external")?),
                "--username" => username = Some(next_value(&mut iter, "--username")?),
                "--password" => password = Some(next_value(&mut iter, "--password")?),
                other => {
                    return Err(StageError::new(
                        Stage::Launch,
                        format!("未知参数 `{other}`，用 --help 查看可用参数"),
                    ));
                }
            }
        }

        // 账号优先级：--external > --offline/--username > 编译期默认
        if let Some(server) = server {
            args.account = AccountConfig::External {
                server,
                username: username
                    .take()
                    .unwrap_or_else(|| config::DEFAULT_OFFLINE_USERNAME.to_string()),
                password: password.take().unwrap_or_default(),
            };
        } else if let Some(name) = username.take() {
            args.account = match args.account {
                AccountConfig::External {
                    server, password, ..
                } => AccountConfig::External {
                    server,
                    username: name,
                    password,
                },
                AccountConfig::Offline { .. } => AccountConfig::Offline { username: name },
            };
        }

        Ok(args)
    }

    /// 远端地址：默认用编译期常量。
    ///
    /// `--remote` 只为联调与自建服测试存在，使用时会明确告警——正式分发的
    /// 启动器不应该带这个参数。
    fn remote_uri(&self) -> Result<Url> {
        match &self.remote {
            Some(uri) => {
                eprintln!("⚠ 使用了 --remote 覆盖编译期固定 URI：{uri}");
                Url::parse(uri).map_err(|e| {
                    StageError::new(Stage::RemoteFetch, format!("--remote 不是合法 URL：{e}"))
                })
            }
            None => Ok(config::remote_mrpack_uri()),
        }
    }

    fn print_help() {
        println!(
            "黄昏启动器 0.1 —— 面向 MC 枪战服务器的 Phanerite Core 启动器\n\
             \n\
             用法：dusk-launcher [选项]\n\
             \n\
             选项：\n\
             \x20 --data-dir <路径>        数据目录（默认 dusk-data）\n\
             \x20 --offline <名字>         使用离线账号\n\
             \x20 --external <地址>        使用外置登录（Yggdrasil / Authlib-Injector）\n\
             \x20 --username <名字>        外置登录用户名\n\
             \x20 --password <口令>        外置登录口令\n\
             \x20 --modrinth-mirror <URL>  Modrinth / GitHub 的路径前缀代理\n\
             \x20 --no-mirror             禁用 BMCLAPI，全部直连源站\n\
             \x20 --concurrency <N>       下载并发度（默认 16）\n\
             \x20 --check-only             只做拉取与版本判定，不安装不启动\n\
             \x20 --skip-verify            跳过启动前的逐文件校验（不推荐）\n\
             \x20 --remote <URL>           覆盖编译期固定 URI（仅联调）\n\
             \x20 -h, --help               显示本帮助\n\
             \n\
             编译期固定的远端地址：{}\n\
             \n{}",
            config::REMOTE_MRPACK_URI,
            <DuskMirror as Mirror>::NOTICE
        );
    }
}

fn next_value(iter: &mut impl Iterator<Item = String>, name: &str) -> Result<String> {
    iter.next()
        .ok_or_else(|| StageError::new(Stage::Launch, format!("{name} 需要一个参数值")))
}
