//! 阶段四：Java、账号与启动。
//!
//! 枪战服务器几乎不用微软正版登录，主流是离线账号或
//! Authlib-Injector / Yggdrasil 外置登录，所以这里以这两条为主，
//! 不引入微软 OAuth 的浏览器流程。
//!
//! 需要注意的是 [`Instance::launch`] 只在
//! `Instance<'_, JavaRuntime, Ready>` 上可用：没绑 Java、没做过完整性断言
//! 的实例**在编译期**就调不动 `launch`。本模块的顺序因此是刚性的——
//! 先 `bind_java`，再 `ensure_ready`，最后 `launch`。

use phanerite_core::auth::{Authentication, offline, yggdrasil};
use phanerite_core::download::Downloader;
use phanerite_core::download::java::Zulu;
use phanerite_core::instance::Instance;
use phanerite_core::runtime::java::{JavaManager, JavaRuntime};
use phanerite_core::storage::Storage;
use phanerite_core::utils::state::Ready;
use url::Url;

use crate::error::{Result, Stage, StageResult};
use crate::progress::Progress;

/// 账号配置。
#[derive(Debug, Clone)]
pub enum AccountConfig {
    /// 离线账号：只决定游戏内显示名与离线 UUID
    Offline { username: String },
    /// 外置登录（Authlib-Injector / Yggdrasil）
    External {
        server: String,
        username: String,
        password: String,
    },
}

impl AccountConfig {
    pub fn describe(&self) -> String {
        match self {
            AccountConfig::Offline { username } => format!("离线账号 {username}"),
            AccountConfig::External { server, username, .. } => {
                format!("外置登录 {username} @ {server}")
            }
        }
    }
}

/// 打开实例、绑定 Java、构造账号、启动游戏，并等待进程退出。
///
/// 返回游戏进程的退出码。
pub async fn launch<D: Downloader>(
    storage: &Storage,
    downloader: &D,
    instance_id: &str,
    account: &AccountConfig,
    progress: &Progress,
) -> Result<i32> {
    let instance = Instance::open(instance_id, storage).await.stage_ctx(
        Stage::Launch,
        format!("打开实例 {instance_id}"),
    )?;

    let java_major = instance.java_major();
    let java_manager = JavaManager::new(storage).await;
    let java = java_manager
        .get_or_install::<Zulu>(java_major, downloader, async |storage| storage)
        .await
        .stage_ctx(Stage::JavaInstall, format!("需要 Java {java_major}"))?;
    progress.note(format!(
        "Java：{} {}（major {}）",
        java.name, java.version, java.major
    ));

    let instance = instance.bind_java(java).await.stage(Stage::JavaInstall)?;
    let instance = instance.ensure_ready();

    match account {
        AccountConfig::Offline { username } => {
            let auth = offline::Authentication::new(username.clone());
            auth.ready(downloader).await.stage(Stage::Account)?;
            spawn_game(&instance, &auth).await
        }
        AccountConfig::External {
            server,
            username,
            password,
        } => {
            let server_url = Url::parse(server).map_err(|e| {
                crate::error::StageError::new(
                    Stage::Account,
                    format!("外置登录地址不合法（{server}）：{e}"),
                )
            })?;
            let auth = yggdrasil::Authentication::new_login(downloader)
                .custom(server_url)
                .await
                .stage_ctx(Stage::Account, "读取外置登录元数据")?
                .username(username.clone())
                .password(password.clone())
                .inject(storage)
                .await
                .stage_ctx(Stage::Account, "准备 authlib-injector")?
                .login()
                .await
                .stage_ctx(Stage::Account, "外置登录")?;
            auth.ready(downloader).await.stage(Stage::Account)?;
            spawn_game(&instance, &auth).await
        }
    }
}

/// 生成启动命令并 spawn，等待进程退出。
async fn spawn_game<A: Authentication>(
    instance: &Instance<'_, JavaRuntime, Ready>,
    auth: &A,
) -> Result<i32> {
    let mut command = instance
        .launch(auth)
        .await
        .stage_ctx(Stage::Launch, "生成启动命令行")?;

    let mut child = command
        .spawn()
        .stage_ctx(Stage::Launch, "spawn 游戏进程")?;

    let status = child
        .status()
        .await
        .stage_ctx(Stage::Launch, "等待游戏进程退出")?;

    Ok(status.code().unwrap_or(-1))
}
